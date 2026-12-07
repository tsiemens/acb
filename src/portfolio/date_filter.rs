//! Display-only date filtering of delta lists.
//!
//! ACB must always be calculated from the full tx history, so this is applied to
//! the computed deltas, and only affects which rows are rendered.

use std::collections::HashMap;
use std::rc::Rc;

use time::Date;

use crate::util::date::DateRange;
use crate::util::decimal::GreaterEqualZeroDecimal;

use super::bookkeeping::{DeltaListResult, TxDeltaListError};
use super::{
    Affiliate, BalanceTxSpecifics, PortfolioSecurityStatus, Security, Tx,
    TxActionSpecifics, TxDelta,
};

pub const OPENING_BALANCE_MEMO: &str = "Opening balance (display only)";

/// Returns true if the range excludes anything before some date. That is, if
/// rendering it might need opening balances.
pub fn date_range_has_start(range: &DateRange) -> bool {
    range.start > Date::MIN
}

/// Makes a display-only delta for an affiliate's position as of the day before
/// `start`, rendered like a Balance tx.
fn make_opening_balance_delta(
    last_status: &PortfolioSecurityStatus,
    affiliate: &Affiliate,
    all_affiliate_share_balance: GreaterEqualZeroDecimal,
    start: Date,
) -> TxDelta {
    let date = start.previous_day().unwrap_or(start);
    let tx = Tx {
        security: last_status.security.clone(),
        trade_date: date,
        settlement_date: date,
        action_specifics: TxActionSpecifics::Balance(BalanceTxSpecifics {
            shares: last_status.share_balance,
            total_acb: last_status.total_acb,
        }),
        memo: OPENING_BALANCE_MEMO.to_string(),
        affiliate: affiliate.clone(),
        read_index: 0,
    };
    let pre_status = PortfolioSecurityStatus {
        security: last_status.security.clone(),
        share_balance: GreaterEqualZeroDecimal::zero(),
        all_affiliate_share_balance: GreaterEqualZeroDecimal::try_from(
            *all_affiliate_share_balance - *last_status.share_balance,
        )
        .unwrap_or(GreaterEqualZeroDecimal::zero()),
        total_acb: last_status.total_acb.map(|_| GreaterEqualZeroDecimal::zero()),
    };
    let post_status = PortfolioSecurityStatus {
        all_affiliate_share_balance,
        ..last_status.clone()
    };
    TxDelta {
        tx,
        pre_status: Rc::new(pre_status),
        post_status: Rc::new(post_status),
        capital_gain: None,
        sfl: None,
        display_only: true,
    }
}

/// Returns only the deltas settling within `range`, preceded by a display-only
/// opening balance delta for each affiliate holding a position (shares or ACB)
/// as of the day before the range starts.
///
/// Deltas must be sorted by settlement date (as delta lists are).
pub fn filter_deltas_to_date_range(
    deltas: &[TxDelta],
    range: &DateRange,
) -> Vec<TxDelta> {
    // Latest status for each affiliate before the range (in first-seen order).
    let mut last_statuses = Vec::<(Affiliate, Rc<PortfolioSecurityStatus>)>::new();
    let mut last_all_affiliate_shares = GreaterEqualZeroDecimal::zero();
    let mut in_range = Vec::<TxDelta>::new();

    for d in deltas {
        let date = d.tx.settlement_date;
        if date < range.start {
            last_all_affiliate_shares = d.post_status.all_affiliate_share_balance;
            if d.tx.affiliate.is_global() {
                continue;
            }
            match last_statuses.iter_mut().find(|(af, _)| *af == d.tx.affiliate) {
                Some(entry) => entry.1 = d.post_status.clone(),
                None => last_statuses
                    .push((d.tx.affiliate.clone(), d.post_status.clone())),
            }
        } else if date <= range.end {
            in_range.push(d.clone());
        }
    }

    let mut filtered: Vec<TxDelta> = last_statuses
        .iter()
        .filter(|(_, st)| {
            !st.share_balance.is_zero()
                || st.total_acb.is_some_and(|acb| !acb.is_zero())
        })
        .map(|(af, st)| {
            make_opening_balance_delta(
                st,
                af,
                last_all_affiliate_shares,
                range.start,
            )
        })
        .collect();
    filtered.extend(in_range);
    filtered
}

