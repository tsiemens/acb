//! Generates the FX (eg. USD.FX) transactions which reciprocate foreign-currency
//! trades in an existing ACB transaction CSV. That is, buying a security in USD
//! spends held USD (a USD.FX Sell), and selling one receives USD (a USD.FX Buy).
//!
//! This is intended for manually recorded trades. The broker converters
//! (Questrade, E*TRADE) already generate these for the trades they import.

use std::io::Write;

use rust_decimal::Decimal;
use time::Date;

use crate::{
    peripheral::broker::{fx_holding_change, trade_cash_delta},
    portfolio::{
        io::tx_csv::{parse_tx_csv, write_txs_to_csv, TxCsvParseOptions},
        CsvTx, Currency, TxAction,
    },
    util::{
        basic::SError,
        rw::{DescribedReader, WriteHandle},
    },
    write_errln,
};

pub struct FxGenOptions {
    /// Output the input txs along with the generated FX txs, rather than
    /// only the FX txs.
    pub merged: bool,
    /// Proceed even if the input already contains FX txs (eg. USD.FX).
    pub allow_existing_fx: bool,
}

fn is_fx_security(security: &str) -> bool {
    security.to_uppercase().ends_with(".FX")
}

fn tx_desc(tx: &CsvTx) -> String {
    format!(
        "{} {} on {}",
        tx.security.as_deref().unwrap_or("<no security>"),
        tx.action.map(|a| a.pretty_str().to_string()).unwrap_or_default(),
        tx.trade_date.map(|d| d.to_string()).unwrap_or_default(),
    )
}

/// Same-day FX buys must sort before FX sells, otherwise the FX holdings may
/// go (transiently) negative. This mirrors BrokerTx::sort_tiebreak. Non-FX
/// txs keep their relative order, ahead of FX txs.
fn same_day_rank(tx: &CsvTx) -> u32 {
    if !tx.security.as_deref().map(is_fx_security).unwrap_or(false) {
        return 0;
    }
    match tx.action {
        Some(TxAction::Buy) => 1,
        _ => 2,
    }
}

fn sort_date(tx: &CsvTx) -> Option<Date> {
    tx.settlement_date.or(tx.trade_date)
}

fn fx_csv_tx(
    source: &CsvTx,
    trade_date: Date,
    currency: &Currency,
    amount: Decimal,
    memo: String,
) -> Result<CsvTx, SError> {
    let (security, action, shares) = fx_holding_change(currency, amount)
        .map_err(|e| format!("{}: {e}", tx_desc(source)))?;
    Ok(CsvTx {
        security: Some(security),
        trade_date: Some(trade_date),
        // FX always settles immediately, and must sort by trade date anyway,
        // else we'll have incorrect balances.
        settlement_date: Some(trade_date),
        action: Some(action),
        shares: Some(shares),
        amount_per_share: Some(Decimal::ONE),
        commission: Some(Decimal::ZERO),
        tx_currency: Some(currency.clone()),
        // Left empty, so that the rate for the day is looked up.
        tx_curr_to_local_exchange_rate: None,
        affiliate: source.affiliate.clone(),
        memo: Some(memo),
        ..CsvTx::default()
    })
}

