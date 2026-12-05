use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use rust_decimal::Decimal;
use time::Date;
use tracing::debug;

use crate::{
    portfolio::{
        bookkeeping::superficial_loss::{
            get_first_day_in_superficial_loss_period,
            get_last_day_in_superficial_loss_period,
        },
        Affiliate, SFLInput,
    },
    util::decimal::LessEqualZeroDecimal,
};

use super::{PortfolioSecurityStatus, Security, Tx, TxDelta};

type Warning = String;

#[derive(Debug)]
struct SummaryRanges {
    latest_delta_in_summary_range_idx: usize,
    latest_summarizable_delta_idx: Option<usize>,
}

const GET_SUMMARY_RANGE_DELTA_INDICIES_WARN: &str =
    "No transactions in the summary period";

fn get_summary_range_delta_indicies(
    latest_date: Date,
    deltas: &Vec<TxDelta>,
) -> Option<SummaryRanges> {
    // Step 1: Find the latest Delta <= latest_date
    let mut latest_delta_in_summary_range_idx: Option<usize> = None;
    for (i, delta) in deltas.iter().enumerate() {
        if delta.tx.settlement_date > latest_date {
            break;
        }
        latest_delta_in_summary_range_idx = Some(i);
    }
    let latest_delta_in_summary_range_idx = match latest_delta_in_summary_range_idx {
        Some(v) => v,
        None => {
            return None;
        }
    };

    // Step 2: determine if any of the TXs within 30 days of latestDate are
    // superficial losses.
    // If any are, save the date 30 days prior to it (firstSuperficialLossPeriodDay)
    let latest_in_summary_tx = &deltas[latest_delta_in_summary_range_idx].tx;
    let latest_in_summary_date: Date = latest_in_summary_tx.settlement_date;
    let mut tx_in_summary_overlaps_superficial_loss = false;
    let mut first_superficial_loss_period_day =
        Date::from_calendar_date(3000, time::Month::January, 1).unwrap();
    // for _, delta := range deltas[latestDeltaInSummaryRangeIdx+1:] {
    for delta in &deltas[latest_delta_in_summary_range_idx + 1..] {
        if delta.is_superficial_loss() {
            first_superficial_loss_period_day =
                get_first_day_in_superficial_loss_period(delta.tx.settlement_date);
            tx_in_summary_overlaps_superficial_loss =
                latest_in_summary_date >= first_superficial_loss_period_day;
            if tx_in_summary_overlaps_superficial_loss {
                debug!(
                    "get_summary_range_delta_indicies: {} tx in {} settled on {} is in SFL period \
                    (starting {}) of tx settled on {} (SFL of {})",
                    latest_in_summary_tx.security, latest_in_summary_tx.affiliate.name(),
                    latest_in_summary_tx.settlement_date, first_superficial_loss_period_day,
                    delta.tx.settlement_date, *delta.sfl.as_ref().unwrap().superficial_loss,
                );
            }
            break;
        }
    }

    // Step 3: Find the latest TX in the summary period that can't affect any
    // unsummarized superficial losses.
    let mut latest_summarizable_delta_idx: Option<usize> = None;
    if tx_in_summary_overlaps_superficial_loss {
        // Find the txs which we wanted to summarize, but can't because they can affect
        // this superficial loss' partial calculation.
        // This will be any tx within the 30 day period of the first superficial loss
        // after the summary boundary, but also every tx within the 30 period
        // of any superficial loss at the end of the summary range.
        let mut latest_summarizable_date: Option<Date> = None;
        for i in (0..=latest_delta_in_summary_range_idx).rev() {
            let delta = &deltas[i];
            if delta.tx.settlement_date < first_superficial_loss_period_day {
                latest_summarizable_delta_idx = Some(i);
                latest_summarizable_date = Some(delta.tx.settlement_date);
                break;
            }
            if delta.is_superficial_loss() {
                // We've encountered another superficial loss within the summary
                // range. This can be affected by previous txs, so we need to now push
                // up the period where we can't find any txs.
                first_superficial_loss_period_day =
                    get_first_day_in_superficial_loss_period(
                        delta.tx.settlement_date,
                    );
            }
        }
        debug!(
            "   latestSummarizableDeltaIdx: {:?} ({:?})",
            latest_summarizable_delta_idx, latest_summarizable_date
        );
    } else {
        latest_summarizable_delta_idx = Some(latest_delta_in_summary_range_idx)
    }

    Some(SummaryRanges {
        latest_delta_in_summary_range_idx: latest_delta_in_summary_range_idx,
        latest_summarizable_delta_idx: latest_summarizable_delta_idx,
    })
}

/// An affiliate's position in a single security as of some date.
#[derive(Debug, Clone)]
pub struct AffiliatePosition {
    pub affiliate: Affiliate,
    /// Settlement date of the affiliate's latest tx on or before the requested date.
    pub as_of: Date,
    /// The affiliate's status after that tx.
    pub status: Rc<PortfolioSecurityStatus>,
}

/// Returns the position of each affiliate in `deltas` (which must all be for the
/// same security) after the last of their txs in `deltas`.
///
/// The result is sorted by affiliate id, for determinism.
pub fn affiliate_positions(deltas: &[TxDelta]) -> Vec<AffiliatePosition> {
    let mut positions = HashMap::<&Affiliate, AffiliatePosition>::new();
    for delta in deltas {
        positions.insert(
            &delta.tx.affiliate,
            AffiliatePosition {
                affiliate: delta.tx.affiliate.clone(),
                as_of: delta.tx.settlement_date,
                status: delta.post_status.clone(),
            },
        );
    }
    let mut positions: Vec<AffiliatePosition> = positions.into_values().collect();
    positions.sort_by(|a, b| a.affiliate.id().cmp(b.affiliate.id()));
    positions
}

/// Returns the position of each affiliate in `deltas` (which must all be for the
/// same security, sorted by settlement date) as of the end of `date`.
///
/// Affiliates with no txs on or before `date` are omitted. The result is sorted
/// by affiliate id, for determinism.
pub fn affiliate_positions_as_of(
    deltas: &[TxDelta],
    date: Date,
) -> Vec<AffiliatePosition> {
    let end = deltas.partition_point(|d| d.tx.settlement_date <= date);
    affiliate_positions(&deltas[..end])
}

const SHARE_BALANCE_ZERO_WARNING: &str =
    "Share balance at the end of the summarized period was zero";

/// Summarizes an affiliate's position as a single Balance (its share balance
/// and total ACB), dated at its latest summarized tx, when the balance was
/// actually held. Being dated within the summarized period is fine, since a
/// Balance is not an acquisition for superficial loss purposes.
///
/// Zero share balances are omitted (with a warning).
fn make_simple_summary_txs(pos: &AffiliatePosition) -> (Vec<Tx>, Vec<Warning>) {
    let status = &pos.status;
    if status.share_balance.is_zero() {
        return (Vec::new(), vec![SHARE_BALANCE_ZERO_WARNING.to_string()]);
    }
    let summary_tx = Tx {
        security: status.security.clone(),
        // Use same day for TradeDate and SettlementDate, since this is not
        // a real trade, and has no exchange rate to depend on the trade date.
        trade_date: pos.as_of,
        settlement_date: pos.as_of,
        action_specifics: super::TxActionSpecifics::Balance(
            super::BalanceTxSpecifics {
                shares: status.share_balance,
                total_acb: status.total_acb,
            },
        ),
        memo: "Summary balance".to_string(),
        affiliate: pos.affiliate.clone(),
        read_index: 0,
    };
    (vec![summary_tx], Vec::new())
}

