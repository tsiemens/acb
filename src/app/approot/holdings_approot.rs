use std::io::Write;

use time::Date;

use crate::{
    app::{
        approot::approot_common::{self, DeltaModels, Error, Options},
        config::AcbConfig,
        outfmt::model::AcbWriter,
    },
    fx::io::RateLoader,
    portfolio::{
        duplicate_txs::DuplicateTxGroup,
        holdings::{get_holdings_as_of, Holdings},
        render::{render_holdings, RenderTable},
    },
    util::rw::{DescribedReader, WriteHandle},
    write_errln,
};

pub const HOLDINGS_CSV_NAME: &str = "holdings.csv";

/// Computes the holdings (open positions) as of the end of `as_of`.
///
/// Respects the security and affiliate render filters. Like other render
/// filters, these do not affect calculations.
///
/// Also returns the (unfiltered) duplicate tx warnings (see DeltaModels).
pub async fn run_acb_app_to_holdings_model(
    as_of: Date,
    csv_file_readers: Vec<DescribedReader>,
    options: &Options,
    config: Option<&AcbConfig>,
    rate_loader: &mut RateLoader,
    err_printer: WriteHandle,
) -> Result<(Holdings, Vec<DuplicateTxGroup>), Error> {
    let DeltaModels {
        deltas_by_sec: mut deltas_results_by_sec,
        duplicate_txs,
    } = approot_common::run_acb_app_to_delta_models(
        csv_file_readers,
        &options.csv_parse_options,
        config,
        rate_loader,
        err_printer,
    )
    .await?;

    if let Some(sec_filter) = &options.security_render_filter {
        deltas_results_by_sec.retain(|sec, _| sec_filter.is_match(sec));
    }

    let mut holdings = get_holdings_as_of(&deltas_results_by_sec, as_of);
    if let Some(af_filter) = &options.affiliate_render_filter {
        holdings.holdings.retain(|h| af_filter.matches(&h.affiliate));
    }
    Ok((holdings, duplicate_txs))
}

/// Renders the holdings (open positions) as of the end of `as_of`.
/// See run_acb_app_to_holdings_model.
pub async fn run_acb_app_holdings_to_render_model(
    as_of: Date,
    csv_file_readers: Vec<DescribedReader>,
    options: &Options,
    config: Option<&AcbConfig>,
    rate_loader: &mut RateLoader,
    err_printer: WriteHandle,
) -> Result<RenderTable, Error> {
    let (holdings, _) = run_acb_app_to_holdings_model(
        as_of,
        csv_file_readers,
        options,
        config,
        rate_loader,
        err_printer,
    )
    .await?;

    Ok(render_holdings(
        &holdings,
        as_of,
        options.render_full_dollar_values,
    ))
}

/// Returned Err is for exit code determination only.
/// All errors are written to err_printer.
/// Also returns Err if any security had an error affecting its holdings.
pub async fn run_acb_app_holdings_to_writer(
    mut writer: Box<dyn AcbWriter>,
    as_of: Date,
    csv_file_readers: Vec<DescribedReader>,
    options: &Options,
    config: Option<&AcbConfig>,
    rate_loader: &mut RateLoader,
    mut err_printer: WriteHandle,
) -> Result<RenderTable, ()> {
    let table = match run_acb_app_holdings_to_render_model(
        as_of,
        csv_file_readers,
        options,
        config,
        rate_loader,
        err_printer.clone(),
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            write_errln!(err_printer, "{e}");
            return Err(());
        }
    };

    let write_res = writer
        .print_render_table(
            &format!("Holdings as of {as_of}"),
            HOLDINGS_CSV_NAME,
            &table,
        )
        .and_then(|_| writer.finish());
    if let Err(e) = write_res {
        write_errln!(err_printer, "Rendering holdings: {e}");
        return Err(());
    }

    if !table.errors.is_empty() {
        write_errln!(
            err_printer,
            "[!] Holdings could not be determined for some securities:"
        );
        for err in &table.errors {
            write_errln!(err_printer, "  {err}");
        }
        return Err(());
    }

    Ok(table)
}

