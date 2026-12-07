//! The JSON output model (--format json).
//!
//! docs/json-output.md is the contract for this format. Keep it in sync with
//! any change here (in the same commit), and bump SCHEMA_VERSION on breaking
//! changes (removing or renaming a field, or changing its type or meaning).
//!
//! Unlike the other output formats, this is not built from RenderTables
//! (which are already formatted strings), but from the (filtered) deltas,
//! gains, costs and holdings, so values are always at full precision.

use std::collections::{BTreeMap, HashMap};

use rust_decimal::Decimal;
use serde::{Serialize, Serializer};
use time::Date;

use crate::{
    app::approot::{
        approot_common::Options,
        calc_approot::{gains_total_label, get_cumulative_capital_gains},
    },
    portfolio::{
        bookkeeping::{calc_total_costs, Costs, DeltaListResult},
        calc_security_cumulative_capital_gains,
        duplicate_txs::{duplicate_tx_group_message, DuplicateTxGroup},
        holdings::Holdings,
        render::{
            delta_share_balance_change, displayed_acb_delta, dist_amounts,
            post_acb_per_share, sell_acb_of_sale,
        },
        Affiliate, CumulativeCapitalGains, Currency, CurrencyAndExchangeRate,
        Security, TxAction, TxActionSpecifics, TxDelta,
    },
    util::date::DateRange,
};

pub const SCHEMA_VERSION: u32 = 1;

// MARK: Value types

/// A decimal, serialized as a normalized string at full precision
/// (e.g. "100", not "100.000000").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JsonDecimal(pub Decimal);

impl Serialize for JsonDecimal {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0.normalize().to_string())
    }
}

fn dec(v: Decimal) -> JsonDecimal {
    JsonDecimal(v)
}

fn opt_dec(v: Option<Decimal>) -> Option<JsonDecimal> {
    v.map(JsonDecimal)
}

/// A date, serialized as "YYYY-MM-DD".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JsonDate(pub Date);

impl Serialize for JsonDate {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&self.0)
    }
}

// MARK: Document model

#[derive(Serialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ReportKind {
    Transactions,
    Holdings,
}

/// An echo of the render filters. Each is null when not set.
#[derive(Serialize, Debug, Default)]
pub struct Filters {
    pub affiliate: Option<String>,
    pub security: Option<String>,
    pub from_date: Option<JsonDate>,
    pub to_date: Option<JsonDate>,
}

#[derive(Serialize, Debug)]
pub struct Report {
    pub schema_version: u32,
    pub acb_version: &'static str,
    pub report: ReportKind,
    pub local_currency: String,
    pub filters: Filters,
    /// The keys of the body depend on `report`.
    #[serde(flatten)]
    pub body: ReportBody,
    pub errors: Vec<Issue>,
    /// Duplicate tx warnings (see duplicate_tx_warnings).
    pub warnings: Vec<Issue>,
}

#[derive(Serialize, Debug)]
#[serde(untagged)]
pub enum ReportBody {
    Transactions(TransactionsBody),
    Holdings(HoldingsBody),
}

#[derive(Serialize, Debug)]
pub struct TransactionsBody {
    pub securities: Vec<SecurityReport>,
    pub aggregate_gains: Gains,
    /// Only set with --total-costs
    pub total_costs: Option<TotalCosts>,
}