/// Generates the FX txs for a single tx. Returns an empty Vec if the tx
/// does not affect any foreign currency holdings.
fn fx_txs_for_tx(
    tx: &CsvTx,
    err_stream: &mut WriteHandle,
) -> Result<Vec<CsvTx>, SError> {
    let tx_currency = tx.tx_currency.clone().unwrap_or_else(Currency::default);
    let commission = tx.commission.unwrap_or(Decimal::ZERO);
    let commission_currency =
        tx.commission_currency.clone().unwrap_or_else(|| tx_currency.clone());

    let action =
        tx.action.ok_or_else(|| format!("{}: action not specified", tx_desc(tx)))?;
    match action {
        TxAction::Buy | TxAction::Sell => (),
        _ => {
            if !tx_currency.is_default() {
                write_errln!(
                    err_stream,
                    "Warning: Not generating FX for {} (in {tx_currency}). \
                     Only Buy and Sell are supported",
                    tx_desc(tx)
                );
            }
            return Ok(vec![]);
        }
    }

    let security = tx.security.as_deref().unwrap_or("");
    let trade_date = tx
        .trade_date
        .ok_or_else(|| format!("{}: trade date not specified", tx_desc(tx)))?;
    let total = tx
        .get_sane_total_amount()
        .map_err(|e| format!("{}: {e}", tx_desc(tx)))?
        .total_amount();
    let trade_delta = trade_cash_delta(action, total);
    let from_memo = format!("from {security} {}", action.pretty_str());
    let with_orig_memo = |memo: String| match tx.memo.as_deref() {
        Some(orig) if !orig.is_empty() => format!("{memo}; {orig}"),
        _ => memo,
    };

    // (currency, amount, memo) for each change in held currency
    let mut deltas: Vec<(&Currency, Decimal, String)> = Vec::new();
    if commission_currency == tx_currency {
        deltas.push((&tx_currency, trade_delta - commission, from_memo));
    } else {
        deltas.push((&tx_currency, trade_delta, from_memo.clone()));
        deltas.push((
            &commission_currency,
            -commission,
            format!("commission {from_memo}"),
        ));
    }

    let mut fx_txs = Vec::new();
    for (currency, amount, memo) in deltas {
        if currency.is_default() || amount.is_zero() {
            continue;
        }
        fx_txs.push(fx_csv_tx(
            tx,
            trade_date,
            currency,
            amount,
            with_orig_memo(memo),
        )?);
    }
    Ok(fx_txs)
}

/// Generates the FX txs for all foreign-currency Buys and Sells in `txs`.
/// Txs in registered affiliates are skipped, since their FX holdings have no
/// ACB. Existing FX txs in `txs` are ignored.
///
/// The returned txs are sorted, with read_index values in output order.
pub fn generate_fx_txs(
    txs: &[CsvTx],
    err_stream: &mut WriteHandle,
) -> Result<Vec<CsvTx>, SError> {
    let mut fx_txs = Vec::new();
    let mut n_registered_skipped = 0;
    for tx in txs {
        if tx.security.as_deref().map(is_fx_security).unwrap_or(false) {
            continue;
        }
        if tx.affiliate.as_ref().map(|af| af.registered()).unwrap_or(false) {
            n_registered_skipped += 1;
            continue;
        }
        fx_txs.extend(fx_txs_for_tx(tx, err_stream)?);
    }
    if n_registered_skipped > 0 {
        write_errln!(
            err_stream,
            "Note: Skipped {n_registered_skipped} tx(s) in registered affiliates"
        );
    }
    sort_and_reindex(&mut fx_txs);
    Ok(fx_txs)
}

fn sort_and_reindex(txs: &mut Vec<CsvTx>) {
    // Stable, so txs on the same day keep their relative order.
    txs.sort_by_key(|tx| (sort_date(tx), same_day_rank(tx)));
    for (i, tx) in txs.iter_mut().enumerate() {
        tx.read_index = i as u32;
    }
}

fn check_no_existing_fx(txs: &[CsvTx]) -> Result<(), SError> {
    let existing: Vec<&CsvTx> = txs
        .iter()
        .filter(|tx| tx.security.as_deref().map(is_fx_security).unwrap_or(false))
        .collect();
    if existing.is_empty() {
        return Ok(());
    }
    let examples: Vec<String> =
        existing.iter().take(3).map(|t| tx_desc(t)).collect();
    Err(format!(
        "Input already contains {} FX tx(s) (eg. {}). Generating more may \
         double-count FX holdings. Filter the input down to the trades which need \
         FX txs, or use --allow-existing-fx to proceed anyway.",
        existing.len(),
        examples.join(", ")
    ))
}

