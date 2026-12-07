//! End-to-end tests of --format json: the document must be usable by tools
//! (e.g. jq) by path, without any string cleanup.

use acb::{
    app::{run_acb_app_to_json_writer, Options, OutputFormat},
    fx::io::{InMemoryRatesCache, JsonRemoteRateLoader, RateLoader},
    portfolio::AffiliateFilter,
    util::{
        date::{parse_standard_date, DateRange},
        http::testlib::UnusableHttpRequester,
        rw::{DescribedReader, WriteHandle},
    },
};
use regex::Regex;
use serde_json::{json, Value};

const CSV: &str = "\
security,trade date,settlement date,action,shares,amount/share,total amount,currency,exchange rate,commission,affiliate,memo
FOO,2023-01-03,2023-01-05,Buy,100,10,,USD,1.35,5,,first
FOO,2023-06-01,2023-06-05,Sell,40,12,,USD,1.3,,,
FOO,2024-02-01,2024-02-05,RoC,,0.035641,,CAD,,,,
FOO,2024-03-01,2024-03-05,Sell,10,15,,CAD,,,,
FOO,2024-04-01,2024-04-03,Buy,7,10,,CAD,,,Spouse,
FOO,2024-05-01,2024-05-03,Sell,2,12,,CAD,,,Spouse,
BAR,2024-01-01,2024-01-03,Buy,5,2,,CAD,,,(R),
BAR,2024-06-01,2024-06-03,Sell,9,2,,CAD,,,(R),
";

/// Runs the app with --format json, and returns (parsed document, is_ok).
fn run(options: Options, csv: &str) -> (Value, bool, String) {
    run_files(options, &[("test.csv", csv)])
}

/// Like run, with multiple (name, contents) CSV files.
fn run_files(options: Options, csvs: &[(&str, &str)]) -> (Value, bool, String) {
    let (out, out_buff) = WriteHandle::string_buff_write_handle();
    let (err, err_buff) = WriteHandle::string_buff_write_handle();
    let mut rate_loader = RateLoader::new(
        false,
        Box::new(InMemoryRatesCache::new()),
        JsonRemoteRateLoader::new_boxed(UnusableHttpRequester::new_boxed()),
        err.clone(),
    );
    let readers = csvs
        .iter()
        .map(|(name, csv)| {
            DescribedReader::from_string(name.to_string(), csv.to_string())
        })
        .collect();
    let options = Options {
        output_format: OutputFormat::Json,
        ..options
    };
    let res = async_std::task::block_on(run_acb_app_to_json_writer(
        out,
        readers,
        &options,
        None,
        &mut rate_loader,
        err,
    ));
    let text = out_buff.borrow().as_str().to_string();
    let doc: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("Invalid JSON ({e}):\n{text}"));
    let err_text = err_buff.borrow().as_str().to_string();
    (doc, res.is_ok(), err_text)
}

/// The first row with the action and affiliate.
fn row<'a>(rows: &'a [Value], action: &str, affiliate: &str) -> &'a Value {
    rows.iter()
        .find(|r| r["action"] == json!(action) && r["affiliate"] == json!(affiliate))
        .unwrap_or_else(|| panic!("No {action} row for {affiliate}"))
}

fn sec<'a>(doc: &'a Value, name: &str) -> &'a Value {
    doc["securities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["security"] == json!(name))
        .unwrap_or_else(|| panic!("No security {name}"))
}

