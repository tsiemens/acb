//! Holdings (open positions) as of a date.
//!
//! ACB is always calculated from the full tx history. Holdings are read from the
//! resulting deltas, so later txs do not affect the values, except where they
//! legitimately affect earlier ones (e.g. a repurchase making an earlier loss
//! superficial).

use std::collections::HashMap;
use std::rc::Rc;

use time::Date;

use super::bookkeeping::DeltaListResult;
use super::{Affiliate, PortfolioSecurityStatus, Security};

pub struct Holding {
    pub security: Security,
    pub affiliate: Affiliate,
    pub status: Rc<PortfolioSecurityStatus>,
    /// Settlement date of the affiliate's last tx in the security, on or before
    /// the as-of date.
    pub last_settlement_date: Date,
}

/// A security whose holdings could not be determined.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct HoldingsError {
    pub security: Security,
    pub err_msg: String,
    /// Settlement date of the tx which caused the error, if known.
    pub err_settlement_date: Option<Date>,
}

impl std::fmt::Display for HoldingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.security, self.err_msg)
    }
}

pub struct Holdings {
    /// Sorted by security, then affiliate name.
    pub holdings: Vec<Holding>,
    /// Sorted by security.
    pub errors: Vec<HoldingsError>,
}

/// Gets each (security, affiliate) position with a non-zero share balance or
/// ACB, as of the end of `as_of` (by settlement date).
///
/// Errors in txs settling after `as_of` are ignored, since they do not affect
/// the position as of `as_of`.
pub fn get_holdings_as_of(
    deltas_by_sec: &HashMap<Security, DeltaListResult>,
    as_of: Date,
) -> Holdings {
    let mut holdings = Vec::<Holding>::new();
    let mut errors = Vec::<HoldingsError>::new();

    for (sec, deltas_res) in deltas_by_sec {
        if let Err(e) = &deltas_res.0 {
            // If the failing tx's date is unknown, we can't trust any of it.
            if e.err_settlement_date.map_or(true, |d| d <= as_of) {
                errors.push(HoldingsError {
                    security: sec.clone(),
                    err_msg: e.err_msg.clone(),
                    err_settlement_date: e.err_settlement_date,
                });
                continue;
            }
        }

        // Latest status for each affiliate (in first-seen order)
        let mut sec_holdings = Vec::<Holding>::new();
        for d in deltas_res.deltas_or_partial_deltas() {
            if d.tx.settlement_date > as_of {
                // Deltas are sorted by settlement date
                break;
            }
            if d.tx.affiliate.is_global() {
                continue;
            }
            match sec_holdings.iter_mut().find(|h| h.affiliate == d.tx.affiliate) {
                Some(h) => {
                    h.status = d.post_status.clone();
                    h.last_settlement_date = d.tx.settlement_date;
                }
                None => sec_holdings.push(Holding {
                    security: sec.clone(),
                    affiliate: d.tx.affiliate.clone(),
                    status: d.post_status.clone(),
                    last_settlement_date: d.tx.settlement_date,
                }),
            }
        }

        holdings.extend(sec_holdings.into_iter().filter(|h| {
            !h.status.share_balance.is_zero()
                || h.status.total_acb.is_some_and(|acb| !acb.is_zero())
        }));
    }

    holdings.sort_by(|a, b| {
        (&a.security, a.affiliate.name()).cmp(&(&b.security, b.affiliate.name()))
    });
    errors.sort();

    Holdings { holdings, errors }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rust_decimal_macros::dec;
    use time::{Date, Month};

    use super::{get_holdings_as_of, Holdings};
    use crate::portfolio::bookkeeping::{txs_to_delta_list, DeltaListResult};
    use crate::portfolio::testlib::TTx;
    use crate::portfolio::{SplitRatio, Tx, TxAction as A};

    use crate::gezdec as gez;

    fn def<T: Default>() -> T {
        Default::default()
    }

    fn date(y: i32, m: Month, d: u8) -> Date {
        Date::from_calendar_date(y, m, d).unwrap()
    }

    fn by_sec(sec_txs: Vec<(&str, Vec<Tx>)>) -> HashMap<String, DeltaListResult> {
        sec_txs
            .into_iter()
            .map(|(sec, txs)| (sec.to_string(), txs_to_delta_list(&txs)))
            .collect()
    }

    /// (security, affiliate, shares, total acb, last settlement date)
    fn summarize(
        h: &Holdings,
    ) -> Vec<(
        String,
        String,
        String,
        Option<rust_decimal::Decimal>,
        String,
    )> {
        h.holdings
            .iter()
            .map(|h| {
                (
                    h.security.clone(),
                    h.affiliate.name().to_string(),
                    h.status.share_balance.to_string(),
                    h.status.total_acb.map(|v| *v),
                    h.last_settlement_date.to_string(),
                )
            })
            .collect()
    }

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    #[rustfmt::skip]
    fn test_get_holdings_as_of() {
        // TTx days are offsets from 2017-01-01 (trade), settling 2 days later.
        let foo_txs = vec![
            TTx{sec: s("FOO"), t_day: 0, act: A::Buy, shares: gez!(10), price: gez!(1), ..def()}.x(),
            TTx{sec: s("FOO"), t_day: 1, act: A::Buy, shares: gez!(5), price: gez!(2), af_name: "B", ..def()}.x(),
            TTx{sec: s("FOO"), t_day: 2, act: A::Buy, shares: gez!(7), price: gez!(2), af_name: "(R)", ..def()}.x(),
            // B sells out
            TTx{sec: s("FOO"), t_day: 3, act: A::Sell, shares: gez!(5), price: gez!(3), af_name: "B", ..def()}.x(),
            // RoC and split after the last buy
            TTx{sec: s("FOO"), t_day: 4, act: A::Roc, price: gez!(0.1), ..def()}.x(),
            TTx{sec: s("FOO"), t_day: 5, act: A::Split, split: Some(SplitRatio::parse("2-for-1").unwrap()), ..def()}.x(),
            TTx{sec: s("FOO"), t_day: 5, act: A::Split, split: Some(SplitRatio::parse("2-for-1").unwrap()), af_name: "(R)", ..def()}.x(),
            // Later txs
            TTx{sec: s("FOO"), t_day: 20, act: A::Buy, shares: gez!(1), price: gez!(3), ..def()}.x(),
        ];
        let bar_txs = vec![
            TTx{sec: s("BAR"), t_day: 0, act: A::Buy, shares: gez!(10), price: gez!(2), ..def()}.x(),
            // Superficial loss: sell at a loss, then rebuy within 30 days.
            TTx{sec: s("BAR"), t_day: 2, act: A::Sell, shares: gez!(5), price: gez!(1), ..def()}.x(),
            TTx{sec: s("BAR"), t_day: 4, act: A::Buy, shares: gez!(5), price: gez!(1), ..def()}.x(),
        ];
        let deltas = by_sec(vec![("FOO", foo_txs), ("BAR", bar_txs)]);
        let settle_day = |d: i64| date(2017, Month::January, 3) + time::Duration::days(d);

        let h = get_holdings_as_of(&deltas, settle_day(10));
        assert!(h.errors.is_empty());
        assert_eq!(summarize(&h), vec![
            // ACB 20 - 10 (sold) + 5 (bought) + 5 (superficial loss adj.)
            (s("BAR"), s("Default"), s("10"), Some(dec!(20)), settle_day(4).to_string()),
            // ACB 10 - 1 (RoC), then split
            (s("FOO"), s("Default"), s("20"), Some(dec!(9)), settle_day(5).to_string()),
            (s("FOO"), s("Default (R)"), s("14"), None, settle_day(5).to_string()),
        ]);

        // The later buy is included at its settlement date
        let h = get_holdings_as_of(&deltas, settle_day(20));
        assert_eq!(summarize(&h)[1],
            (s("FOO"), s("Default"), s("21"), Some(dec!(12)), settle_day(20).to_string()));

        // B still holds as of its buy
        let h = get_holdings_as_of(&deltas, settle_day(1));
        assert_eq!(summarize(&h), vec![
            (s("BAR"), s("Default"), s("10"), Some(dec!(20)), settle_day(0).to_string()),
            (s("FOO"), s("B"), s("5"), Some(dec!(10)), settle_day(1).to_string()),
            (s("FOO"), s("Default"), s("10"), Some(dec!(10)), settle_day(0).to_string()),
        ]);

        // Before anything
        let h = get_holdings_as_of(&deltas, date(2000, Month::January, 1));
        assert!(h.holdings.is_empty());
    }

    #[test]
    #[rustfmt::skip]
    fn test_get_holdings_as_of_errors() {
        let txs = vec![
            TTx{t_day: 0, act: A::Buy, shares: gez!(10), price: gez!(1), ..def()}.x(),
            // Oversell
            TTx{t_day: 10, act: A::Sell, shares: gez!(20), price: gez!(1), ..def()}.x(),
        ];
        let deltas = by_sec(vec![("FOO", txs)]);
        let err_settle = date(2017, Month::January, 13);

        // Error after the date is ignored
        let h = get_holdings_as_of(&deltas, err_settle.previous_day().unwrap());
        assert!(h.errors.is_empty());
        assert_eq!(h.holdings.len(), 1);
        assert_eq!(h.holdings[0].status.share_balance.to_string(), "10");

        // Error on or before the date
        let h = get_holdings_as_of(&deltas, err_settle);
        assert!(h.holdings.is_empty());
        assert_eq!(h.errors.len(), 1);
        assert_eq!(h.errors[0].security, "FOO");
        assert_eq!(h.errors[0].err_settlement_date, Some(err_settle));
        assert!(h.errors[0].to_string().starts_with("FOO: "), "{}", h.errors[0]);
    }
}