/// Applies filter_deltas_to_date_range to every security.
///
/// Securities left with nothing to render (no deltas in the range and no open
/// position before it) are dropped, unless they have an error.
pub fn filter_delta_results_to_date_range(
    deltas_by_sec: HashMap<Security, DeltaListResult>,
    range: &DateRange,
) -> HashMap<Security, DeltaListResult> {
    deltas_by_sec
        .into_iter()
        .filter_map(|(sec, res)| {
            let res = match res.0 {
                Ok(deltas) => {
                    let filtered = filter_deltas_to_date_range(&deltas, range);
                    if filtered.is_empty() {
                        return None;
                    }
                    DeltaListResult(Ok(filtered))
                }
                Err(e) => DeltaListResult(Err(TxDeltaListError {
                    partial_deltas: filter_deltas_to_date_range(
                        &e.partial_deltas,
                        range,
                    ),
                    ..e
                })),
            };
            Some((sec, res))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use rust_decimal_macros::dec;
    use time::{Date, Month};

    use super::*;
    use crate::portfolio::bookkeeping::txs_to_delta_list;
    use crate::portfolio::testlib::TTx;
    use crate::portfolio::{TxAction as A, TxDelta};

    use crate::gezdec as gez;

    fn def<T: Default>() -> T {
        Default::default()
    }

    fn date(y: i32, m: Month, d: u8) -> Date {
        Date::from_calendar_date(y, m, d).unwrap()
    }

    fn summarize(deltas: &[TxDelta]) -> Vec<(String, String, String, String)> {
        deltas
            .iter()
            .map(|d| {
                (
                    d.tx.settlement_date.to_string(),
                    format!(
                        "{} {}",
                        d.tx.action().pretty_str(),
                        d.tx.affiliate.name()
                    ),
                    d.post_status.share_balance.to_string(),
                    format!("{:?}", d.post_status.total_acb.map(|v| *v)),
                )
            })
            .collect()
    }

    #[test]
    #[rustfmt::skip]
    fn test_filter_deltas_to_date_range() {
        // TTx days are offsets from 2017-01-03 (trade), settling 2 days later.
        let txs = vec![
            TTx{t_day: 0, act: A::Buy, shares: gez!(10), price: gez!(1), ..def()}.x(),
            TTx{t_day: 1, act: A::Buy, shares: gez!(5), price: gez!(2), af_name: "B", ..def()}.x(),
            TTx{t_day: 2, act: A::Buy, shares: gez!(7), price: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{t_day: 3, act: A::Sell, shares: gez!(5), price: gez!(3), af_name: "B", ..def()}.x(),
            TTx{t_day: 10, act: A::Sell, shares: gez!(4), price: gez!(3), ..def()}.x(),
            TTx{t_day: 20, act: A::Buy, shares: gez!(1), price: gez!(3), ..def()}.x(),
        ];
        let deltas = txs_to_delta_list(&txs).unwrap_full_deltas();
        let settle = |i: usize| deltas[i].tx.settlement_date;

        // Start after the first four txs. B has no position, so gets no opening
        // balance. The opening rows are dated the day before the start.
        let range = DateRange::new(settle(4), Date::MAX);
        let filtered = filter_deltas_to_date_range(&deltas, &range);
        let opening_date = settle(4).previous_day().unwrap().to_string();
        assert_eq!(summarize(&filtered), vec![
            (opening_date.clone(), "Balance Default".to_string(), "10".to_string(),
             format!("{:?}", Some(dec!(10)))),
            (opening_date.clone(), "Balance Default (R)".to_string(), "7".to_string(),
             "None".to_string()),
            (settle(4).to_string(), "Sell Default".to_string(), "6".to_string(),
             format!("{:?}", Some(dec!(6)))),
            (settle(5).to_string(), "Buy Default".to_string(), "7".to_string(),
             format!("{:?}", Some(dec!(9)))),
        ]);
        // Opening balances show the total for all affiliates as of the start
        assert_eq!(*filtered[0].post_status.all_affiliate_share_balance, dec!(17));
        assert_eq!(*filtered[1].post_status.all_affiliate_share_balance, dec!(17));
        assert_eq!(filtered[0].tx.memo, OPENING_BALANCE_MEMO);
        assert!(filtered[0].display_only && filtered[1].display_only);
        assert!(filtered[2..].iter().all(|d| !d.display_only));
        assert_eq!(filtered[0].capital_gain, None);
        // Real deltas are untouched
        assert_eq!(filtered[2].capital_gain, deltas[4].capital_gain);

        // End date excludes later txs. No start means no opening balances.
        let range = DateRange::new(Date::MIN, settle(3));
        let filtered = filter_deltas_to_date_range(&deltas, &range);
        assert_eq!(filtered.len(), 4);
        assert!(filtered.iter().all(|d| !d.display_only));

        // Range with no deltas, but an open position
        let range = DateRange::new(date(2030, Month::January, 1), Date::MAX);
        let filtered = filter_deltas_to_date_range(&deltas, &range);
        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|d| d.display_only));

        // Range entirely before any deltas
        let range = DateRange::new(date(2000, Month::January, 1),
                                   date(2000, Month::December, 31));
        assert!(filter_deltas_to_date_range(&deltas, &range).is_empty());
    }

    #[test]
    #[rustfmt::skip]
    fn test_filter_delta_results_to_date_range() {
        let txs = vec![
            TTx{t_day: 0, act: A::Buy, shares: gez!(10), price: gez!(1), ..def()}.x(),
            TTx{t_day: 1, act: A::Sell, shares: gez!(10), price: gez!(1), ..def()}.x(),
        ];
        let mut by_sec = HashMap::new();
        by_sec.insert("FOO".to_string(), txs_to_delta_list(&txs));
        by_sec.insert("ERR".to_string(), DeltaListResult(Err(TxDeltaListError::new(
            vec![], "oops".to_string()))));

        // FOO is closed before the range, so is dropped. Errors are kept.
        let range = DateRange::new(date(2030, Month::January, 1), Date::MAX);
        let filtered = filter_delta_results_to_date_range(by_sec, &range);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered["ERR"].0.as_ref().unwrap_err().err_msg, "oops");
    }
}