#[test]
fn test_json_calc_report() {
    let (doc, ok, _) = run(Options::default(), CSV);
    // Same exit status as text (security errors don't fail the run)
    assert!(ok);
    assert_eq!(doc["schema_version"], json!(1));
    assert_eq!(doc["report"], json!("transactions"));

    // BAR overselling is an error, with partial rows
    let bar = sec(&doc, "BAR");
    assert_eq!(bar["rows"].as_array().unwrap().len(), 1);
    assert_eq!(doc["errors"][0]["security"], json!("BAR"));
    assert_eq!(doc["errors"][0]["date"], json!("2024-06-03"));

    let foo = sec(&doc, "FOO");
    let rows = foo["rows"].as_array().unwrap();
    // Values are full precision, regardless of render_full_dollar_values
    assert_eq!(rows[0]["amount"], json!("1350"));
    assert_eq!(rows[0]["commission"], json!("6.75"));
    assert_eq!(rows[0]["total_acb"], json!("1356.75"));
    let roc = row(rows, "RoC", "Default");
    assert_eq!(roc["amount_per_share"], json!("0.035641"));
    assert_eq!(roc["amount"], json!("2.13846"));
    assert_eq!(roc["shares"], json!("60"));
    // 60 * 13.5675 - 2.13846
    assert_eq!(roc["total_acb"], json!("811.91154"));

    // The last row's balance, without any string cleanup
    let last = rows.last().unwrap();
    assert_eq!(last["affiliate"], json!("Spouse"));
    assert_eq!(last["share_balance"], json!("5"));
    assert_eq!(last["all_affiliates_share_balance"], json!("55"));

    // Gains: 2023: 40 * 12 * 1.3 - 40 * 13.5675 = 624 - 542.7
    let gains = &doc["aggregate_gains"];
    assert_eq!(gains["by_year"][0], json!({"year": 2023, "total": "81.3"}));
    let by_af: Vec<&Value> =
        gains["by_affiliate"].as_array().unwrap().iter().collect();
    assert_eq!(by_af[0]["affiliate"], json!("Default"));
    assert_eq!(by_af[1]["affiliate"], json!("Spouse"));
    assert_eq!(by_af[1]["total"], json!("4"));

    // Same result with full values requested
    let (doc_full, _, _) = run(
        Options {
            render_full_dollar_values: true,
            ..Options::default()
        },
        CSV,
    );
    assert_eq!(doc_full, doc);
}

#[test]
fn test_json_calc_report_filters() {
    let (doc, ok, _) = run(
        Options {
            affiliate_render_filter: Some(AffiliateFilter::new("Spouse")),
            security_render_filter: Some(Regex::new("FOO").unwrap()),
            date_render_filter: Some(DateRange::for_year(2024)),
            ..Options::default()
        },
        CSV,
    );
    assert!(ok);
    assert_eq!(doc["filters"]["security"], json!("FOO"));
    assert_eq!(doc["filters"]["from_date"], json!("2024-01-01"));
    assert_eq!(doc["filters"]["to_date"], json!("2024-12-31"));
    assert_eq!(doc["securities"].as_array().unwrap().len(), 1);
    assert_eq!(doc["errors"], json!([]));

    let rows = sec(&doc, "FOO")["rows"].as_array().unwrap();
    let actions: Vec<(&str, &str)> = rows
        .iter()
        .map(|r| {
            (
                r["action"].as_str().unwrap(),
                r["affiliate"].as_str().unwrap(),
            )
        })
        .collect();
    // RoCs apply to all affiliates (Spouse had no shares yet)
    assert_eq!(
        actions,
        vec![("RoC", "Spouse"), ("Buy", "Spouse"), ("Sell", "Spouse")]
    );
    assert!(rows.iter().all(|r| r["display_only"] == json!(false)));
    assert_eq!(doc["aggregate_gains"]["total"], json!("4"));
    assert_eq!(
        doc["aggregate_gains"]["total_label"],
        json!("Total since 2024-01-01")
    );

    // Opening balances (Default only has a position before 2024)
    let (doc, _, _) = run(
        Options {
            date_render_filter: Some(DateRange::for_year(2024)),
            ..Options::default()
        },
        CSV,
    );
    let rows = sec(&doc, "FOO")["rows"].as_array().unwrap();
    assert_eq!(rows[0]["action"], json!("Balance"));
    assert_eq!(rows[0]["display_only"], json!(true));
    assert_eq!(rows[0]["share_balance"], json!("60"));
    assert!(rows[1..].iter().all(|r| r["display_only"] == json!(false)));
}