pub fn run_fx_gen(
    csv_readers: &mut [DescribedReader],
    options: &FxGenOptions,
    out: &mut dyn Write,
    err_stream: &mut WriteHandle,
) -> Result<(), SError> {
    let parse_options = TxCsvParseOptions {
        date_format: None,
        warn_duplicate_txs: false,
    };
    let mut txs = Vec::new();
    for reader in csv_readers.iter_mut() {
        let read_index = txs.len() as u32;
        txs.extend(parse_tx_csv(
            reader,
            read_index,
            &parse_options,
            err_stream,
        )?);
    }

    if !options.allow_existing_fx {
        check_no_existing_fx(&txs)?;
    }

    let fx_txs = generate_fx_txs(&txs, err_stream)?;

    let out_txs = if options.merged {
        txs.extend(fx_txs);
        sort_and_reindex(&mut txs);
        txs
    } else {
        fx_txs
    };

    write_txs_to_csv(&out_txs, out).map_err(|e| format!("Failed to write CSV: {e}"))
}

#[cfg(test)]
mod tests {
    use rust_decimal_macros::dec;

    use super::*;
    use crate::portfolio::Affiliate;
    use crate::testlib::assert_vec_eq;
    use crate::util::date::parse_standard_date;

    fn date(s: &str) -> Date {
        parse_standard_date(s).unwrap()
    }

    fn tx(sec: &str, action: TxAction, date_s: &str, curr: &str) -> CsvTx {
        CsvTx {
            security: Some(sec.to_string()),
            trade_date: Some(date(date_s)),
            settlement_date: Some(date(date_s)),
            action: Some(action),
            shares: Some(dec!(10)),
            amount_per_share: Some(dec!(5)),
            commission: Some(dec!(1)),
            tx_currency: Some(Currency::new(curr)),
            ..CsvTx::default()
        }
    }

    fn summary(txs: &[CsvTx]) -> Vec<(String, TxAction, Decimal, String)> {
        txs.iter()
            .map(|t| {
                (
                    t.security.clone().unwrap(),
                    t.action.unwrap(),
                    t.shares.unwrap(),
                    t.trade_date.unwrap().to_string(),
                )
            })
            .collect()
    }

    fn s(
        sec: &str,
        a: TxAction,
        n: Decimal,
        d: &str,
    ) -> (String, TxAction, Decimal, String) {
        (sec.to_string(), a, n, d.to_string())
    }

    fn gen(txs: &[CsvTx]) -> Vec<CsvTx> {
        generate_fx_txs(txs, &mut WriteHandle::empty_write_handle()).unwrap()
    }

    #[test]
    fn test_buy_and_sell() {
        let fx = gen(&[
            tx("FOO", TxAction::Buy, "2024-01-02", "USD"),
            tx("FOO", TxAction::Sell, "2024-01-05", "USD"),
        ]);
        assert_vec_eq(
            summary(&fx),
            vec![
                // 10 * 5 + 1
                s("USD.FX", TxAction::Sell, dec!(51), "2024-01-02"),
                // 10 * 5 - 1
                s("USD.FX", TxAction::Buy, dec!(49), "2024-01-05"),
            ],
        );
        assert_eq!(fx[0].amount_per_share, Some(dec!(1)));
        assert_eq!(fx[0].tx_currency, Some(Currency::usd()));
        assert_eq!(fx[0].tx_curr_to_local_exchange_rate, None);
        assert_eq!(fx[0].memo.as_deref(), Some("from FOO Buy"));
    }

    #[test]
    fn test_skips() {
        let mut registered = tx("FOO", TxAction::Buy, "2024-01-02", "USD");
        registered.affiliate = Some(Affiliate::default_registered());
        let mut roc = tx("FOO", TxAction::Roc, "2024-01-02", "USD");
        roc.shares = None;
        let fx = gen(&[
            tx("FOO", TxAction::Buy, "2024-01-02", "CAD"),
            tx("USD.FX", TxAction::Buy, "2024-01-02", "USD"),
            registered,
            roc,
        ]);
        assert_vec_eq(fx, vec![]);
    }

    #[test]
    fn test_zero_amount_skipped() {
        let mut t = tx("FOO", TxAction::Sell, "2024-01-02", "USD");
        t.amount_per_share = Some(dec!(0.1));
        assert_vec_eq(gen(&[t]), vec![]);
    }