#[derive(Serialize, Debug)]
pub struct HoldingsBody {
    pub as_of: JsonDate,
    pub holdings: Vec<Holding>,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum IssueScope {
    Global,
    Security,
}

/// The source file and line of the tx an issue is about.
#[derive(Serialize, Debug, Clone)]
pub struct IssueSource {
    pub file: String,
    pub line: u64,
}

#[derive(Serialize, Debug, Clone)]
pub struct Issue {
    pub scope: IssueScope,
    pub security: Option<Security>,
    /// The affiliate of the tx a warning is about. Not known for errors.
    pub affiliate: Option<String>,
    /// The settlement date of the failing tx, if known.
    pub date: Option<JsonDate>,
    pub source: Option<IssueSource>,
    pub message: String,
}

#[derive(Serialize, Debug)]
pub struct SecurityReport {
    pub security: Security,
    /// Partial (up to the error) if errors is non-empty.
    pub rows: Vec<Row>,
    pub capital_gains: Gains,
    pub errors: Vec<Issue>,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CapitalGainSource {
    /// From selling shares
    Disposition,
    /// From a distribution (should appear on a T-slip). "(T)" in text.
    Distribution,
    /// Carried forward from a summarized period. "(S)" in text.
    Summary,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Fx {
    pub currency: String,
    pub rate: JsonDecimal,
    pub amount: JsonDecimal,
    pub amount_per_share: Option<JsonDecimal>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct CommissionFx {
    pub currency: String,
    pub rate: JsonDecimal,
    pub amount: JsonDecimal,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct SuperficialLoss {
    /// The superficial (denied) part of the loss. Negative.
    pub amount: JsonDecimal,
    pub ratio: JsonDecimal,
    pub ratio_numerator: JsonDecimal,
    pub ratio_denominator: JsonDecimal,
    /// ratio < 1
    pub partial: bool,
    /// Specified with force ("!" in text)
    pub forced: bool,
    /// "[1]" in text
    pub potentially_over_applied: bool,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Split {
    pub ratio: String,
    pub factor: JsonDecimal,
}

#[derive(Serialize, Debug)]
pub struct Row {
    pub security: Security,
    pub trade_date: JsonDate,
    pub settlement_date: JsonDate,
    /// The CSV input token of the action (e.g. "Buy", "RoC", "SfLA")
    pub action: String,
    pub affiliate: String,
    pub registered: bool,
    /// True for rows which are not real transactions, like --from-date opening
    /// balances. These should not be summed.
    pub display_only: bool,
    pub shares: Option<JsonDecimal>,
    pub amount: Option<JsonDecimal>,
    pub amount_per_share: Option<JsonDecimal>,
    pub fx: Option<Fx>,
    pub commission: Option<JsonDecimal>,
    pub commission_fx: Option<CommissionFx>,
    pub acb_of_sale: Option<JsonDecimal>,
    pub capital_gain: Option<JsonDecimal>,
    pub capital_gain_source: Option<CapitalGainSource>,
    pub superficial_loss: Option<SuperficialLoss>,
    pub split: Option<Split>,
    pub share_balance: JsonDecimal,
    pub all_affiliates_share_balance: JsonDecimal,
    pub acb_delta: Option<JsonDecimal>,
    pub total_acb: Option<JsonDecimal>,
    pub acb_per_share: Option<JsonDecimal>,
    pub memo: String,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct YearTotal {
    pub year: i32,
    pub total: JsonDecimal,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct AffiliateGains {
    pub affiliate: String,
    pub total: JsonDecimal,
    pub by_year: Vec<YearTotal>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Gains {
    pub total: JsonDecimal,
    pub total_label: String,
    pub by_year: Vec<YearTotal>,
    /// Only for aggregate gains (null per security).
    pub by_affiliate: Option<Vec<AffiliateGains>>,
}

#[derive(Serialize, Debug)]
pub struct DailyCost {
    pub date: JsonDate,
    pub total: JsonDecimal,
    pub by_security: BTreeMap<Security, JsonDecimal>,
}

#[derive(Serialize, Debug)]
pub struct YearlyMaxCost {
    pub year: i32,
    pub date: JsonDate,
    pub total: JsonDecimal,
    pub by_security: BTreeMap<Security, JsonDecimal>,
}

#[derive(Serialize, Debug)]
pub struct TotalCosts {
    pub daily: Vec<DailyCost>,
    pub yearly_max: Vec<YearlyMaxCost>,
    pub notes: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct Holding {
    pub security: Security,
    pub affiliate: String,
    pub registered: bool,
    pub shares: JsonDecimal,
    pub total_acb: Option<JsonDecimal>,
    pub acb_per_share: Option<JsonDecimal>,
    pub last_settlement_date: JsonDate,
}

// MARK: Builders

/// The render filters in `options`, to echo in the report.
pub fn json_filters(options: &Options) -> Filters {
    let range = options.date_render_filter.as_ref();
    Filters {
        affiliate: options
            .affiliate_render_filter
            .as_ref()
            .map(|f| f.non_registered.name().to_string()),
        security: options.security_render_filter.as_ref().map(|r| r.to_string()),
        from_date: range.filter(|r| r.start > Date::MIN).map(|r| JsonDate(r.start)),
        to_date: range.filter(|r| r.end < Date::MAX).map(|r| JsonDate(r.end)),
    }
}

fn new_report(kind: ReportKind, filters: Filters, body: ReportBody) -> Report {
    Report {
        schema_version: SCHEMA_VERSION,
        acb_version: crate::app::ACB_APP_VERSION,
        report: kind,
        local_currency: Currency::default().to_string(),
        filters,
        body,
        errors: Vec::new(),
        warnings: Vec::new(),
    }
}

/// The value of `val` (in the currency of `fx`) in the local currency.
fn to_local(val: Decimal, fx: &CurrencyAndExchangeRate) -> Decimal {
    if fx.currency.is_default() {
        val
    } else {
        val * *fx.exchange_rate
    }
}

fn fx_json(
    fx: &CurrencyAndExchangeRate,
    amount: Decimal,
    amount_per_share: Option<Decimal>,
) -> Option<Fx> {
    if fx.currency.is_default() {
        return None;
    }
    Some(Fx {
        currency: fx.currency.to_string(),
        rate: dec(*fx.exchange_rate),
        amount: dec(amount),
        amount_per_share: opt_dec(amount_per_share),
    })
}

fn gain_source(action: TxAction) -> Option<CapitalGainSource> {
    match action {
        TxAction::Sell => Some(CapitalGainSource::Disposition),
        TxAction::Roc | TxAction::RiCGDist | TxAction::RiDiv | TxAction::CGDiv => {
            Some(CapitalGainSource::Distribution)
        }
        TxAction::SummaryGain => Some(CapitalGainSource::Summary),
        _ => None,
    }
}

/// Builds a row. This mirrors render_tx_table_model, but with typed values.
pub fn build_row(d: &TxDelta) -> Row {
    let tx = &d.tx;
    let mut row = Row {
        security: tx.security.clone(),
        trade_date: JsonDate(tx.trade_date),
        settlement_date: JsonDate(tx.settlement_date),
        action: tx.action().pretty_str().to_string(),
        affiliate: tx.affiliate.name().to_string(),
        registered: tx.affiliate.registered(),
        display_only: d.display_only,
        shares: None,
        amount: None,
        amount_per_share: None,
        fx: None,
        commission: None,
        commission_fx: None,
        acb_of_sale: None,
        capital_gain: opt_dec(d.capital_gain),
        capital_gain_source: d.capital_gain.and_then(|_| gain_source(tx.action())),
        superficial_loss: None,
        split: None,
        share_balance: dec(*d.post_status.share_balance),
        all_affiliates_share_balance: dec(*d
            .post_status
            .all_affiliate_share_balance),
        acb_delta: opt_dec(displayed_acb_delta(d)),
        total_acb: opt_dec(d.post_status.total_acb.map(|v| *v)),
        acb_per_share: opt_dec(post_acb_per_share(d)),
        memo: tx.memo.clone(),
    };

    match &tx.action_specifics {
        TxActionSpecifics::Buy(_) | TxActionSpecifics::Sell(_) => {
            let (common, sell_specs) = match &tx.action_specifics {
                TxActionSpecifics::Buy(specs) => {
                    (specs.common_buy_sell_attrs(), None)
                }
                TxActionSpecifics::Sell(specs) => {
                    (specs.common_buy_sell_attrs(), Some(specs))
                }
                _ => unreachable!(),
            };
            let fx = &common.tx_currency_and_rate;
            let shares = *common.shares;
            let amount_per_share = *common.amount_per_share;
            let amount = shares * amount_per_share;
            row.shares = Some(dec(shares));
            row.amount = Some(dec(to_local(amount, fx)));
            row.amount_per_share = Some(dec(to_local(amount_per_share, fx)));
            row.fx = fx_json(fx, amount, Some(amount_per_share));

            if !common.commission.is_zero() {
                let comm_fx = common.commission_currency_and_rate();
                let commission = *common.commission;
                row.commission = Some(dec(to_local(commission, comm_fx)));
                if !comm_fx.currency.is_default() {
                    row.commission_fx = Some(CommissionFx {
                        currency: comm_fx.currency.to_string(),
                        rate: dec(*comm_fx.exchange_rate),
                        amount: dec(commission),
                    });
                }
            }

            if let Some(sell_specs) = sell_specs {
                row.acb_of_sale = opt_dec(sell_acb_of_sale(d, shares));
                if d.is_superficial_loss() {
                    let sfl = d.sfl.as_ref().unwrap();
                    let forced = sell_specs
                        .specified_superficial_loss
                        .as_ref()
                        .is_some_and(|s| s.force);
                    row.superficial_loss = Some(SuperficialLoss {
                        amount: dec(*sfl.superficial_loss),
                        ratio: dec(sfl.ratio.to_decimal()),
                        ratio_numerator: dec(*sfl.ratio.numerator),
                        ratio_denominator: dec(*sfl.ratio.denominator),
                        partial: *sfl.ratio.numerator < *sfl.ratio.denominator,
                        forced,
                        potentially_over_applied: sfl.potentially_over_applied,
                    });
                }
            }
        }
        TxActionSpecifics::Roc(dist_specs)
        | TxActionSpecifics::RiCGDist(dist_specs)
        | TxActionSpecifics::RiDiv(dist_specs)
        | TxActionSpecifics::CGDiv(dist_specs) => {
            let fx = &dist_specs.tx_currency_and_rate;
            let shares_held = *d.pre_status.share_balance;
            let (amount, amount_per_share) = dist_amounts(dist_specs, shares_held);
            row.shares = Some(dec(shares_held));
            row.amount = Some(dec(to_local(amount, fx)));
            row.amount_per_share =
                opt_dec(amount_per_share.map(|v| to_local(v, fx)));
            row.fx = fx_json(fx, amount, amount_per_share);
        }
        TxActionSpecifics::SummaryGain(sg_specs) => {
            row.amount = Some(dec(sg_specs.amount));
        }
        TxActionSpecifics::Sfla(sfla_specs) => {
            row.shares = opt_dec(sfla_specs.shares_affected().map(|v| *v));
            row.amount = Some(dec(*sfla_specs.total_amount()));
            row.amount_per_share =
                opt_dec(sfla_specs.amount_per_share().map(|v| *v));
        }
        TxActionSpecifics::Split(split_specs) => {
            row.shares = Some(dec(delta_share_balance_change(d)));
            row.split = Some(Split {
                ratio: split_specs.ratio.to_string(),
                factor: dec(*split_specs.ratio.pre_to_post_factor()),
            });
        }
        TxActionSpecifics::Balance(bal_specs) => {
            row.shares = Some(dec(*bal_specs.shares));
            row.amount = opt_dec(bal_specs.total_acb.map(|v| *v));
        }
    }

    row
}

fn year_totals(gains: &CumulativeCapitalGains) -> Vec<YearTotal> {
    gains
        .capital_gains_year_totals_keys_sorted()
        .into_iter()
        .map(|year| YearTotal {
            year,
            total: dec(gains.capital_gains_years_totals[&year]),
        })
        .collect()
}

fn build_gains(
    gains: &CumulativeCapitalGains,
    total_label: &str,
    by_affiliate: Option<Vec<AffiliateGains>>,
) -> Gains {
    Gains {
        total: dec(gains.capital_gains_total),
        total_label: total_label.to_string(),
        by_year: year_totals(gains),
        by_affiliate,
    }
}

/// Gains per (non-registered) affiliate, for securities without errors (as for
/// the aggregate gains). Affiliates are grouped by base name, so cost pools
/// are included in their affiliate. Sorted by affiliate.
fn build_affiliate_gains(
    deltas_by_sec: &HashMap<Security, DeltaListResult>,
) -> Vec<AffiliateGains> {
    // normalized base name -> (display name, gain deltas)
    let mut by_af = BTreeMap::<String, (String, Vec<TxDelta>)>::new();
    for deltas_res in deltas_by_sec.values() {
        let Ok(deltas) = &deltas_res.0 else {
            continue;
        };
        for d in deltas {
            let af = &d.tx.affiliate;
            if d.capital_gain.is_none() || af.registered() || af.is_global() {
                continue;
            }
            by_af
                .entry(af.base_name_normalized())
                .or_insert_with(|| (af.base_name().to_string(), Vec::new()))
                .1
                .push(d.clone());
        }
    }
    by_af
        .into_values()
        .map(|(name, deltas)| {
            // Each security's deltas are in order, but years are summed anyway.
            let gains = calc_security_cumulative_capital_gains(&deltas);
            AffiliateGains {
                affiliate: name,
                total: dec(gains.capital_gains_total),
                by_year: year_totals(&gains),
            }
        })
        .collect()
}

fn build_total_costs(costs: &Costs) -> TotalCosts {
    let by_security =
        |m: &HashMap<Security, crate::util::decimal::GreaterEqualZeroDecimal>| {
            m.iter().map(|(sec, v)| (sec.clone(), dec(**v))).collect()
        };
    TotalCosts {
        daily: costs
            .total
            .iter()
            .map(|c| DailyCost {
                date: JsonDate(c.day),
                total: dec(*c.total),
                by_security: by_security(&c.sec_max_cost_for_day),
            })
            .collect(),
        yearly_max: costs
            .sorted_years()
            .into_iter()
            .map(|year| {
                let c = &costs.yearly[&year];
                YearlyMaxCost {
                    year,
                    date: JsonDate(c.day),
                    total: dec(*c.total),
                    by_security: by_security(&c.sec_max_cost_for_day),
                }
            })
            .collect(),
        notes: costs.ignored_deltas.clone(),
    }
}

/// Builds the "transactions" report from the filtered deltas (the output of
/// run_acb_app_to_filtered_delta_models, with the affiliate render filter
/// applied).
pub fn build_transactions_report(
    deltas_by_sec: &HashMap<Security, DeltaListResult>,
    filters: Filters,
    date_render_filter: Option<&DateRange>,
    include_total_costs: bool,
) -> Report {
    let gains = get_cumulative_capital_gains(deltas_by_sec);
    let default_gains = CumulativeCapitalGains::default();
    let total_label = gains_total_label(date_render_filter);

    let mut secs: Vec<&Security> = deltas_by_sec.keys().collect();
    secs.sort();

    let mut all_errors = Vec::<Issue>::new();
    let mut all_deltas = Vec::<TxDelta>::new();
    let mut securities = Vec::<SecurityReport>::with_capacity(secs.len());
    for sec in secs {
        let deltas_res = &deltas_by_sec[sec];
        let deltas = deltas_res.deltas_or_partial_deltas();
        if include_total_costs {
            all_deltas.extend(deltas.iter().cloned());
        }
        let errors: Vec<Issue> = match &deltas_res.0 {
            Ok(_) => vec![],
            Err(e) => vec![Issue {
                scope: IssueScope::Security,
                security: Some(sec.clone()),
                affiliate: None,
                date: e.err_settlement_date.map(JsonDate),
                source: None,
                message: e.err_msg.clone(),
            }],
        };
        all_errors.extend(errors.iter().cloned());
        securities.push(SecurityReport {
            security: sec.clone(),
            rows: deltas.iter().map(build_row).collect(),
            capital_gains: build_gains(
                gains.security_gains.get(sec).unwrap_or(&default_gains),
                &total_label,
                None,
            ),
            errors,
        });
    }

    let aggregate_gains = build_gains(
        &gains.aggregate_gains,
        &total_label,
        Some(build_affiliate_gains(deltas_by_sec)),
    );
    let total_costs = if include_total_costs {
        Some(build_total_costs(&calc_total_costs(&all_deltas)))
    } else {
        None
    };

    let mut report = new_report(
        ReportKind::Transactions,
        filters,
        ReportBody::Transactions(TransactionsBody {
            securities,
            aggregate_gains,
            total_costs,
        }),
    );
    report.errors = all_errors;
    report
}

/// Builds the "holdings" report (with the render filters already applied).
pub fn build_holdings_report(
    holdings: &Holdings,
    as_of: Date,
    filters: Filters,
) -> Report {
    let holdings_json = holdings
        .holdings
        .iter()
        .map(|h| Holding {
            security: h.security.clone(),
            affiliate: h.affiliate.name().to_string(),
            registered: h.affiliate.registered(),
            shares: dec(*h.status.share_balance),
            total_acb: opt_dec(h.status.total_acb.map(|v| *v)),
            acb_per_share: opt_dec(h.status.per_share_acb().map(|v| *v)),
            last_settlement_date: JsonDate(h.last_settlement_date),
        })
        .collect();
    let mut report = new_report(
        ReportKind::Holdings,
        filters,
        ReportBody::Holdings(HoldingsBody {
            as_of: JsonDate(as_of),
            holdings: holdings_json,
        }),
    );
    report.errors = holdings
        .errors
        .iter()
        .map(|e| Issue {
            scope: IssueScope::Security,
            security: Some(e.security.clone()),
            affiliate: None,
            date: e.err_settlement_date.map(JsonDate),
            source: None,
            message: e.err_msg.clone(),
        })
        .collect();
    report
}

/// One warning per group of duplicate txs, with the source of the first copy.
/// The message lists the sources of all copies.
pub fn duplicate_tx_warnings(groups: &[DuplicateTxGroup]) -> Vec<Issue> {
    groups
        .iter()
        .map(|g| Issue {
            scope: if g.tx.security.is_some() {
                IssueScope::Security
            } else {
                IssueScope::Global
            },
            security: g.tx.security.clone(),
            affiliate: Some(
                g.tx.affiliate
                    .clone()
                    .unwrap_or_else(Affiliate::default)
                    .name()
                    .to_string(),
            ),
            date: g.tx.settlement_date.map(JsonDate),
            source: g.sources.first().map(|src| IssueSource {
                file: src.file.clone(),
                line: src.line,
            }),
            message: duplicate_tx_group_message(g),
        })
        .collect()
}

/// Builds a report for when processing failed entirely (e.g. a CSV parse or
/// FX rate load failure), with empty results and a single global error.
/// The report kind is "holdings" if `holdings_as_of` is set.
pub fn build_fatal_error_report(
    holdings_as_of: Option<Date>,
    filters: Filters,
    message: &str,
) -> Report {
    let (kind, body) = match holdings_as_of {
        Some(as_of) => (
            ReportKind::Holdings,
            ReportBody::Holdings(HoldingsBody {
                as_of: JsonDate(as_of),
                holdings: vec![],
            }),
        ),
        None => (
            ReportKind::Transactions,
            ReportBody::Transactions(TransactionsBody {
                securities: vec![],
                aggregate_gains: build_gains(
                    &CumulativeCapitalGains::default(),
                    &gains_total_label(None),
                    Some(vec![]),
                ),
                total_costs: None,
            }),
        ),
    };
    let mut report = new_report(kind, filters, body);
    report.errors.push(Issue {
        scope: IssueScope::Global,
        security: None,
        affiliate: None,
        date: None,
        source: None,
        message: message.to_string(),
    });
    report
}

/// Writes the report as pretty-printed JSON, with a trailing newline.
pub fn write_report(
    report: &Report,
    w: &mut dyn std::io::Write,
) -> Result<(), super::model::Error> {
    serde_json::to_writer_pretty(&mut *w, report).map_err(|e| e.to_string())?;
    writeln!(w).map_err(|e| e.to_string())
}

// MARK: Tests
#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rust_decimal_macros::dec;
    use serde_json::{json, Value};
    use time::{Date, Month};

    use super::{
        build_fatal_error_report, build_holdings_report, build_row,
        build_transactions_report, Filters,
    };
    use crate::gezdec as gez;
    use crate::portfolio::{
        bookkeeping::{txs_to_delta_list, DeltaListResult},
        date_filter::filter_delta_results_to_date_range,
        holdings::get_holdings_as_of,
        testlib::TTx,
        BalanceTxSpecifics, Currency, SFLInput, Security, SplitRatio,
        SummaryGainTxSpecifics, Tx, TxAction as A, TxActionSpecifics,
    };
    use crate::util::date::DateRange;

    fn def() -> TTx {
        TTx::default()
    }

    fn to_value<T: serde::Serialize>(v: &T) -> Value {
        serde_json::to_value(v).unwrap()
    }

    fn rows(txs: Vec<Tx>) -> Vec<Value> {
        let res = txs_to_delta_list(&txs);
        res.deltas_or_partial_deltas()
            .iter()
            .map(|d| to_value(&build_row(d)))
            .collect()
    }

    /// Checks that every key in `expected` has that value in `actual`.
    #[track_caller]
    fn assert_subset(actual: &Value, expected: Value) {
        for (k, v) in expected.as_object().unwrap() {
            assert_eq!(&actual[k], v, "key {k} in {actual:#}");
        }
    }

    fn date(y: i32, m: Month, d: u8) -> Date {
        Date::from_calendar_date(y, m, d).unwrap()
    }

    #[test]
    #[rustfmt::skip]
    fn test_buy_sell_fx() {
        let r = rows(vec![
            // USD buy, with a USD commission
            TTx{t_day: 1, act: A::Buy, shares: gez!(10), price: gez!(2), comm: gez!(1),
                curr: Currency::usd(), fx_rate: gez!(1.5), memo: "a memo".to_string(),
                ..def()}.x(),
            // USD sell, with a CAD commission
            TTx{t_day: 2, act: A::Sell, shares: gez!(4), price: gez!(3), comm: gez!(2),
                curr: Currency::usd(), fx_rate: gez!(1.25),
                comm_curr: Currency::cad(), comm_fx_rate: gez!(1), ..def()}.x(),
            // CAD buy, no commission
            TTx{t_day: 3, act: A::Buy, shares: gez!(1), price: gez!(0.035641), ..def()}.x(),
        ]);
        let keys: Vec<&String> = r[0].as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 24);

        assert_subset(&r[0], json!({
            "security": "FOO", "action": "Buy", "affiliate": "Default",
            "registered": false, "display_only": false,
            "shares": "10", "amount": "30", "amount_per_share": "3",
            "fx": {"currency": "USD", "rate": "1.5", "amount": "20", "amount_per_share": "2"},
            "commission": "1.5",
            "commission_fx": {"currency": "USD", "rate": "1.5", "amount": "1"},
            "acb_of_sale": null, "capital_gain": null, "capital_gain_source": null,
            "superficial_loss": null, "split": null,
            "share_balance": "10", "all_affiliates_share_balance": "10",
            "acb_delta": "31.5", "total_acb": "31.5", "acb_per_share": "3.15",
            "memo": "a memo",
        }));
        // 4 * 3 * 1.25 = 15. ACB of sale = 4 * 3.15 = 12.6. Gain = 15 - 2 - 12.6
        assert_subset(&r[1], json!({
            "action": "Sell", "shares": "4", "amount": "15", "amount_per_share": "3.75",
            "fx": {"currency": "USD", "rate": "1.25", "amount": "12", "amount_per_share": "3"},
            "commission": "2", "commission_fx": null,
            "acb_of_sale": "12.6", "capital_gain": "0.4",
            "capital_gain_source": "disposition",
            "share_balance": "6", "acb_delta": "-12.6", "total_acb": "18.9",
        }));
        // Full precision, and no fx for CAD
        assert_subset(&r[2], json!({
            "amount": "0.035641", "fx": null, "commission": null,
            "commission_fx": null, "total_acb": "18.935641",
        }));
    }

    #[test]
    #[rustfmt::skip]
    fn test_superficial_loss() {
        // Partial: sell 4 at a loss, 2 re-bought.
        let r = rows(vec![
            TTx{t_day: 1, act: A::Buy, shares: gez!(4), price: gez!(2), ..def()}.x(),
            TTx{t_day: 50, act: A::Sell, shares: gez!(4), price: gez!(1), ..def()}.x(),
            TTx{t_day: 51, act: A::Buy, shares: gez!(2), price: gez!(1), ..def()}.x(),
        ]);
        assert_subset(&r[1], json!({
            "capital_gain": "-2", "capital_gain_source": "disposition",
            "superficial_loss": {
                "amount": "-2", "ratio": "0.5", "ratio_numerator": "2",
                "ratio_denominator": "4", "partial": true, "forced": false,
                "potentially_over_applied": false,
            },
        }));
        // The automatic SfLA
        assert_subset(&r[2], json!({
            "action": "SfLA", "shares": null, "amount": "2", "amount_per_share": null,
            "acb_delta": "2",
        }));

        // Potentially over-applied
        let r = rows(vec![
            TTx{t_day: 1, act: A::Buy, shares: gez!(5), price: gez!(1.0), af_name: "", ..def()}.x(),
            TTx{t_day: 40, act: A::Sell, shares: gez!(4), price: gez!(0.5), af_name: "", ..def()}.x(),
            TTx{t_day: 41, act: A::Buy, shares: gez!(2), price: gez!(1.0), af_name: "B", ..def()}.x(),
            TTx{t_day: 42, act: A::Sell, shares: gez!(1), price: gez!(2.0), af_name: "B", ..def()}.x(),
        ]);
        let sfl_row = r.iter().find(|r| !r["superficial_loss"].is_null()).unwrap();
        assert_eq!(sfl_row["superficial_loss"]["potentially_over_applied"], json!(true));
        assert_eq!(sfl_row["superficial_loss"]["forced"], json!(false));

        // Forced
        let r = rows(vec![
            TTx{t_day: 1, act: A::Buy, shares: gez!(4), price: gez!(2), ..def()}.x(),
            TTx{t_day: 50, act: A::Sell, shares: gez!(4), price: gez!(1),
                sfl: Some(SFLInput::req_from_dec(dec!(-1), true)), ..def()}.x(),
            TTx{t_day: 51, act: A::Buy, shares: gez!(2), price: gez!(1), ..def()}.x(),
        ]);
        assert_eq!(r[1]["superficial_loss"]["forced"], json!(true), "{:#}", r[1]);
        assert_eq!(r[1]["superficial_loss"]["amount"], json!("-1"));
    }

    #[test]
    #[rustfmt::skip]
    fn test_registered() {
        let r = rows(vec![
            TTx{t_day: 1, act: A::Buy, shares: gez!(4), price: gez!(2), af_name: "(R)",
                ..def()}.x(),
            TTx{t_day: 2, act: A::Sell, shares: gez!(1), price: gez!(3), af_name: "(R)",
                ..def()}.x(),
        ]);
        assert_subset(&r[0], json!({
            "affiliate": "Default (R)", "registered": true, "amount": "8",
            "acb_delta": null, "total_acb": null, "acb_per_share": null,
            "share_balance": "4",
        }));
        assert_subset(&r[1], json!({
            "acb_of_sale": null, "capital_gain": null, "capital_gain_source": null,
            "acb_delta": null, "total_acb": null,
        }));
    }

    #[test]
    #[rustfmt::skip]
    fn test_other_actions() {
        let summary_gain = |t_day, amount| {
            let mut tx = TTx{t_day, act: A::SummaryGain, t_amt: gez!(1), ..def()}.x();
            tx.action_specifics =
                TxActionSpecifics::SummaryGain(SummaryGainTxSpecifics { amount });
            tx
        };
        let balance = |t_day, shares, total_acb| {
            let mut tx = TTx{t_day, act: A::Balance, shares: gez!(1), ..def()}.x();
            tx.action_specifics =
                TxActionSpecifics::Balance(BalanceTxSpecifics { shares, total_acb });
            tx
        };
        let r = rows(vec![
            summary_gain(0, dec!(-12.5)),
            balance(0, gez!(10), Some(gez!(20))),
            // RoC by total, in USD
            TTx{t_day: 2, act: A::Roc, t_amt: gez!(1), curr: Currency::usd(),
                fx_rate: gez!(1.5), ..def()}.x(),
            // CGDiv by amount per share
            TTx{t_day: 3, act: A::CGDiv, price: gez!(0.1), ..def()}.x(),
            TTx{t_day: 4, act: A::Split, split: Some(SplitRatio::parse("3-for-2").unwrap()),
                ..def()}.x(),
        ]);
        assert_subset(&r[0], json!({
            "action": "SummaryGain", "shares": null, "amount": "-12.5",
            "amount_per_share": null, "capital_gain": "-12.5",
            "capital_gain_source": "summary", "acb_delta": null,
        }));
        assert_subset(&r[1], json!({
            "action": "Balance", "shares": "10", "amount": "20",
            "amount_per_share": null, "acb_delta": null, "total_acb": "20",
            "acb_per_share": "2",
        }));
        assert_subset(&r[2], json!({
            "action": "RoC", "shares": "10", "amount": "1.5", "amount_per_share": "0.15",
            "fx": {"currency": "USD", "rate": "1.5", "amount": "1", "amount_per_share": "0.1"},
            "capital_gain": null, "acb_delta": "-1.5", "total_acb": "18.5",
        }));
        assert_subset(&r[3], json!({
            "action": "CGDiv", "shares": "10", "amount": "1", "amount_per_share": "0.1",
            "fx": null, "capital_gain": "1", "capital_gain_source": "distribution",
            "acb_delta": null, "total_acb": "18.5",
        }));
        assert_subset(&r[4], json!({
            "action": "Split", "shares": "5", "amount": null,
            "split": {"ratio": "3-for-2", "factor": "1.5"},
            "share_balance": "15", "acb_delta": null, "total_acb": "18.5",
        }));
    }

    #[rustfmt::skip]
    fn deltas_by_sec() -> HashMap<Security, DeltaListResult> {
        let mut m = HashMap::new();
        m.insert("FOO".to_string(), txs_to_delta_list(&vec![
            TTx{s_yr: 2020, s_doy: 1, act: A::Buy, shares: gez!(10), price: gez!(1), ..def()}.x(),
            TTx{s_yr: 2020, s_doy: 2, act: A::Buy, shares: gez!(10), price: gez!(1), af_name: "JsonTestAf",
                ..def()}.x(),
            TTx{s_yr: 2021, s_doy: 1, act: A::Sell, shares: gez!(2), price: gez!(2), ..def()}.x(),
            TTx{s_yr: 2022, s_doy: 1, act: A::Sell, shares: gez!(5), price: gez!(2), af_name: "JsonTestAf",
                ..def()}.x(),
            TTx{s_yr: 2022, s_doy: 2, act: A::Buy, shares: gez!(3), price: gez!(1), af_name: "(R)",
                ..def()}.x(),
        ]));
        // Oversell error
        m.insert("BAR".to_string(), txs_to_delta_list(&vec![
            TTx{sec: "BAR".to_string(), s_yr: 2020, s_doy: 1, act: A::Buy, shares: gez!(1),
                price: gez!(1), ..def()}.x(),
            TTx{sec: "BAR".to_string(), s_yr: 2021, s_doy: 5, act: A::Sell, shares: gez!(2),
                price: gez!(1), ..def()}.x(),
        ]));
        m
    }

    #[test]
    fn test_transactions_report() {
        let deltas = deltas_by_sec();
        let report = to_value(&build_transactions_report(
            &deltas,
            Filters::default(),
            None,
            true,
        ));

        assert_eq!(report["schema_version"], json!(1));
        assert_eq!(report["report"], json!("transactions"));
        assert_eq!(report["local_currency"], json!("CAD"));
        assert!(report.get("holdings").is_none());
        assert!(report.get("as_of").is_none());
        assert_eq!(report["warnings"], json!([]));

        let secs: Vec<&Value> =
            report["securities"].as_array().unwrap().iter().collect();
        assert_eq!(secs[0]["security"], json!("BAR"));
        assert_eq!(secs[1]["security"], json!("FOO"));

        // Error security, with partial rows
        assert_eq!(secs[0]["rows"].as_array().unwrap().len(), 1);
        assert_eq!(secs[0]["errors"].as_array().unwrap().len(), 1);
        let err = &secs[0]["errors"][0];
        assert_eq!(err["scope"], json!("security"));
        assert_eq!(err["security"], json!("BAR"));
        assert_eq!(err["date"], json!("2021-01-06"));
        assert_eq!(err["affiliate"], Value::Null);
        assert_eq!(err["source"], Value::Null);
        assert_eq!(report["errors"], secs[0]["errors"]);
        assert_eq!(secs[0]["capital_gains"]["total"], json!("0"));

        // Gains. FOO: Default +2 in 2021, Spouse +5 in 2022
        assert_eq!(
            secs[1]["capital_gains"],
            json!({
                "total": "7", "total_label": "Since inception",
                "by_year": [{"year": 2021, "total": "2"}, {"year": 2022, "total": "5"}],
                "by_affiliate": null,
            })
        );
        assert_eq!(
            report["aggregate_gains"],
            json!({
                "total": "7", "total_label": "Since inception",
                "by_year": [{"year": 2021, "total": "2"}, {"year": 2022, "total": "5"}],
                "by_affiliate": [
                    {"affiliate": "Default", "total": "2",
                     "by_year": [{"year": 2021, "total": "2"}]},
                    {"affiliate": "JsonTestAf", "total": "5",
                     "by_year": [{"year": 2022, "total": "5"}]},
                ],
            })
        );

        // Costs
        let costs = &report["total_costs"];
        assert!(costs["daily"].as_array().unwrap().len() > 0);
        assert_eq!(costs["daily"][0]["date"], json!("2020-01-02"));
        assert_eq!(costs["daily"][0]["by_security"]["FOO"], json!("10"));
        assert_eq!(costs["yearly_max"][0]["year"], json!(2020));
        assert!(costs["notes"].is_array());

        // Without total costs
        let report = to_value(&build_transactions_report(
            &deltas,
            Filters::default(),
            None,
            false,
        ));
        assert_eq!(report["total_costs"], Value::Null);
    }

    #[test]
    fn test_transactions_report_date_filter() {
        let range = DateRange::new(date(2021, Month::January, 1), Date::MAX);
        let deltas = filter_delta_results_to_date_range(deltas_by_sec(), &range);
        let report = to_value(&build_transactions_report(
            &deltas,
            Filters {
                from_date: Some(super::JsonDate(range.start)),
                ..Filters::default()
            },
            Some(&range),
            false,
        ));
        assert_eq!(report["filters"]["from_date"], json!("2021-01-01"));
        assert_eq!(report["filters"]["to_date"], Value::Null);

        let foo = &report["securities"][1];
        let rows = foo["rows"].as_array().unwrap();
        let display_only: Vec<(&str, bool)> = rows
            .iter()
            .map(|r| {
                (
                    r["action"].as_str().unwrap(),
                    r["display_only"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            display_only,
            vec![
                ("Balance", true),
                ("Balance", true),
                ("Sell", false),
                ("Sell", false),
                ("Buy", false)
            ]
        );
        assert_eq!(rows[0]["settlement_date"], json!("2020-12-31"));
        assert_eq!(rows[0]["capital_gain"], Value::Null);
        assert_eq!(
            foo["capital_gains"]["total_label"],
            json!("Total since 2021-01-01")
        );
    }

    #[test]
    fn test_holdings_and_fatal_reports() {
        let as_of = date(2021, Month::December, 31);
        let holdings = get_holdings_as_of(&deltas_by_sec(), as_of);
        let report =
            to_value(&build_holdings_report(&holdings, as_of, Filters::default()));
        assert_eq!(report["report"], json!("holdings"));
        assert_eq!(report["as_of"], json!("2021-12-31"));
        assert!(report.get("securities").is_none());
        assert_eq!(
            report["holdings"][0],
            json!({
                "security": "FOO", "affiliate": "Default", "registered": false,
                "shares": "8", "total_acb": "8", "acb_per_share": "1",
                "last_settlement_date": "2021-01-02",
            })
        );
        assert_eq!(report["errors"][0]["security"], json!("BAR"));
        assert_eq!(report["errors"][0]["date"], json!("2021-01-06"));

        let report =
            to_value(&build_fatal_error_report(None, Filters::default(), "boom"));
        assert_eq!(report["report"], json!("transactions"));
        assert_eq!(report["securities"], json!([]));
        assert_eq!(report["total_costs"], Value::Null);
        assert_eq!(
            report["errors"],
            json!([{"scope": "global", "security": null, "affiliate": null,
                    "date": null, "source": null, "message": "boom"}])
        );

        let report = to_value(&build_fatal_error_report(
            Some(as_of),
            Filters::default(),
            "boom",
        ));
        assert_eq!(report["report"], json!("holdings"));
        assert_eq!(report["holdings"], json!([]));
        assert_eq!(report["errors"][0]["scope"], json!("global"));
    }

    #[test]
    fn test_write_report() {
        let report = build_fatal_error_report(None, Filters::default(), "boom");
        let mut out = Vec::<u8>::new();
        super::write_report(&report, &mut out).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("{\n  \"schema_version\": 1,\n"), "{s}");
        assert!(s.ends_with("}\n"));
    }

    /// Collects every key in v, recursively, except for the keys of maps keyed
    /// by data (by_security).
    fn collect_keys(v: &Value, keys: &mut std::collections::BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                for (k, child) in m {
                    keys.insert(k.clone());
                    if k == "by_security" {
                        continue;
                    }
                    collect_keys(child, keys);
                }
            }
            Value::Array(a) => a.iter().for_each(|c| collect_keys(c, keys)),
            _ => (),
        }
    }

    /// Every field of the JSON model must be documented in docs/json-output.md
    #[test]
    #[rustfmt::skip]
    fn test_doc_mentions_all_keys() {
        let doc = crate::cmd::JSON_OUTPUT_DOC;
        let mut keys = std::collections::BTreeSet::<String>::new();

        // A transactions report with every optional part filled in
        let mut deltas = deltas_by_sec();
        deltas.insert("QUX".to_string(), txs_to_delta_list(&vec![
            TTx{sec: "QUX".to_string(), t_day: 1, act: A::Buy, shares: gez!(4), price: gez!(2),
                comm: gez!(1), curr: Currency::usd(), fx_rate: gez!(1.5), ..def()}.x(),
            TTx{sec: "QUX".to_string(), t_day: 2, act: A::Split,
                split: Some(SplitRatio::parse("2-for-1").unwrap()), ..def()}.x(),
            TTx{sec: "QUX".to_string(), t_day: 50, act: A::Sell, shares: gez!(8), price: gez!(0.5),
                ..def()}.x(),
            TTx{sec: "QUX".to_string(), t_day: 51, act: A::Buy, shares: gez!(2), price: gez!(0.5),
                ..def()}.x(),
        ]));
        let report = build_transactions_report(&deltas, Filters::default(), None, true);
        let report_v = to_value(&report);
        let rows = report_v["securities"].as_array().unwrap().iter()
            .flat_map(|s| s["rows"].as_array().unwrap().iter()).collect::<Vec<_>>();
        for field in ["fx", "commission_fx", "superficial_loss", "split"] {
            assert!(rows.iter().any(|r| !r[field].is_null()), "No row with {field}");
        }
        collect_keys(&report_v, &mut keys);

        let as_of = date(2021, Month::December, 31);
        let holdings = get_holdings_as_of(&deltas_by_sec(), as_of);
        let mut report = build_holdings_report(&holdings, as_of, Filters::default());
        // Reserved fields
        report.errors[0].source =
            Some(super::IssueSource { file: "x.csv".to_string(), line: 2 });
        collect_keys(&to_value(&report), &mut keys);

        for k in ["potentially_over_applied", "commission_fx", "yearly_max", "as_of", "line"] {
            assert!(keys.contains(k), "{k} not in {keys:?}");
        }
        let undocumented: Vec<&String> =
            keys.iter().filter(|k| !doc.contains(&format!("\"{k}\""))).collect();
        assert!(undocumented.is_empty(),
                "Not documented in docs/json-output.md: {undocumented:?}");
        assert!(doc.contains(&format!("Schema version: **{}**", super::SCHEMA_VERSION)));
    }
}