#[test]
fn test_json_holdings_report() {
    let as_of = parse_standard_date("2024-12-31").unwrap();
    let (doc, ok, _) = run(
        Options {
            holdings_as_of: Some(as_of),
            ..Options::default()
        },
        CSV,
    );
    // Like text, holdings errors fail the run
    assert!(!ok);
    assert_eq!(doc["report"], json!("holdings"));
    assert_eq!(doc["as_of"], json!("2024-12-31"));
    assert!(doc.get("securities").is_none());
    let holdings: Vec<(&str, &str, &str)> = doc["holdings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["security"].as_str().unwrap(),
                h["affiliate"].as_str().unwrap(),
                h["shares"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        holdings,
        vec![("FOO", "Default", "50"), ("FOO", "Spouse", "5")]
    );
    assert_eq!(doc["errors"][0]["security"], json!("BAR"));
}

#[test]
fn test_json_fatal_error() {
    let (doc, ok, err_text) = run(
        Options::default(),
        "security,trade date,settlement date,action,shares,amount/share,currency\n\
         FOO,notadate,2020-01-01,Buy,1,1,CAD\n",
    );
    assert!(!ok);
    assert_eq!(doc["report"], json!("transactions"));
    assert_eq!(doc["securities"], json!([]));
    let errors = doc["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["scope"], json!("global"));
    let msg = errors[0]["message"].as_str().unwrap();
    assert!(msg.contains("notadate"), "{msg}");
    // Also on stderr
    assert!(err_text.contains(msg), "{err_text}");
}

#[test]
fn test_json_duplicate_tx_warnings() {
    // No duplicates in CSV
    let (doc, _, err) = run(Options::default(), CSV);
    assert_eq!(doc["warnings"], json!([]));
    assert!(!err.contains("Duplicate"), "{err}");

    // The same file twice. Every row is duplicated.
    let (doc, ok, err) =
        run_files(Options::default(), &[("a.csv", CSV), ("b.csv", CSV)]);
    assert!(ok);
    let warnings = doc["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 8);
    assert_eq!(
        warnings[0],
        json!({
            "scope": "security",
            "security": "FOO",
            "affiliate": "Default",
            "date": "2023-01-05",
            "source": {"file": "a.csv", "line": 2},
            "message": "Duplicate transaction (2 identical rows): \
                FOO Buy of 100 shares, settled 2023-01-05: a.csv line 2, b.csv line 2",
        })
    );
    assert_eq!(warnings[4]["affiliate"], json!("Spouse"));
    assert_eq!(warnings[6]["affiliate"], json!("Default (R)"));
    // Also printed to stderr
    assert_eq!(err.matches("Warning: Duplicate transaction").count(), 8);
    assert!(err.contains("--no-dup-warnings"));

    // Warnings are not filtered by render filters
    let (doc, _, _) = run_files(
        Options {
            security_render_filter: Some(Regex::new("BAR").unwrap()),
            ..Options::default()
        },
        &[("a.csv", CSV), ("b.csv", CSV)],
    );
    assert_eq!(doc["warnings"].as_array().unwrap().len(), 8);

    // Holdings report
    let (doc, _, _) = run_files(
        Options {
            holdings_as_of: Some(parse_standard_date("2024-12-31").unwrap()),
            ..Options::default()
        },
        &[("a.csv", CSV), ("b.csv", CSV)],
    );
    assert_eq!(doc["warnings"].as_array().unwrap().len(), 8);

    // An overlapping file, with one row differing only by memo
    let overlap = "\
security,trade date,settlement date,action,shares,amount/share,currency,exchange rate,commission,memo
FOO,2023-01-03,2023-01-05,Buy,100,10,USD,1.35,5,first
FOO,2023-06-01,2023-06-05,Sell,40,12,USD,1.3,,other
";
    let (doc, _, _) =
        run_files(Options::default(), &[("a.csv", CSV), ("b.csv", overlap)]);
    let warnings = doc["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["date"], json!("2023-01-05"));

    // Silenced
    let mut options = Options::default();
    options.csv_parse_options.warn_duplicate_txs = false;
    let (doc, _, err) = run_files(options, &[("a.csv", CSV), ("b.csv", CSV)]);
    assert_eq!(doc["warnings"], json!([]));
    assert!(!err.contains("Duplicate"), "{err}");
}