    #[test]
    fn test_separate_commission_currency() {
        // USD trade with a CAD commission: commission doesn't touch USD.
        let mut t = tx("FOO", TxAction::Buy, "2024-01-02", "USD");
        t.commission_currency = Some(Currency::cad());
        assert_vec_eq(
            summary(&gen(&[t])),
            vec![s("USD.FX", TxAction::Sell, dec!(50), "2024-01-02")],
        );

        // CAD trade with a USD commission: only the commission is USD.
        let mut t = tx("FOO", TxAction::Buy, "2024-01-02", "CAD");
        t.commission_currency = Some(Currency::usd());
        t.memo = Some("orig".to_string());
        let fx = gen(&[t]);
        assert_vec_eq(
            summary(&fx),
            vec![s("USD.FX", TxAction::Sell, dec!(1), "2024-01-02")],
        );
        assert_eq!(fx[0].memo.as_deref(), Some("commission from FOO Buy; orig"));
    }

    #[test]
    fn test_unsupported_currency() {
        let res = generate_fx_txs(
            &[tx("FOO", TxAction::Buy, "2024-01-02", "EUR")],
            &mut WriteHandle::empty_write_handle(),
        );
        assert!(res.unwrap_err().contains("EUR not supported"));
    }

    #[test]
    fn test_same_day_buys_before_sells() {
        let fx = gen(&[
            tx("FOO", TxAction::Buy, "2024-01-03", "USD"),
            tx("BAR", TxAction::Buy, "2024-01-02", "USD"),
            tx("BAR", TxAction::Sell, "2024-01-02", "USD"),
        ]);
        assert_vec_eq(
            summary(&fx),
            vec![
                s("USD.FX", TxAction::Buy, dec!(49), "2024-01-02"),
                s("USD.FX", TxAction::Sell, dec!(51), "2024-01-02"),
                s("USD.FX", TxAction::Sell, dec!(51), "2024-01-03"),
            ],
        );
        assert_eq!(
            fx.iter().map(|t| t.read_index).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    fn run(
        csv: &str,
        merged: bool,
        allow_existing_fx: bool,
    ) -> Result<String, SError> {
        let mut out = Vec::new();
        run_fx_gen(
            &mut [DescribedReader::from_string(
                "test.csv".to_string(),
                csv.to_string(),
            )],
            &FxGenOptions {
                merged,
                allow_existing_fx,
            },
            &mut out,
            &mut WriteHandle::empty_write_handle(),
        )?;
        Ok(String::from_utf8(out).unwrap())
    }

    const CSV_HEADER: &str = "security,trade date,settlement date,action,shares,\
        amount/share,commission,currency,exchange rate,memo\n";

    #[test]
    fn test_run_fx_only_and_merged() {
        let csv = CSV_HEADER.to_string()
            + "FOO,2024-01-02,2024-01-03,Buy,10,5,1,USD,1.3,\n"
            + "BAR,2024-01-01,2024-01-02,Buy,1,1,0,CAD,,\n";

        let out = run(&csv, false, false).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(
            lines[1].starts_with("USD.FX,2024-01-02,2024-01-02,Sell,51,1.00,"),
            "{out}"
        );

        let out = run(&csv, true, false).unwrap();
        let secs: Vec<&str> =
            out.lines().skip(1).map(|l| l.split(',').next().unwrap()).collect();
        assert_eq!(secs, vec!["BAR", "USD.FX", "FOO"], "{out}");
    }

    #[test]
    fn test_run_existing_fx() {
        let csv = CSV_HEADER.to_string()
            + "FOO,2024-01-02,2024-01-03,Buy,10,5,1,USD,1.3,\n"
            + "USD.FX,2024-01-01,2024-01-01,Buy,100,1,0,USD,,\n";

        let err = run(&csv, false, false).unwrap_err();
        assert!(err.contains("--allow-existing-fx"), "{err}");

        let out = run(&csv, false, true).unwrap();
        assert_eq!(out.lines().count(), 2, "{out}");
    }
}