/// Summarizes an affiliate's position, while preserving their annual capital
/// gains.
///
/// Emits one SummaryGain per year that had capital gains/losses, dated Jan 1 of
/// that year, followed by the same Balance as the simple summary (see
/// `make_simple_summary_txs`). The gains always precede the Balance, since
/// they come from the affiliate's summarized txs, the latest of which the
/// Balance is dated at.
///
/// `summarized_deltas` are all of the deltas being summarized (for all affiliates).
fn make_annual_gains_summary_txs(
    summarized_deltas: &[TxDelta],
    pos: &AffiliatePosition,
) -> (Vec<Tx>, Vec<Warning>) {
    let af = &pos.affiliate;
    let mut yearly_cap_gains = BTreeMap::<i32, Decimal>::new();
    if !af.registered() {
        for delta in summarized_deltas {
            if delta.tx.affiliate != *af {
                continue;
            }
            if let Some(gain) = delta.capital_gain.filter(|g| !g.is_zero()) {
                *yearly_cap_gains
                    .entry(delta.tx.settlement_date.year())
                    .or_insert(Decimal::ZERO) += gain;
            }
        }
    }

    let mut summary_period_txs: Vec<Tx> = yearly_cap_gains
        .into_iter()
        .map(|(year, amount)| {
            let dt =
                Date::from_calendar_date(year, time::Month::January, 1).unwrap();
            Tx {
                security: pos.status.security.clone(),
                trade_date: dt,
                settlement_date: dt,
                action_specifics: super::TxActionSpecifics::SummaryGain(
                    super::SummaryGainTxSpecifics { amount },
                ),
                memo: format!("{year} gain summary"),
                affiliate: af.clone(),
                read_index: 0,
            }
        })
        .collect();

    let (balance_txs, _) = make_simple_summary_txs(pos);
    summary_period_txs.extend(balance_txs);

    // Only warn if there is nothing at all to carry forward.
    let warnings = if summary_period_txs.is_empty() {
        vec![SHARE_BALANCE_ZERO_WARNING.to_string()]
    } else {
        Vec::new()
    };
    (summary_period_txs, warnings)
}

/// Return a slice of Txs which can summarise all txs in `deltas` up to `latest_date`.
/// Multiple Txs might be returned if it is not possible to accurately summarise
/// in a single Tx without altering superficial losses (and preserving overall
/// capital gains?)
///
/// Note that `deltas` should provide all TXs for 60 days after latest_date, otherwise
/// the summary may become innacurate/problematic if a new TX were added within
/// that 60 day period after, and introduced a new superficial loss within 30 days
/// of the summary.
///
/// eg 1. (cannot be summarized)
/// 2021-11-05 BUY  1  @ 1.50
/// 2021-12-05 BUY  11 @ 1.50
/// 2022-01-01 SELL 10 @ 1.00
///
/// Return: summary Txs, user warnings
fn make_summary_txs(
    latest_date: Date,
    deltas: &Vec<TxDelta>,
    split_annual_gains: bool,
) -> (Vec<Tx>, Vec<Warning>) {
    tracing::trace!("make_summary_txs: latest_date = {}", latest_date);

    let summary_range = match get_summary_range_delta_indicies(latest_date, deltas) {
        Some(v) => v,
        None => {
            return (
                Vec::new(),
                vec![GET_SUMMARY_RANGE_DELTA_INDICIES_WARN.to_string()],
            );
        }
    };

    tracing::trace!("make_summary_txs {summary_range:#?}");

    // The position of each affiliate at the end of the summarizable range. Not all
    // affiliates will have one.
    let summarized_deltas: &[TxDelta] =
        match summary_range.latest_summarizable_delta_idx {
            Some(idx) => &deltas[..=idx],
            None => &[],
        };
    let positions = affiliate_positions(summarized_deltas);

    let mut summary_period_txs = Vec::<Tx>::new();
    let mut warnings = HashSet::<String>::new();
    for pos in &positions {
        let (af_sum_txs, warns) = if split_annual_gains {
            make_annual_gains_summary_txs(summarized_deltas, pos)
        } else {
            make_simple_summary_txs(pos)
        };
        summary_period_txs.extend(af_sum_txs.into_iter());
        warnings.extend(warns.into_iter());
    }

    // Sort all of the txs. First, set their read_index, so that we
    // can tie-break. This will be unset after the sort, since these
    // read_indexes are bogus, and would conflict with those on the
    // existing non-summary Txs.
    for (i, tx) in summary_period_txs.iter_mut().enumerate() {
        tx.read_index = i as u32;
    }
    summary_period_txs.sort();
    for tx in summary_period_txs.iter_mut() {
        tx.read_index = 0;
    }

    // Find all unsummarizable Txs, and append them after the summary Txs
    let unsummarizable_deltas: Vec<&TxDelta> =
        if let Some(latest_summarizable_delta_idx) =
            summary_range.latest_summarizable_delta_idx
        {
            let first_unsumarizable_delta_idx = latest_summarizable_delta_idx + 1;
            deltas[first_unsumarizable_delta_idx
                ..=summary_range.latest_delta_in_summary_range_idx]
                .iter()
                .collect()
        } else {
            // None of the deltas are summarizable
            deltas[..=summary_range.latest_delta_in_summary_range_idx]
                .iter()
                .collect()
        };

    if unsummarizable_deltas.len() > 0 {
        warnings.insert(
            format!(
                "Some transactions to be summarized (between {} and {}) could not be due to superficial-loss conflicts",
                unsummarizable_deltas.first().unwrap().tx.trade_date.to_string(),
                unsummarizable_deltas.last().unwrap().tx.trade_date.to_string(),

            )
        );
    }
    tracing::trace!(
        "make_summary_txs:   unsummarizable_deltas.len = {}",
        unsummarizable_deltas.len()
    );
    for delta in unsummarizable_deltas {
        let mut unsum_tx = delta.tx.clone();
        match &delta.sfl {
            Some(sfl) => {
                // The proess of generating the deltas will create Sfla Tx/Deltas, so
                // if we emit these as a csv, we MUST convert all SFL sales to have
                // explicit superficial losses.
                // Copy, and add add SFL
                match &mut unsum_tx.action_specifics {
                    crate::portfolio::TxActionSpecifics::Sell(sell_specs) => {
                        sell_specs.specified_superficial_loss = Some(SFLInput {
                            superficial_loss: LessEqualZeroDecimal::from(
                                sfl.superficial_loss,
                            ),
                            force: false,
                        });
                    }
                    _ => {
                        panic!(
                            "Superficial loss was not sell, but was {}",
                            unsum_tx.action()
                        );
                    }
                }
            }
            None => (),
        }

        summary_period_txs.push(unsum_tx);
    }

    // Check for warning against insufficient time waited since
    // last summary day.
    {
        let today = crate::util::date::today_local();
        let last_summarizable_delta =
            &deltas[summary_range.latest_delta_in_summary_range_idx];
        // Find the very latest day that could possibly ever affect or be affected by
        // the last tx. This should be 60 days.
        let last_affecting_day = get_last_day_in_superficial_loss_period(
            get_last_day_in_superficial_loss_period(
                last_summarizable_delta.tx.settlement_date,
            ),
        );
        if today <= last_affecting_day {
            warnings.insert(
                "The current date is such that new TXs could potentially alter how the \
                summary is created. You should wait 60 days after your latest \
                transaction within the summary period to generate the summary".to_string());
        }
    }

    (summary_period_txs, warnings.into_iter().collect())
}

pub struct CollectedSummaryData {
    pub txs: Vec<Tx>,
    // Warnings -> list of secs that encountered this warning
    pub warnings: HashMap<Warning, Vec<Security>>,
}