#[cfg(test)]
mod tests {
    use async_std::task::block_on;
    use regex::Regex;
    use time::{Date, Month};

    use super::run_acb_app_holdings_to_render_model;
    use crate::app::approot::approot_common::Options;
    use crate::fx::io::{InMemoryRatesCache, JsonRemoteRateLoader, RateLoader};
    use crate::portfolio::io::tx_csv::testlib::{
        CsvFileBuilder, TestTxCsvRow as Row,
    };
    use crate::portfolio::render::RenderTable;
    use crate::portfolio::AffiliateFilter;
    use crate::util::{http::testlib::UnusableHttpRequester, rw::WriteHandle};

    fn make_empty_test_rate_loader() -> RateLoader {
        RateLoader::new(
            false,
            Box::new(InMemoryRatesCache::new()),
            JsonRemoteRateLoader::new_boxed(UnusableHttpRequester::new_boxed()),
            WriteHandle::empty_write_handle(),
        )
    }

    fn render(options: &Options, as_of: Date) -> RenderTable {
        #[rustfmt::skip]
        let rows = vec![
            Row{sec: "FOO", td: "2016-01-03", sd: "2016-01-05", a: "Buy", sh: "10", aps: "1.1", cur: "CAD", ..Row::default()},
            Row{sec: "FOO", td: "2016-01-03", sd: "2016-01-05", a: "Buy", sh: "7", aps: "1.1", cur: "CAD", af: "(R)", ..Row::default()},
            Row{sec: "BAR", td: "2016-01-03", sd: "2016-01-05", a: "Buy", sh: "3", aps: "1.0", cur: "CAD", af: "HoldingsTestAf", ..Row::default()},
            // Later oversell error is ignored
            Row{sec: "BAR", td: "2016-03-03", sd: "2016-03-05", a: "Sell", sh: "30", aps: "1.0", cur: "CAD", af: "HoldingsTestAf", ..Row::default()},
        ];
        let readers = CsvFileBuilder::with_all_modern_headers()
            .split_csv_rows(&vec![rows.len()], &rows);
        block_on(run_acb_app_holdings_to_render_model(
            as_of,
            readers,
            options,
            None,
            &mut make_empty_test_rate_loader(),
            WriteHandle::empty_write_handle(),
        ))
        .unwrap()
    }

    #[test]
    fn test_holdings_render() {
        let as_of = Date::from_calendar_date(2016, Month::February, 1).unwrap();

        let table = render(&Options::default(), as_of);
        assert!(table.errors.is_empty(), "{:?}", table.errors);
        assert_eq!(
            table.rows,
            vec![
                vec!["BAR", "HoldingsTestAf", "3", "$3.00", "$1.00", "2016-01-05"],
                vec!["FOO", "Default", "10", "$11.00", "$1.10", "2016-01-05"],
                vec![
                    "FOO",
                    "Default (R)",
                    "7",
                    "N/A (registered)",
                    "N/A (registered)",
                    "2016-01-05"
                ],
            ]
        );

        // Filters
        let table = render(
            &Options {
                security_render_filter: Some(Regex::new("FOO").unwrap()),
                affiliate_render_filter: Some(AffiliateFilter::new("default")),
                ..Options::default()
            },
            as_of,
        );
        let secs_afs: Vec<(&str, &str)> =
            table.rows.iter().map(|r| (r[0].as_str(), r[1].as_str())).collect();
        assert_eq!(secs_afs, vec![("FOO", "Default"), ("FOO", "Default (R)")]);

        // After the oversell
        let as_of = Date::from_calendar_date(2016, Month::April, 1).unwrap();
        let table = render(&Options::default(), as_of);
        assert_eq!(table.errors.len(), 1);
        assert!(table.errors[0].starts_with("BAR: "), "{:?}", table.errors);
        assert_eq!(table.rows.len(), 2);
    }
}