/// Public-facing wrapper for make_summary_txs, handling
/// many securities at once.
///
/// TODO summarize annually generally. ie, have the amount bought and sold each year
/// be accurate, as well as the gains/loss.
pub fn make_aggregate_summary_txs(
    latest_date: Date,
    deltas_by_sec: &HashMap<Security, Vec<TxDelta>>,
    split_annual_gains: bool,
) -> CollectedSummaryData {
    let mut all_summary_txs = Vec::<Tx>::new();
    // Warnings -> list of secs that encountered this warning.
    let mut all_warnings = HashMap::<Warning, Vec<Security>>::new();

    let mut sorted_secs: Vec<&String> = deltas_by_sec.keys().collect();
    sorted_secs.sort();

    for sec in &sorted_secs {
        let deltas = &deltas_by_sec[*sec];
        let (summary_txs, warnings) =
            make_summary_txs(latest_date, deltas, split_annual_gains);
        // Add warnings to all_warnings
        for warning in warnings {
            if !all_warnings.contains_key(&warning) {
                all_warnings.insert(warning.clone(), Vec::new());
            }
            all_warnings.get_mut(&warning).unwrap().push((**sec).clone());
        }

        all_summary_txs.extend(summary_txs);
    }

    CollectedSummaryData {
        txs: all_summary_txs,
        warnings: all_warnings,
    }
}

// MARK: Tests
#[cfg(test)]
mod tests {
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    use crate::testlib::assert_vecr_eq;
    use crate::util::date::pub_testlib::doy_date;
    use crate::{
        portfolio::{
            bookkeeping::txs_to_delta_list, testlib::default_sec, testlib::TTx,
            Affiliate, BalanceTxSpecifics, SFLInput, SummaryGainTxSpecifics, Tx,
            TxActionSpecifics, TxDelta,
        },
        tracing::setup_tracing,
        util::decimal::{GreaterEqualZeroDecimal, LessEqualZeroDecimal},
    };

    use crate::gezdec as gez;
    use crate::lezdec as lez;
    use crate::portfolio::TxAction as A;

    use super::make_summary_txs;

    // Shortening alias
    fn def<T: Default>() -> T {
        Default::default()
    }

    const MATCHING_MEMO_PREFIX: &str = "TEST_MEMO_MATCHES:";

    fn matchable_memo(pattern: &str) -> String {
        MATCHING_MEMO_PREFIX.to_string() + pattern
    }

    fn make_sfla_tx_yd(
        year: u32,
        day_of_year: i64,
        amount: GreaterEqualZeroDecimal,
    ) -> Tx {
        let dt = doy_date(year, day_of_year);
        TTx {
            s_date: dt,
            act: crate::portfolio::TxAction::Sfla,
            t_amt: amount,
            memo: matchable_memo("Automatic SfL ACB adjustment.*"),
            ..TTx::default()
        }
        .x()
    }

    struct TSimpleSumTx {
        pub year: u32,
        pub doy: i64,
        pub shares: GreaterEqualZeroDecimal,
        pub amount: GreaterEqualZeroDecimal,
        pub af_name: &'static str,
    }

    /// Makes a summary Balance Tx. `amount` is the ACB per share, for
    /// non-registered affiliates (it is ignored for registered ones).
    fn make_balance_tx(
        dt: time::Date,
        shares: GreaterEqualZeroDecimal,
        amount_per_share: GreaterEqualZeroDecimal,
        af_name: &str,
        memo: &str,
    ) -> Tx {
        let affiliate = Affiliate::from_strep(af_name);
        Tx {
            security: default_sec(),
            trade_date: dt,
            settlement_date: dt,
            action_specifics: TxActionSpecifics::Balance(BalanceTxSpecifics {
                shares,
                total_acb: if affiliate.registered() {
                    None
                } else {
                    Some(shares * amount_per_share)
                },
            }),
            memo: memo.to_string(),
            affiliate,
            read_index: 0,
        }
    }

    impl TSimpleSumTx {
        /// eXpand
        pub fn x(&self) -> Tx {
            let dt = doy_date(self.year, self.doy);
            make_balance_tx(
                dt,
                self.shares,
                self.amount,
                self.af_name,
                "Summary balance",
            )
        }
    }

    impl Default for TSimpleSumTx {
        fn default() -> Self {
            Self {
                year: 0,
                doy: 0,
                shares: gez!(0),
                amount: gez!(0),
                af_name: "",
            }
        }
    }

    /// A summary Balance, dated at the affiliate's latest summarized tx.
    /// `amount` is the ACB per share (ignored for registered affiliates).
    fn sum_balance(
        date: Date,
        shares: GreaterEqualZeroDecimal,
        amount: GreaterEqualZeroDecimal,
        af_name: &str,
    ) -> Tx {
        make_balance_tx(date, shares, amount, af_name, "Summary balance")
    }

    struct TSumGainsTx {
        pub year: i32,
        pub gain: Decimal,
        pub af_name: &'static str,
    }

    impl TSumGainsTx {
        pub fn x(&self) -> Tx {
            let dt = doy_date(self.year as u32, 0);
            Tx {
                security: default_sec(),
                trade_date: dt,
                settlement_date: dt,
                action_specifics: TxActionSpecifics::SummaryGain(
                    SummaryGainTxSpecifics { amount: self.gain },
                ),
                memo: format!("{} gain summary", self.year),
                affiliate: Affiliate::from_strep(self.af_name),
                read_index: 0,
            }
        }
    }

    impl Default for TSumGainsTx {
        fn default() -> Self {
            Self {
                year: 0,
                gain: Decimal::ZERO,
                af_name: "",
            }
        }
    }

    fn txs_to_ok_delta_list(txs: &Vec<Tx>) -> Vec<TxDelta> {
        txs_to_delta_list(txs).unwrap_full_deltas()
    }

    fn validate_txs(exp_txs: &Vec<Tx>, actual_txs: &Vec<Tx>) {
        let mut fixed_exp_txs = Vec::<Tx>::new();

        if exp_txs.len() == actual_txs.len() {
            for i in 0..exp_txs.len() {
                let exp_tx = &exp_txs[i];
                let actual_tx = &actual_txs[i];

                // If the expected tx is trying to do a regex
                // match on the actual Tx's memo, fix that up, so
                // our assertion below passes or fails (usefully).
                let mut fixed_up_tx = exp_tx.clone();
                if exp_tx.memo.starts_with(MATCHING_MEMO_PREFIX) {
                    let re = regex::Regex::new(
                        exp_tx.memo.split_at(MATCHING_MEMO_PREFIX.len()).1,
                    )
                    .unwrap();
                    fixed_up_tx.memo = match re.is_match(actual_tx.memo.as_str()) {
                        true => actual_tx.memo.clone(),
                        false => format!(
                            "TEST_MEMO_MATCH_FAIL: actual: '{}' did not match {:?}",
                            actual_tx.memo, re
                        ),
                    }
                }
                fixed_exp_txs.push(fixed_up_tx);
            }
        }

        assert_vecr_eq(&fixed_exp_txs, actual_txs);
    }

    fn cadsfl(
        superficial_loss: LessEqualZeroDecimal,
        force: bool,
    ) -> Option<SFLInput> {
        Some(crate::portfolio::SFLInput {
            superficial_loss: superficial_loss,
            force: force,
        })
    }

    #[test]
    #[rustfmt::skip]
    fn test_summary_basic() {
        setup_tracing();
        // Ensure we don't think we're too close to the summary date.
        crate::util::date::set_todays_date_for_test(doy_date(3000, 1));

        // TEST: simple one tx to one summary
        let txs = vec![
            TTx{s_yr: 2021, s_doy: 4, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2021, doy: 4, shares: gez!(10), amount: gez!(1.2),
                         ..def()}.x(), // commission is added to share ACB
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: nothing at all
        let txs = Vec::new();

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&Vec::new(), &summary_txs);

        // TEST: only after summary period
        let txs = vec![
            TTx{s_yr: 2022, s_doy: 4, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&txs, &summary_txs);

        // TEST: only after summary period, but there is a close superficial loss
        let txs = vec![
            TTx{s_yr: 2022, s_doy: 4, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: 41, act: A::Sell, shares: gez!(5),
                price: gez!(0.2),
                ..def()}.x(), // SFL
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&txs, &summary_txs);

        // TEST: only after summary period, but there is a further superficial loss
        let txs = vec![
            TTx{s_yr: 2022, s_doy: 40, act: A::Buy, shares: gez!(10),
                price: gez!(1), comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: 41, act: A::Sell, shares: gez!(5),
                price: gez!(0.2), ..def()}.x(), // SFL
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&txs, &summary_txs);

        // TEST: only before period, and there are terminating superficial losses
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -2, act: A::Buy, shares: gez!(10),
                price: gez!(1), comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2),
                price: gez!(0.2), ..def()}.x(), // SFL
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -1, shares: gez!(8), amount: gez!(1.45),
                         ..def()}.x(),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: present [ SELL ... 2 days || SFL, BUY ] past
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -2, act: A::Buy, shares: gez!(10),
                price: gez!(1), comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2),
                price: gez!(0.2), ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: 2, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(),    // Gain
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -1, shares: gez!(8), amount: gez!(1.45),
                         ..def()}.x(),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: present [ SFL ... 30 days || SELL(+), BUY ] past
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -2, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(), // Gain
            TTx{s_yr: 2022, s_doy: 30, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: 31, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -1, shares: gez!(8), amount: gez!(1.2),
                         ..def()}.x(),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) = make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: present [ SFL ... 29 days || SELL(+), 1 day...  BUY ] past
        // The post SFL will influence the summarizable TXs
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -2, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(), // Gain
            TTx{s_yr: 2022, s_doy: 29, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: 31, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -2, shares: gez!(10), amount: gez!(1.2),
                         ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(), // Gain
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: present [ SFL ... 29 days || SELL(+), 0 days...  BUY ] past
        // The post SFL will influence the summarizable TXs
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -1, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(),               // Gain
            TTx{s_yr: 2022, s_doy: 29, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),             // SFL
            TTx{s_yr: 2022, s_doy: 31, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TTx{s_yr: 2022, s_doy: -1, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(), // Gain
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: present [ SFL ... 29 days || SFL, 29 days... BUY, 1 day... BUY ] past
        // Unsummarizable SFL will push back the summarizing window.
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -32, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -31, act: A::Buy, shares: gez!(2), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: 29, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: 31, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -32, shares: gez!(8), amount: gez!(1.25),
                         ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -31, act: A::Buy, shares: gez!(2), price: gez!(1),
                comm: gez!(2), ..def()}.x(), // ACB of 14 total after here.
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                sfl: cadsfl(lez!(-2.4), false), ..def()}.x(), // SFL of $2.4
            make_sfla_tx_yd(2022, -1, gez!(2.4)),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: present [ SFL ... 29 days || <mix of SFLs, BUYs> ] past
        // Unsummarizable SFL will push back the summarizing window.
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -71, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -70, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            // unsummarizable below
            TTx{s_yr: 2022, s_doy: -45, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -31, act: A::Buy, shares: gez!(2), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -15, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),  // SFL
            // end of summary period
            TTx{s_yr: 2022, s_doy: 29, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),             // SFL
            TTx{s_yr: 2022, s_doy: 31, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -70, shares: gez!(8), amount: gez!(1.45),
                ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -45, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(), // post ACB = 21.6
            TTx{s_yr: 2022, s_doy: -31, act: A::Buy, shares: gez!(2), price: gez!(1),
                comm: gez!(2), ..def()}.x(), // post ACB = 25.6
            TTx{s_yr: 2022, s_doy: -15, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                sfl: cadsfl(lez!(-2.4444444444444444444444444444), false), ..def()
            }.x(), // ACB = 22.755555556
            make_sfla_tx_yd(2022, -15, gez!(2.4444444444444444444444444444)),                                                                              // ACB of 25.2
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                sfl: cadsfl(lez!(-2.75), false), ..def()}.x(), // ACB = 22.05
            make_sfla_tx_yd(2022, -1, gez!(2.75)),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: before and after: present [ SFL ... 25 days || ... 5 days, SFL, BUY ] past
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -6, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -5, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            // end of summary period
            TTx{s_yr: 2022, s_doy: 26, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: 31, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -5, shares: gez!(8), amount: gez!(1.45),
                         ..def()}.x(),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) = make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: before and after: present [ SFL ... 2 days || BUY, SFL ... 20 days, BUY ... 10 days, BUY ] past
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -34, act: A::Buy, shares: gez!(1), price: gez!(1),
                comm: gez!(1), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -33, act: A::Buy, shares: gez!(9), price: gez!(1),
                comm: gez!(1), ..def()}.x(),
            // unsummarizable below
            TTx{s_yr: 2022, s_doy: -20, act: A::Buy, shares: gez!(4), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -2, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: -1, act: A::Buy, shares: gez!(2), price: gez!(0.2),
                comm: gez!(2), ..def()}.x(),
            // end of summary period
            TTx{s_yr: 2022, s_doy: 2, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),             // SFL
            TTx{s_yr: 2022, s_doy: 3, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -33, shares: gez!(10), amount: gez!(1.2),
                ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -20, act: A::Buy, shares: gez!(4), price: gez!(1),
                comm: gez!(2), ..def()}.x(), // ACB = 18
            TTx{s_yr: 2022, s_doy: -2, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                sfl: cadsfl(lez!(-2.1714285714285714285714285714), false), ..def()
            }.x(), // ACB = 15.428571429
            make_sfla_tx_yd(2022, -2, gez!(2.1714285714285714285714285714)),
            TTx{s_yr: 2022, s_doy: -1, act: A::Buy, shares: gez!(2), price: gez!(0.2),
                comm: gez!(2), ..def()}.x(),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) = make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: before and after: present [ SFL ... 30 days || BUY, SFL ... 20 days, BUY ... 10 days, BUY ] past
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -33, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -20, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -2, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(), // SFL
            TTx{s_yr: 2022, s_doy: -1, act: A::Buy, shares: gez!(2), price: gez!(0.6),
                comm: gez!(2), ..def()}.x(),
            // end of summary period
            TTx{s_yr: 2022, s_doy: 30, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),             // SFL
            TTx{s_yr: 2022, s_doy: 31, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2022, doy: -1, shares: gez!(20), amount: gez!(1.34), ..def()}.x(),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: No shares left in summary.
        let txs = vec![
            TTx{s_yr: 2021, s_doy: 4, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2021, s_doy: 4, act: A::Sell, shares: gez!(10), price: gez!(1),
                ..def()}.x(),
        ];
        let exp_summary_txs = Vec::new();

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 1);
        validate_txs(&exp_summary_txs, &summary_txs);

        // TEST: No shares left in summarizable region
        let txs = vec![
            TTx{s_yr: 2022, s_doy: -33, act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: -33, act: A::Sell, shares: gez!(10), price: gez!(2),
                ..def()}.x(), // Gain
            // unsummarizable below
            TTx{s_yr: 2022, s_doy: -20, act: A::Buy, shares: gez!(4), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            // end of summary period
            TTx{s_yr: 2022, s_doy: 2, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),             // SFL
            TTx{s_yr: 2022, s_doy: 3, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let exp_summary_txs = vec![
            TTx{s_yr: 2022, s_doy: -20, act: A::Buy, shares: gez!(4), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, false);
        assert_eq!(warnings.len(), 2);
        validate_txs(&exp_summary_txs, &summary_txs);
    }

    #[test]
    #[rustfmt::skip]
    fn test_summary_year_splits() {
        // Ensure we don't think we're too close to the summary date.
        crate::util::date::set_todays_date_for_test(doy_date(3000, 1));

        // TEST: present [ SFL ... 29 days || SFL, 29 days... BUY, 1 day... BUY ... ] past
        // Unsummarizable SFL will push back the summarizing window.
        let txs = vec![
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 31, act: A::Sell, shares: gez!(1), price: gez!(2),
                ..def()}.x(),               // GAIN
            TTx{s_yr: 2020, s_doy: 100, act: A::Sell, shares: gez!(1), price: gez!(0.9),
                ..def()}.x(),            // LOSS
            TTx{s_yr: 2021, s_doy: 100, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),            // LOSS
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),             // SFL
            TTx{s_yr: 2022, s_doy: 29, act: A::Sell, shares: gez!(2), price: gez!(0.2),
                ..def()}.x(),             // SFL
            TTx{s_yr: 2022, s_doy: 31, act: A::Buy, shares: gez!(1), price: gez!(2),
                comm: gez!(2), ..def()}.x(), // Causes SFL
        ];
        let summary_acb = gez!(1.25);
        let exp_summary_txs = vec![
            TSumGainsTx{year: 2020, gain: dec!(0.4), ..def()}.x(),
            TSumGainsTx{year: 2021, gain: dec!(-2.1), ..def()}.x(),
            sum_balance(doy_date(2021, 100), gez!(12), summary_acb, ""),
            TTx{s_yr: 2022, s_doy: -1, act: A::Sell, shares: gez!(2),
                price: gez!(0.2), ..def()}.x(), // SFL
        ];

        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) = make_summary_txs(doy_date(2022, -1), &deltas, true);
        assert_eq!(warnings.len(), 1);
        validate_txs(&exp_summary_txs, &summary_txs);
    }

    #[test]
    #[rustfmt::skip]
    fn test_multi_affiliate_summary() {
        // Ensure we don't think we're too close to the summary date.
        crate::util::date::set_todays_date_for_test(doy_date(3000, 1));

        // Case: Test basic only buys for each affiliate.
        let txs = vec![
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2018, s_doy: 31, act: A::Buy, shares: gez!(4), price: gez!(1),
                comm: gez!(2), af_name: "B", ..def()}.x(),
            TTx{s_yr: 2019, s_doy: 31, act: A::Buy, shares: gez!(3), price: gez!(1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 29, act: A::Buy, shares: gez!(5), price: gez!(1),
                comm: gez!(2), af_name: "B", ..def()}.x(),
        ];

        let gez_10_o_8 = gez!(1.25); // 10.0 / 8.0
        let gez_9_7_o_7 = gez!(1.3857142857142857142857142857); // 9.7 / 7.0

        // Each balance is dated at the affiliate's latest tx.
        let exp_summary_txs = vec![
            sum_balance(doy_date(2018, 30), gez!(8), gez_10_o_8, ""),
            // Registered accounts have no ACB
            sum_balance(doy_date(2019, 31), gez!(3), gez!(0), "(R)"),
            sum_balance(doy_date(2020, 29), gez!(9),
                        gez!(1.4444444444444444444444444444)/*13.0 / 9.0*/, "B"),
        ];

        let deltas = txs_to_ok_delta_list(&txs);

        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2022, -1), &deltas, true);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // Case: Test capital gains in multiple years, different between affiliates.
        let txs = vec![
            // Buys
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2018, s_doy: 31, act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "B", ..def()}.x(),
            TTx{s_yr: 2019, s_doy: 31, act: A::Buy, shares: gez!(6), price: gez!(1.2),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            // Sells
            TTx{s_yr: 2019, s_doy: 5, act: A::Sell, shares: gez!(1), price: gez!(2),
                ..def()}.x(),
            TTx{s_yr: 2019, s_doy: 6, act: A::Sell, shares: gez!(1), price: gez!(2.1),
                af_name: "B", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 7, act: A::Sell, shares: gez!(1), price: gez!(2.2),
                af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2021, s_doy: 7, act: A::Sell, shares: gez!(1), price: gez!(2.3),
                ..def()}.x(),
            TTx{s_yr: 2022, s_doy: 7, act: A::Sell, shares: gez!(1), price: gez!(2.4),
                af_name: "B", ..def()}.x(),
            TTx{s_yr: 2022, s_doy: 8, act: A::Sell, shares: gez!(1), price: gez!(2.5),
                af_name: "(R)", ..def()}.x(),
        ];

        let def_share_acb = gez_10_o_8;
        let b_share_acb = gez_9_7_o_7;
        // Sorted by date. Affiliates are tiebroken alphabetically.
        let exp_summary_txs = vec![
            TSumGainsTx{year: 2019, gain: dec!(2.1) - *b_share_acb, af_name: "B"}.x(),
            TSumGainsTx{year: 2019, gain: dec!(2.0) - *def_share_acb, ..def()}.x(),
            TSumGainsTx{year: 2021, gain: dec!(2.3) - *def_share_acb, ..def()}.x(),
            sum_balance(doy_date(2021, 7), gez!(6), def_share_acb, ""),
            TSumGainsTx{year: 2022, gain: dec!(2.4) - *b_share_acb, af_name: "B"}.x(),
            sum_balance(doy_date(2022, 7), gez!(5), b_share_acb, "B"),
            // No gains on (R), so only the balance
            sum_balance(doy_date(2022, 8), gez!(4), gez!(0), "(R)"),
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) = make_summary_txs(doy_date(2024, -1), &deltas, true);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // Case: only some affiliates have gains (registered & non-registered)
        let txs = vec![
            // Buys
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2018, s_doy: 31, act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "B", ..def()}.x(),
            TTx{s_yr: 2019, s_doy: 31, act: A::Buy, shares: gez!(6), price: gez!(1.2),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            // Sells
            TTx{s_yr: 2019, s_doy: 5, act: A::Sell, shares: gez!(1), price: gez!(2),
                ..def()}.x(),
        ];

        let def_share_acb = gez_10_o_8;
        let b_share_acb = gez_9_7_o_7;
        let exp_summary_txs = vec![
            sum_balance(doy_date(2018, 31), gez!(7), b_share_acb, "B"),
            TSumGainsTx{year: 2019, gain: dec!(2.0) - *def_share_acb, ..def()}.x(),
            sum_balance(doy_date(2019, 5), gez!(7), def_share_acb, ""),
            // No gains on (R), so only the balance
            sum_balance(doy_date(2019, 31), gez!(6), gez!(0), "(R)"),
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2024, -1), &deltas, true);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // Case: Simple summary, where some affiliates have sells
        let txs = vec![
            // Buys
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2018, s_doy: 31, act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "B", ..def()}.x(),
            TTx{s_yr: 2019, s_doy: 31, act: A::Buy, shares: gez!(6), price: gez!(1.2),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2019, s_doy: 40, act: A::Buy, shares: gez!(5), price: gez!(1.3),
                comm: gez!(2), af_name: "B (R)", ..def()}.x(),
            // Sells
            TTx{s_yr: 2020, s_doy: 5, act: A::Sell, shares: gez!(2), price: gez!(2),
                af_name: "B", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 6, act: A::Sell, shares: gez!(3), price: gez!(2),
                af_name: "B (R)", ..def()}.x(),
        ];

        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2018, doy: 30, shares: gez!(8), amount: gez_10_o_8,
                         ..def()}.x(),
            TSimpleSumTx{year: 2019, doy: 31, shares: gez!(6), amount: gez!(0),
                         af_name: "(R)", ..def()}.x(),
            TSimpleSumTx{year: 2020, doy: 5, shares: gez!(5), amount: gez_9_7_o_7,
                         af_name: "B", ..def()}.x(),
            TSimpleSumTx{year: 2020, doy: 6, shares: gez!(2), amount: gez!(0),
                         af_name: "B (R)", ..def()}.x(),
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2024, -1), &deltas, false /* year gains */);
        assert_vecr_eq(&warnings, &Vec::new());
        validate_txs(&exp_summary_txs, &summary_txs);

        // Case: Some affiliates net zero shares at the end
        let txs = vec![
            // Buys
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2018, s_doy: 31, act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "B", ..def()}.x(),
            TTx{s_yr: 2019, s_doy: 31, act: A::Buy, shares: gez!(6), price: gez!(1.2),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            // Sells
            TTx{s_yr: 2019, s_doy: 5, act: A::Sell, shares: gez!(7), price: gez!(2),
                af_name: "B", ..def()}.x(),
            TTx{s_yr: 2019, s_doy: 5, act: A::Sell, shares: gez!(6), price: gez!(2),
                af_name: "(R)", ..def()}.x(),
        ];

        let b_share_acb = gez_9_7_o_7; // 9.7 / 7.0
        // B sold everything, so it gets no balance, only its gain.
        // (R) sold everything and has no gains, so gets nothing at all.
        let exp_summary_txs = vec![
            sum_balance(doy_date(2018, 30), gez!(8), gez!(1.25) /* 10.0 / 8 */, ""),
            TSumGainsTx{year: 2019,
                        gain: crate::util::math::maybe_round_to_effective_cent(
                            (dec!(2.0) - *b_share_acb) * dec!(7.0)),
                        af_name: "B"}.x(),
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) = make_summary_txs(doy_date(2024, -1), &deltas, true);
        assert_eq!(warnings.len(), 1); // zero warning (for (R))
        validate_txs(&exp_summary_txs, &summary_txs);

        // Case: Superficial losses in one affiliate, and another affiliate with zero Txs
        //            before the summarizable range.
        let txs = vec![
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2018, s_doy: 31, act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "B", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 5, act: A::Sell, shares: gez!(2), price: gez!(2),
                af_name: "B", ..def()}.x(),
            // ^^ Summarizable period ^^
            TTx{s_yr: 2020, s_doy: 101, act: A::Buy, shares: gez!(2), price: gez!(1),
                af_name: "B", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 103, act: A::Buy, shares: gez!(3), price: gez!(1),
                af_name: "C", ..def()}.x(),
            // ^^ Requested summary period ^^
            TTx{s_yr: 2020, s_doy: 105, act: A::Sell, shares: gez!(2), price: gez!(0.9),
                sfl: cadsfl(lez!(-0.751020), false), af_name: "B", ..def()}.x(),
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2018, doy: 30, shares: gez!(8), amount: gez_10_o_8, ..def()}.x(),
            TSimpleSumTx{year: 2020, doy: 5, shares: gez!(5), amount: gez_9_7_o_7,
                         af_name: "B", ..def()}.x(),
            // ^^ Summarizable period ^^
            TTx{s_yr: 2020, s_doy: 101, act: A::Buy, shares: gez!(2), price: gez!(1),
                af_name: "B", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 103, act: A::Buy, shares: gez!(3), price: gez!(1),
                af_name: "C", ..def()}.x(),
            // ^^ Requested summary period ^^
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2020, 104), &deltas, false /* year gains*/);
        assert_eq!(warnings.len(), 1); // zero warning
        validate_txs(&exp_summary_txs, &summary_txs);

        // Case: Superficial loss after summary period, and presence of registered
        //       affiliate (where all of their Deltas have a SuperficialLoss of NaN)
        let txs = vec![
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2018, s_doy: 31, act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 59, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 60, act: A::Sell, shares: gez!(2), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            // ^^ Summarizable period ^^
            TTx{s_yr: 2020, s_doy: 102, act: A::Sell, shares: gez!(3), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 103, act: A::Buy, shares: gez!(3), price: gez!(2),
                ..def()}.x(),
            // ^^ Requested summary period ^^
            TTx{s_yr: 2020, s_doy: 105, act: A::Sell, shares: gez!(2), price: gez!(0.9),
                sfl: cadsfl(lez!(-1.2), false), ..def()}.x(),
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2020, doy: 59, shares: gez!(6), amount: gez_10_o_8, ..def()}.x(),
            TSimpleSumTx{year: 2020, doy: 60, shares: gez!(5), amount: gez!(0),
                         af_name: "(R)", ..def()}.x(),
            // ^^ Summarizable period ^^
            TTx{s_yr: 2020, s_doy: 102, act: A::Sell, shares: gez!(3), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 103, act: A::Buy, shares: gez!(3), price: gez!(2),
                ..def()}.x(),
            // ^^ Requested summary period ^^
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2020, 104), &deltas, false /* year gains*/);
        assert_eq!(warnings.len(), 1); // zero warning
        validate_txs(&exp_summary_txs, &summary_txs);

        // Case: Superficial loss after summary period, and presence of registered
        //       affiliate (where all of their Deltas have a SuperficialLoss of NaN) sales
        //            at least every 30 days until beginning of time. (verifies that the
        //            summarizable period doesn't keep getting pushed backwards).
        let txs = vec![
            TTx{s_yr: 2020, s_doy: 50, act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 51, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 59, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 60, act: A::Sell, shares: gez!(1), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 70, act: A::Sell, shares: gez!(1), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            // ^^ Summarizable period ^^
            TTx{s_yr: 2020, s_doy: 85, act: A::Sell, shares: gez!(3), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 103, act: A::Buy, shares: gez!(3), price: gez!(2),
                ..def()}.x(),
            // ^^ Requested summary period ^^
            TTx{s_yr: 2020, s_doy: 105, act: A::Sell, shares: gez!(2), price: gez!(0.9),
                sfl: cadsfl(lez!(-1.2), false), ..def()}.x(),
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2020, doy: 59, shares: gez!(6), amount: gez_10_o_8,
                         ..def()}.x(),
            TSimpleSumTx{year: 2020, doy: 70, shares: gez!(5), amount: gez!(0),
                         af_name: "(R)", ..def()}.x(),
            // ^^ Summarizable period ^^
            TTx{s_yr: 2020, s_doy: 85, act: A::Sell, shares: gez!(3), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 103, act: A::Buy, shares: gez!(3), price: gez!(2),
                ..def()}.x(),
            // ^^ Requested summary period ^^
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2020, 104), &deltas, false /* year gains*/);
        assert_eq!(warnings.len(), 1); // zero warning
        validate_txs(&exp_summary_txs, &summary_txs);

        // Case: Only registered sales after summary period. Verify not treated as
        //            superficial losses (because their SuperficialLoss is NaN).
        let txs = vec![
            TTx{s_yr: 2018, s_doy: 30, act: A::Buy, shares: gez!(8), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_yr: 2018, s_doy: 31, act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 59, act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 60, act: A::Sell, shares: gez!(2), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 102, act: A::Sell, shares: gez!(3), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 103, act: A::Buy, shares: gez!(3), price: gez!(2),
                ..def()}.x(),
            // ^^ Requested summary period ^^
            TTx{s_yr: 2020, s_doy: 105, act: A::Sell, shares: gez!(2), price: gez!(1.1),
                comm: gez!(2), af_name: "(R)", ..def()}.x(),
        ];
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2020, doy: 102, shares: gez!(2), amount: gez!(0),
                         af_name: "(R)", ..def()}.x(),
            TSimpleSumTx{year: 2020, doy: 103, shares: gez!(9), amount: gez!(1.5),
                         ..def()}.x(),
            // ^^ Summarizable period ^^
            // ^^ Requested summary period ^^
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        let (summary_txs, warnings) =
            make_summary_txs(doy_date(2020, 104), &deltas, false /* year gains */);
        assert_vecr_eq(&warnings, &Vec::new()); // zero warning
        validate_txs(&exp_summary_txs, &summary_txs);
    }

    // MARK: SummaryGain / annual gains equivalence tests

    use std::collections::BTreeMap;
    use time::macros::date;
    use time::Date;

    use super::{affiliate_positions, affiliate_positions_as_of};
    use crate::portfolio::calc_security_cumulative_capital_gains;

    /// Non-zero annual capital gain totals, rounded to avoid noise from
    /// per-share ACB division.
    fn year_totals(deltas: &Vec<TxDelta>) -> BTreeMap<i32, Decimal> {
        calc_security_cumulative_capital_gains(deltas)
            .capital_gains_years_totals
            .into_iter()
            .map(|(y, g)| (y, g.round_dp(10)))
            .filter(|(_, g)| !g.is_zero())
            .collect()
    }

    /// (affiliate id, shares, total ACB) of each affiliate with a non-zero balance
    /// after the last of `deltas`.
    fn held_positions(
        deltas: &[TxDelta],
    ) -> Vec<(String, Decimal, Option<Decimal>)> {
        affiliate_positions(deltas)
            .into_iter()
            .filter(|p| !p.status.share_balance.is_zero())
            .map(|p| {
                (
                    p.affiliate.id().to_string(),
                    *p.status.share_balance,
                    p.status.total_acb.map(|a| a.round_dp(10)),
                )
            })
            .collect()
    }

    /// Combine summary txs with the txs which come after them.
    fn with_later_txs(summary_txs: &Vec<Tx>, later_txs: &[Tx]) -> Vec<Tx> {
        let mut txs: Vec<Tx> =
            summary_txs.iter().chain(later_txs).cloned().collect();
        // Stable, so summary txs stay first on the same day.
        txs.sort_by_key(|t| t.settlement_date);
        txs
    }

    fn txs_after(txs: &Vec<Tx>, d: Date) -> Vec<Tx> {
        txs.iter().filter(|t| t.settlement_date > d).cloned().collect()
    }

    #[rustfmt::skip]
    fn gains_and_losses_history() -> Vec<Tx> {
        vec![
            TTx{s_date: date!(2018-01-30), act: A::Buy, shares: gez!(10), price: gez!(1),
                comm: gez!(2), ..def()}.x(),
            TTx{s_date: date!(2018-01-31), act: A::Buy, shares: gez!(7), price: gez!(1.1),
                comm: gez!(2), af_name: "B", ..def()}.x(),
            TTx{s_date: date!(2018-02-01), act: A::Buy, shares: gez!(6), price: gez!(1.2),
                af_name: "(R)", ..def()}.x(),
            TTx{s_date: date!(2018-06-01), act: A::Sell, shares: gez!(2), price: gez!(2),
                ..def()}.x(), // gain 1.6
            TTx{s_date: date!(2019-03-01), act: A::Sell, shares: gez!(3), price: gez!(0.5),
                ..def()}.x(), // loss -2.1
            TTx{s_date: date!(2019-04-01), act: A::Sell, shares: gez!(7), price: gez!(1),
                af_name: "B", ..def()}.x(), // loss -2.7. B fully sold.
            TTx{s_date: date!(2020-05-01), act: A::Sell, shares: gez!(6), price: gez!(2),
                af_name: "(R)", ..def()}.x(), // (R) fully sold
            TTx{s_date: date!(2020-07-01), act: A::Sell, shares: gez!(1), price: gez!(3),
                ..def()}.x(), // gain 1.8
            // ^^ Summary period ^^
            TTx{s_date: date!(2022-03-01), act: A::Buy, shares: gez!(5), price: gez!(2),
                ..def()}.x(),
            TTx{s_date: date!(2022-09-01), act: A::Sell, shares: gez!(6), price: gez!(1.5),
                ..def()}.x(),
            TTx{s_date: date!(2023-02-01), act: A::Buy, shares: gez!(3), price: gez!(1),
                af_name: "B", ..def()}.x(),
            TTx{s_date: date!(2023-08-01), act: A::Sell, shares: gez!(1), price: gez!(4),
                af_name: "B", ..def()}.x(),
        ]
    }

    #[test]
    #[rustfmt::skip]
    fn test_annual_summary_preserves_gains_and_positions() {
        crate::util::date::set_todays_date_for_test(doy_date(3000, 1));
        let sum_date = date!(2021-12-31);

        let txs = gains_and_losses_history();
        let deltas = txs_to_ok_delta_list(&txs);

        let (summary_txs, warnings) = make_summary_txs(sum_date, &deltas, true);
        // (R) has no shares and no gains, so is omitted entirely.
        assert_eq!(warnings, vec![super::SHARE_BALANCE_ZERO_WARNING.to_string()]);

        let exp_summary_txs = vec![
            TSumGainsTx{year: 2018, gain: dec!(1.6), ..def()}.x(),
            TSumGainsTx{year: 2019, gain: dec!(-2.7), af_name: "B"}.x(),
            TSumGainsTx{year: 2019, gain: dec!(-2.1), ..def()}.x(),
            TSumGainsTx{year: 2020, gain: dec!(1.8), ..def()}.x(),
            // Only Default still holds shares. B was fully sold, so gets no
            // balance.
            sum_balance(date!(2020-07-01), gez!(4), gez!(1.2), ""),
        ];
        validate_txs(&exp_summary_txs, &summary_txs);

        // Share counts and ACB of the summary match the real holdings.
        let summary_deltas = txs_to_ok_delta_list(&summary_txs);
        assert_eq!(
            held_positions(&summary_deltas),
            held_positions(&deltas[..deltas.partition_point(
                |d| d.tx.settlement_date <= sum_date)]),
        );

        // Annual totals from the summary + later txs match the full history,
        // including loss years.
        let full_totals = year_totals(&deltas);
        assert_eq!(full_totals.get(&2019), Some(&dec!(-4.8)));
        let combined_deltas = txs_to_ok_delta_list(
            &with_later_txs(&summary_txs, &txs_after(&txs, sum_date)));
        assert_eq!(year_totals(&combined_deltas), full_totals);
        assert_eq!(held_positions(&combined_deltas), held_positions(&deltas));
    }

    #[test]
    #[rustfmt::skip]
    fn test_legacy_buy_sell_pair_summary_gains() {
        crate::util::date::set_todays_date_for_test(doy_date(3000, 1));
        let sum_date = date!(2021-12-31);

        let txs = gains_and_losses_history();
        let full_totals = year_totals(&txs_to_ok_delta_list(&txs));

        // What older versions emitted: the base Buy has an extra share per year
        // with gains, and each year's gain is realized by selling one.
        let sell = |year: u32, aps: GreaterEqualZeroDecimal, comm: GreaterEqualZeroDecimal,
                    af_name: &'static str| {
            TTx{s_date: doy_date(year, 0), t_date: doy_date(year, 0), act: A::Sell,
                shares: gez!(1), price: aps, comm, af_name,
                memo: format!("{year} gain summary (sell)"), ..def()}.x()
        };
        let base_buy = |shares, price, af_name| {
            TTx{s_date: date!(2017-01-01), t_date: date!(2017-01-01), act: A::Buy,
                shares, price, af_name, memo: "Summary base (buy)".to_string(),
                ..def()}.x()
        };
        let legacy_summary_txs = vec![
            base_buy(gez!(1), gez!(0), "B"),
            base_buy(gez!(7), gez!(1.2), ""),
            sell(2018, gez!(2.8), gez!(0), ""),
            sell(2019, gez!(0), gez!(2.7), "B"),
            sell(2019, gez!(1.2), gez!(2.1), ""),
            sell(2020, gez!(3.0), gez!(0), ""),
        ];
        let legacy_deltas = txs_to_ok_delta_list(
            &with_later_txs(&legacy_summary_txs, &txs_after(&txs, sum_date)));
        assert_eq!(year_totals(&legacy_deltas), full_totals);

        // And the new format gives the same gains.
        let (summary_txs, _) =
            make_summary_txs(sum_date, &txs_to_ok_delta_list(&txs), true);
        let new_deltas = txs_to_ok_delta_list(
            &with_later_txs(&summary_txs, &txs_after(&txs, sum_date)));
        assert_eq!(year_totals(&new_deltas), year_totals(&legacy_deltas));
    }

    #[test]
    #[rustfmt::skip]
    fn test_resummarize_with_summary_gains() {
        crate::util::date::set_todays_date_for_test(doy_date(3000, 1));
        let sum_date = date!(2021-12-31);

        let txs = gains_and_losses_history();
        let full_totals = year_totals(&txs_to_ok_delta_list(&txs));
        let (summary_txs, _) =
            make_summary_txs(sum_date, &txs_to_ok_delta_list(&txs), true);
        let summarized_txs = with_later_txs(&summary_txs, &txs_after(&txs, sum_date));

        // Summarizing again at the same date gives the same summary.
        let (resummary_txs, _) =
            make_summary_txs(sum_date, &txs_to_ok_delta_list(&summarized_txs), true);
        validate_txs(&summary_txs, &resummary_txs);

        // Summarizing later, past more gains, still preserves all annual totals.
        let later_sum_date = date!(2022-12-31);
        let (resummary_txs, _) = make_summary_txs(
            later_sum_date, &txs_to_ok_delta_list(&summarized_txs), true);
        assert!(resummary_txs.iter().all(|t| t.action() != A::Sell));
        let resummarized_deltas = txs_to_ok_delta_list(
            &with_later_txs(&resummary_txs, &txs_after(&txs, later_sum_date)));
        assert_eq!(year_totals(&resummarized_deltas), full_totals);
        assert_eq!(
            held_positions(&resummarized_deltas),
            held_positions(&txs_to_ok_delta_list(&txs)),
        );
    }

    /// Regression test: a summarized loss year used to be represented as a
    /// 1-share Sell at a loss on Jan 1, which could be flagged as a superficial
    /// loss when real buys came shortly after it.
    #[test]
    #[rustfmt::skip]
    fn test_simple_summary_does_not_add_superficial_loss() {
        crate::util::date::set_todays_date_for_test(doy_date(3000, 1));
        let sum_date = date!(2021-06-05);

        let txs = vec![
            TTx{s_date: date!(2021-01-01), act: A::Buy, shares: gez!(100), price: gez!(10),
                ..def()}.x(),
            TTx{s_date: date!(2021-06-01), act: A::Sell, shares: gez!(10), price: gez!(12),
                ..def()}.x(), // gain +20
            // ^^ Summary period ^^
            TTx{s_date: date!(2021-06-10), act: A::Sell, shares: gez!(10), price: gez!(5),
                ..def()}.x(), // loss -50
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        assert!(deltas.iter().all(|d| !d.is_superficial_loss()));
        assert_eq!(deltas[2].capital_gain, Some(dec!(-50)));

        let (summary_txs, warnings) = make_summary_txs(sum_date, &deltas, false);
        assert_vecr_eq(&warnings, &Vec::new());
        let exp_summary_txs = vec![
            TSimpleSumTx{year: 2021, doy: 151, shares: gez!(90), amount: gez!(10),
                         ..def()}.x(),
        ];
        validate_txs(&exp_summary_txs, &summary_txs);

        // The summary is not an acquisition, so the later loss is still not
        // superficial.
        let combined_deltas = txs_to_ok_delta_list(
            &with_later_txs(&summary_txs, &txs_after(&txs, sum_date)));
        assert!(combined_deltas.iter().all(|d| !d.is_superficial_loss()));
        assert_eq!(combined_deltas[1].capital_gain, Some(dec!(-50)));

        // The legacy (Buy) representation of the summary made it superficial.
        let legacy_summary_txs = vec![
            TTx{s_date: date!(2021-06-01), t_date: date!(2021-06-01), act: A::Buy,
                shares: gez!(90), price: gez!(10), memo: "Summary".to_string(),
                ..def()}.x(),
        ];
        let legacy_deltas = txs_to_ok_delta_list(
            &with_later_txs(&legacy_summary_txs, &txs_after(&txs, sum_date)));
        assert!(legacy_deltas[1].is_superficial_loss());
    }

    #[test]
    #[rustfmt::skip]
    fn test_summary_loss_not_superficial() {
        crate::util::date::set_todays_date_for_test(doy_date(3000, 1));
        let sum_date = date!(2023-01-10);

        let txs = vec![
            TTx{s_date: date!(2022-06-01), act: A::Buy, shares: gez!(10), price: gez!(10),
                ..def()}.x(),
            // Not superficial, since all shares are sold by the end of its period.
            TTx{s_date: date!(2023-01-09), act: A::Sell, shares: gez!(5), price: gez!(8),
                ..def()}.x(), // loss -10
            // ^^ Summary period ^^
            // Within 30 days of the summary's Jan 1 date.
            TTx{s_date: date!(2023-01-15), act: A::Buy, shares: gez!(5), price: gez!(8),
                ..def()}.x(),
            TTx{s_date: date!(2023-02-05), act: A::Sell, shares: gez!(10), price: gez!(8),
                ..def()}.x(), // loss -10
        ];
        let deltas = txs_to_ok_delta_list(&txs);
        assert!(deltas.iter().all(|d| !d.is_superficial_loss()));
        let full_totals = year_totals(&deltas);
        assert_eq!(full_totals.get(&2023), Some(&dec!(-20)));

        let (summary_txs, warnings) = make_summary_txs(sum_date, &deltas, true);
        assert_vecr_eq(&warnings, &Vec::new());
        let exp_summary_txs = vec![
            TSumGainsTx{year: 2023, gain: dec!(-10), ..def()}.x(),
            sum_balance(date!(2023-01-09), gez!(5), gez!(10), ""),
        ];
        validate_txs(&exp_summary_txs, &summary_txs);

        let combined_deltas = txs_to_ok_delta_list(
            &with_later_txs(&summary_txs, &txs_after(&txs, sum_date)));
        assert!(combined_deltas.iter().all(|d| !d.is_superficial_loss()));
        assert_eq!(year_totals(&combined_deltas), full_totals);

        // The legacy representation of the same summary gets its loss
        // (incorrectly) marked as superficial, which defers it into the ACB.
        let legacy_summary_txs = vec![
            TTx{s_date: date!(2021-01-01), t_date: date!(2021-01-01), act: A::Buy,
                shares: gez!(6), price: gez!(10),
                memo: "Summary base (buy)".to_string(), ..def()}.x(),
            TTx{s_date: date!(2023-01-01), t_date: date!(2023-01-01), act: A::Sell,
                shares: gez!(1), price: gez!(10), comm: gez!(10),
                memo: "2023 gain summary (sell)".to_string(), ..def()}.x(),
        ];
        let legacy_deltas = txs_to_ok_delta_list(
            &with_later_txs(&legacy_summary_txs, &txs_after(&txs, sum_date)));
        assert_eq!(legacy_deltas[1].tx.memo, "2023 gain summary (sell)");
        assert!(legacy_deltas[1].is_superficial_loss());
    }

    #[test]
    #[rustfmt::skip]
    fn test_affiliate_positions_as_of() {
        let txs = vec![
            TTx{s_date: date!(2020-01-10), act: A::Buy, shares: gez!(10), price: gez!(1),
                ..def()}.x(),
            TTx{s_date: date!(2020-01-11), act: A::Buy, shares: gez!(4), price: gez!(2),
                af_name: "B", ..def()}.x(),
            TTx{s_date: date!(2020-01-12), act: A::Sell, shares: gez!(3), price: gez!(2),
                ..def()}.x(),
            TTx{s_date: date!(2020-01-20), act: A::Buy, shares: gez!(1), price: gez!(1),
                af_name: "(R)", ..def()}.x(),
        ];
        let deltas = txs_to_ok_delta_list(&txs);

        let summarize = |d: Date| -> Vec<(String, Date, Decimal)> {
            affiliate_positions_as_of(&deltas, d)
                .into_iter()
                .map(|p| (p.affiliate.id().to_string(), p.as_of, *p.status.share_balance))
                .collect()
        };
        assert_eq!(summarize(date!(2020-01-09)), vec![]);
        assert_eq!(summarize(date!(2020-01-11)), vec![
            ("b".to_string(), date!(2020-01-11), dec!(4)),
            ("default".to_string(), date!(2020-01-10), dec!(10)),
        ]);
        assert_eq!(summarize(date!(2020-01-15)), vec![
            ("b".to_string(), date!(2020-01-11), dec!(4)),
            ("default".to_string(), date!(2020-01-12), dec!(7)),
        ]);
        assert_eq!(summarize(date!(2020-01-20)).len(), 3);
    }
}
