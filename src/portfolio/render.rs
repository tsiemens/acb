use std::collections::HashMap;

use rust_decimal::Decimal;

use crate::util::decimal::{dollar_precision_str, is_negative, is_positive};

use super::{
    bookkeeping::Costs, CumulativeCapitalGains, CurrencyAndExchangeRate, TxAction,
    TxDelta,
};

#[derive(Default)]
pub struct RenderTable {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub footer: Vec<String>,
    pub notes: Vec<String>,
    pub errors: Vec<String>,
    /// Optional semantic hints about cells, which writers may use for styling
    /// (e.g. colour in the console). Does not affect the cell text.
    pub styles: TableStyles,
}

/// What a cell's value represents, for writers that style their output.
/// Writers decide how (or whether) to present each kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    /// A capital gain (positive)
    Gain,
    /// A capital loss (negative)
    Loss,
    /// A capital loss which was (at least partly) superficial
    SuperficialLoss,
    /// The action of a transaction
    Action(TxAction),
    /// Secondary information, like memos, or values which are not applicable.
    Muted,
}

/// The style hint of a single cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CellStyle {
    /// Applies to the whole cell
    Whole(CellKind),
    /// Applies to each line of a multi-line cell. Lines without an entry
    /// (or with None) are unstyled.
    PerLine(Vec<Option<CellKind>>),
}

impl CellStyle {
    /// The kind for line `line_idx` of the cell.
    pub fn line_kind(&self, line_idx: usize) -> Option<CellKind> {
        match self {
            CellStyle::Whole(k) => Some(*k),
            CellStyle::PerLine(kinds) => kinds.get(line_idx).copied().flatten(),
        }
    }
}

/// Sparse style hints for a RenderTable. Keys are (row, column) indexes into
/// RenderTable::rows, and column indexes into RenderTable::footer.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct TableStyles {
    pub cells: HashMap<(usize, usize), CellStyle>,
    pub footer: HashMap<usize, CellStyle>,
}

impl TableStyles {
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty() && self.footer.is_empty()
    }
}

/// The kind of a gain/loss amount, by its sign. Zero has no kind.
fn gain_loss_kind(val: Decimal) -> Option<CellKind> {
    if is_positive(&val) {
        Some(CellKind::Gain)
    } else if is_negative(&val) {
        Some(CellKind::Loss)
    } else {
        None
    }
}

impl From<super::io::tx_csv::PlainCsvTable> for RenderTable {
    fn from(value: super::io::tx_csv::PlainCsvTable) -> Self {
        RenderTable {
            header: value.header.into_iter().map(String::from).collect(),
            rows: value.rows,
            ..Default::default()
        }
    }
}

pub struct CostsTables {
    pub total: RenderTable,
    pub yearly: RenderTable,
}

#[derive(PartialEq)]
pub enum SignDisplay {
    OnlyMinus,
    PlusAndMinus,
}

const EMPTY_CELL: &str = "-";

fn empty_cell() -> String {
    EMPTY_CELL.to_string()
}

struct PrintHelper {
    print_all_decimals: bool,
    display_none_env_setting: bool,
}

impl PrintHelper {
    pub fn new(print_all_decimals: bool) -> PrintHelper {
        // Set our setting to explicitly display None instead
        // of just '-'. This can make things slightly more clear
        // while debugging.
        let display_none_env_setting = match std::env::var("DISPLAY_OPT_NONE") {
            Ok(value) => !(value.trim().is_empty() || value.trim() == "0"),
            Err(_) => false,
        };

        PrintHelper {
            print_all_decimals,
            display_none_env_setting,
        }
    }

    /// Gets the pretty string representation we will
    /// use to render Option::None.
    /// Users most of the time do not care about the implementation
    /// detail, so we don't necessarily want to show "None",
    /// but we may in some cases for development.
    fn str_for_none(&self) -> &str {
        if self.display_none_env_setting {
            "None"
        } else {
            EMPTY_CELL
        }
    }

    /// Get the representation for a currency *value*, without
    /// any indication of what that currency is (like a dollar sign).
    fn curr_str(&self, val: Decimal) -> String {
        if self.print_all_decimals {
            val.to_string()
        } else {
            dollar_precision_str(&val)
        }
    }

    /// Get a pretty representation for a dollar value
    pub fn dollar_str(&self, val: Decimal) -> String {
        format!("${}", self.curr_str(val))
    }

    pub fn opt_dollar_str(&self, opt_val: Option<Decimal>) -> String {
        match opt_val {
            Some(val) => self.dollar_str(val),
            None => self.str_for_none().to_string(),
        }
    }

    /// Get a pretty representation for a currency value, which
    /// could be either in the default or a non-default currency.
    pub fn curr_with_fx_str(
        &self,
        val: Decimal,
        fx: &CurrencyAndExchangeRate,
    ) -> String {
        if fx.currency.is_default() {
            self.dollar_str(val)
        } else {
            let local_val = val * *fx.exchange_rate;
            format!(
                "{}\n({} {})",
                self.dollar_str(local_val),
                self.curr_str(val),
                fx.currency
            )
        }
    }

    pub fn opt_curr_with_fx_str(
        &self,
        opt_val: Option<Decimal>,
        fx: &CurrencyAndExchangeRate,
    ) -> String {
        match opt_val {
            Some(val) => self.curr_with_fx_str(val, fx),
            None => self.str_for_none().to_string(),
        }
    }

    pub fn plus_minus_dollar(&self, val: Decimal, sign: SignDisplay) -> String {
        self.plus_minus_opt_dollar(Some(val), sign)
    }

    pub fn plus_minus_opt_dollar(
        &self,
        opt_val: Option<Decimal>,
        sign: SignDisplay,
    ) -> String {
        let val = match opt_val {
            Some(v) => v,
            None => {
                return self.str_for_none().to_string();
            }
        };
        if is_negative(&val) {
            format!("-${}", self.curr_str(val * Decimal::NEGATIVE_ONE))
        } else {
            let plus = if sign == SignDisplay::PlusAndMinus {
                "+"
            } else {
                ""
            };
            format!("{}${}", plus, self.curr_str(val))
        }
    }
}

/// For any string s, splits it so that it will fit into a column
/// of width `max_width`.
/// Newlines are respected. Only breaks across words, so if there
/// are any words longer than max_width, they will force the
/// line-width to exceed the max.
fn wrap_str_to_width(s: &str, max_width: usize) -> String {
    let mut new_lines = Vec::<String>::new();
    for line in s.split("\n") {
        if line.len() > max_width {
            let mut new_line = String::new();
            let words = line.split(" ");
            for word in words {
                if new_line.is_empty() {
                    new_line += word;
                } else {
                    if (new_line.len() + 1 + word.len()) > max_width {
                        // We need to wrap here.
                        new_lines.push(new_line);
                        new_line = word.to_string();
                    } else {
                        new_line += " ";
                        new_line += word;
                    }
                }
            }

            if !new_line.is_empty() {
                new_lines.push(new_line);
            }
        } else {
            new_lines.push(line.to_string());
        }
    }

    new_lines.join("\n")
}

pub fn render_tx_table_model(
    deltas: &Vec<TxDelta>,
    gains: &CumulativeCapitalGains,
    render_full_dollar_values: bool,
) -> RenderTable {
    let s = String::from;
    let ph = PrintHelper::new(render_full_dollar_values);

    let header: Vec<String> = vec![
        "Security",
        "Trade Date",
        "Settl. Date",
        "TX",
        "Amount",
        "Shares",
        "Amt/Share",
        "ACB",
        "Commission",
        "Cap. Gain",
        "Share Balance",
        "ACB +/-",
        "New ACB",
        "New ACB/Share",
        "Affiliate",
        "Memo",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    const TX_COL: usize = 3;
    const CAP_GAIN_COL: usize = 9;
    const MEMO_COL: usize = 15;

    let mut rows = Vec::<Vec<String>>::new();
    let mut styles = TableStyles::default();

    let mut saw_superficial_loss = false;
    let mut saw_over_applied_sfl = false;
    let mut saw_t_slip_cap_gain = false;
    let mut saw_summary_gain = false;

    for d in deltas {
        let mut superficial_loss_asterix = "".to_string();
        let tx = &d.tx;
        let row_idx = rows.len();
        let mut cap_gain_kind: Option<CellKind> = None;

        match &tx.action_specifics {
            super::TxActionSpecifics::Sell(sell_specs) => {
                let specified_sfl_is_forced =
                    if let Some(sfl) = &sell_specs.specified_superficial_loss {
                        sfl.force
                    } else {
                        false
                    };
                if d.is_superficial_loss() {
                    let sfl = d.sfl.as_ref().unwrap();
                    let extra_sfl_note_str = if sfl.potentially_over_applied {
                        "[1]"
                    } else {
                        ""
                    };

                    superficial_loss_asterix = format!(
                        " *\n(SfL {}{}; {}{})",
                        ph.plus_minus_dollar(
                            *sfl.superficial_loss,
                            SignDisplay::OnlyMinus
                        ),
                        if specified_sfl_is_forced { "!" } else { "" },
                        sfl.ratio.round_dp(2),
                        extra_sfl_note_str
                    );
                    saw_superficial_loss = true;
                    saw_over_applied_sfl |= sfl.potentially_over_applied;
                }
            }
            _ => {}
        }

        let changing_new_share_balance_str = || {
            if d.post_status.share_balance
                == d.post_status.all_affiliate_share_balance
            {
                d.post_status.share_balance.to_string()
            } else {
                format!(
                    "{} / {}",
                    d.post_status.share_balance,
                    d.post_status.all_affiliate_share_balance
                )
            }
        };

        let mut amount_str = String::new();
        let shares: Option<Decimal>;
        let mut amount_per_share_str = String::new();
        let mut acb_of_sale: Option<String> = None;
        let mut commission: Option<String> = None;
        let mut capital_gains: Option<String> = None;
        let mut new_share_balance = String::new();
        let mut acb_delta = d.acb_delta();

        match &tx.action_specifics {
            super::TxActionSpecifics::Buy(_) | super::TxActionSpecifics::Sell(_) => {
                let buy_sell_specs = match &tx.action_specifics {
                    super::TxActionSpecifics::Sell(specs) => {
                        specs.common_buy_sell_attrs()
                    }
                    super::TxActionSpecifics::Buy(specs) => {
                        specs.common_buy_sell_attrs()
                    }
                    _ => panic!(),
                };

                amount_str = ph.curr_with_fx_str(
                    *buy_sell_specs.shares * *buy_sell_specs.amount_per_share,
                    &buy_sell_specs.tx_currency_and_rate,
                );
                shares = Some(*buy_sell_specs.shares);
                amount_per_share_str = ph.curr_with_fx_str(
                    *buy_sell_specs.amount_per_share,
                    &buy_sell_specs.tx_currency_and_rate,
                );
                if tx.action() == super::TxAction::Sell {
                    acb_of_sale = if is_positive(&*d.pre_status.share_balance) {
                        match d.pre_status.total_acb {
                            Some(pre_total_acb) => {
                                let pre_acb_per_share =
                                    *pre_total_acb / *d.pre_status.share_balance;
                                Some(ph.dollar_str(
                                    pre_acb_per_share * *buy_sell_specs.shares,
                                ))
                            }
                            None => None,
                        }
                    } else {
                        None
                    };

                    if let Some(cap_gain) = d.capital_gain {
                        capital_gains = Some(format!(
                            "{}{}",
                            ph.plus_minus_dollar(cap_gain, SignDisplay::OnlyMinus),
                            superficial_loss_asterix
                        ));
                        cap_gain_kind = if d.is_superficial_loss() {
                            Some(CellKind::SuperficialLoss)
                        } else {
                            gain_loss_kind(cap_gain)
                        };
                    }
                }

                commission = if buy_sell_specs.commission.is_zero() {
                    None
                } else {
                    Some(ph.curr_with_fx_str(
                        *buy_sell_specs.commission,
                        buy_sell_specs.commission_currency_and_rate(),
                    ))
                };

                new_share_balance = changing_new_share_balance_str();
            }
            super::TxActionSpecifics::Roc(dist_specs)
            | super::TxActionSpecifics::RiCGDist(dist_specs)
            | super::TxActionSpecifics::RiDiv(dist_specs)
            | super::TxActionSpecifics::CGDiv(dist_specs) => {
                shares = Some(*d.pre_status.share_balance);
                match &dist_specs.amount {
                    super::TotalOrAmountPerShare::Total(total) => {
                        amount_str = ph.curr_with_fx_str(
                            **total,
                            &dist_specs.tx_currency_and_rate,
                        );
                        amount_per_share_str = ph.curr_with_fx_str(
                            **total / shares.unwrap(),
                            &dist_specs.tx_currency_and_rate,
                        );
                    }
                    super::TotalOrAmountPerShare::AmountPerShare(aps) => {
                        amount_str = ph.curr_with_fx_str(
                            shares.unwrap() * **aps,
                            &dist_specs.tx_currency_and_rate,
                        );
                        amount_per_share_str = ph.curr_with_fx_str(
                            **aps,
                            &dist_specs.tx_currency_and_rate,
                        );
                    }
                }

                if let Some(cap_gain) = d.capital_gain {
                    capital_gains = Some(format!(
                        "{} (T)",
                        ph.plus_minus_dollar(cap_gain, SignDisplay::OnlyMinus),
                    ));
                    cap_gain_kind = gain_loss_kind(cap_gain);
                    saw_t_slip_cap_gain = true;
                }

                if acb_delta.is_some_and(|v| v.is_zero())
                    && tx.action() == super::TxAction::CGDiv
                {
                    // Theoretically, the delta should _always_ be zero with CGDiv,
                    // but for the sake of sanity, let's not overwrite it if not.
                    acb_delta = None;
                }
            }
            super::TxActionSpecifics::SummaryGain(sg_specs) => {
                // Not a real trade or distribution. Shares and ACB are unaffected,
                // so only show the amount and the gain.
                shares = None;
                amount_str =
                    ph.plus_minus_dollar(sg_specs.amount, SignDisplay::OnlyMinus);
                if let Some(cap_gain) = d.capital_gain {
                    capital_gains = Some(format!(
                        "{} (S)",
                        ph.plus_minus_dollar(cap_gain, SignDisplay::OnlyMinus),
                    ));
                    cap_gain_kind = gain_loss_kind(cap_gain);
                    saw_summary_gain = true;
                }
                acb_delta = None;
            }
            super::TxActionSpecifics::Sfla(sfla_specs) => {
                amount_str = ph.curr_with_fx_str(
                    *sfla_specs.total_amount(),
                    &CurrencyAndExchangeRate::default(),
                );
                shares = sfla_specs.shares_affected().map(|s| *s);
                amount_per_share_str = ph.opt_curr_with_fx_str(
                    sfla_specs.amount_per_share().map(|s| *s),
                    &CurrencyAndExchangeRate::default(),
                );
            }
            super::TxActionSpecifics::Split(split_specs) => {
                // Show the change in shares in the shares column, and the
                // mult factor along the new balance. We render an approximate of
                // the multiplication factor, since we don't actually multiple
                // by the factor itself in practice.
                shares =
                    Some(*d.post_status.share_balance - *d.pre_status.share_balance);
                let factor = *split_specs.ratio.pre_to_post_factor();
                let factor_str = if factor.fract().is_zero() {
                    factor.trunc().to_string()
                } else {
                    format!("{:.4}", factor).trim_end_matches('0').to_string()
                };
                new_share_balance = format!(
                    "{} ({} ~ x{})",
                    changing_new_share_balance_str(),
                    split_specs.ratio,
                    factor_str
                );
                // Splits to not affect ACB, so we don't want to show anything
                acb_delta = None;
            }
            super::TxActionSpecifics::Balance(bal_specs) => {
                // Not a trade. Show the position established, with its total ACB
                // as the amount, rather than as an ACB change.
                shares = Some(*bal_specs.shares);
                amount_str = bal_specs
                    .total_acb
                    .map(|acb| ph.dollar_str(*acb))
                    .unwrap_or_default();
                new_share_balance = changing_new_share_balance_str();
                acb_delta = None;
            }
        }

        let acb_per_share: Option<String> =
            if is_positive(&*d.post_status.share_balance) {
                if let Some(post_acb) = d.post_status.total_acb {
                    Some(ph.dollar_str(*post_acb / *d.post_status.share_balance))
                } else {
                    None
                }
            } else {
                None
            };

        let row = vec![
            tx.security.clone(),
            tx.trade_date.to_string(),
            tx.settlement_date.to_string(),
            tx.action().med_pretty_str().to_string(),
            amount_str,
            shares.map_or(empty_cell(), |s| s.to_string()),
            amount_per_share_str,
            acb_of_sale.unwrap_or(empty_cell()),
            commission.unwrap_or(empty_cell()),
            capital_gains.unwrap_or(empty_cell()),
            new_share_balance,
            ph.plus_minus_opt_dollar(acb_delta, SignDisplay::PlusAndMinus),
            ph.opt_dollar_str(d.post_status.total_acb.map(|d| *d)),
            acb_per_share.unwrap_or(empty_cell()),
            tx.affiliate.name().to_string(),
            wrap_str_to_width(tx.memo.as_str(), 32),
        ];
        styles.cells.insert(
            (row_idx, TX_COL),
            CellStyle::Whole(CellKind::Action(tx.action())),
        );
        if let Some(kind) = cap_gain_kind {
            styles.cells.insert((row_idx, CAP_GAIN_COL), CellStyle::Whole(kind));
        }
        if !tx.memo.is_empty() {
            styles
                .cells
                .insert((row_idx, MEMO_COL), CellStyle::Whole(CellKind::Muted));
        }
        rows.push(row);
    } // for d in deltas

    // Footer
    let years = gains.capital_gains_year_totals_keys_sorted();
    let mut year_strs = Vec::<String>::new();
    let mut year_val_strs = Vec::<String>::new();
    // One per line of the values cell: the total, then each year.
    let mut footer_val_kinds = vec![gain_loss_kind(gains.capital_gains_total)];
    for year in &years {
        year_strs.push(year.to_string());
        let yearly_total = *gains.capital_gains_years_totals.get(&year).unwrap();
        year_val_strs
            .push(ph.plus_minus_dollar(yearly_total, SignDisplay::OnlyMinus));
        footer_val_kinds.push(gain_loss_kind(yearly_total));
    }
    let mut total_footer_label = s("Total");
    let mut total_footer_vals_str =
        ph.plus_minus_dollar(gains.capital_gains_total, SignDisplay::OnlyMinus);
    if years.len() > 0 {
        total_footer_label =
            format!("{}{}{}", total_footer_label, "\n", year_strs.join("\n"));
        total_footer_vals_str = format!(
            "{}{}{}",
            total_footer_vals_str,
            "\n",
            year_val_strs.join("\n")
        );
    }

    let mut footer = Vec::with_capacity(header.len());
    footer.resize(header.len(), s(""));
    footer[8] = total_footer_label;
    footer[CAP_GAIN_COL] = total_footer_vals_str;
    styles.footer.insert(CAP_GAIN_COL, CellStyle::PerLine(footer_val_kinds));

    // Notes
    let mut notes = Vec::<String>::new();
    if saw_t_slip_cap_gain {
        notes.push(s(
            " <gain> (T) = Capital gain that should appear on your T-Slip",
        ));
    }
    if saw_summary_gain {
        notes.push(s(" <gain> (S) = Capital gain/loss carried forward from a \
            summarized period (not a real transaction)"));
    }
    if saw_superficial_loss {
        notes.push(s(" SfL = Superficial loss adjustment"));
    }
    if saw_over_applied_sfl {
        notes.push(s(" [1] Superficial loss was potentially over-applied, \
        resulting in a lower-than-expected allowable capital loss.\n     \
             See I.1 vs I.2 under \"Interpretations of ACB distribution\" at \
             https://github.com/tsiemens/acb/wiki/Superficial-Losses"));
    }

    RenderTable {
        header,
        rows,
        footer: footer,
        notes: notes,
        errors: Vec::new(),
        styles,
    }
}

/// render_aggregate_capital_gains generates a RenderTable that will render out to this:
///
///	| Year             | Capital Gains |
///	+------------------+---------------+
///	| 2000             | xxxx.xx       |
///	| 2001             | xxxx.xx       |
///	| Since inception  | xxxx.xx       |
///
/// The last row's label is total_row_label (e.g. "Since inception").
pub fn render_aggregate_capital_gains(
    gains: &CumulativeCapitalGains,
    total_row_label: &str,
    render_full_dollar_values: bool,
) -> RenderTable {
    let s = String::from;

    let ph = PrintHelper::new(render_full_dollar_values);

    let mut rows = Vec::<Vec<String>>::new();
    let mut styles = TableStyles::default();
    let mut add_gain_style = |row_idx: usize, val: Decimal| {
        if let Some(kind) = gain_loss_kind(val) {
            styles.cells.insert((row_idx, 1), CellStyle::Whole(kind));
        }
    };

    let years = gains.capital_gains_year_totals_keys_sorted();
    for year in years {
        let yearly_total = gains.capital_gains_years_totals[&year];

        add_gain_style(rows.len(), yearly_total);
        rows.push(vec![
            year.to_string(),
            ph.plus_minus_dollar(yearly_total, SignDisplay::OnlyMinus),
        ]);
    }

    add_gain_style(rows.len(), gains.capital_gains_total);
    rows.push(vec![
        s(total_row_label),
        ph.plus_minus_dollar(gains.capital_gains_total, SignDisplay::OnlyMinus),
    ]);

    RenderTable {
        header: vec![s("Year"), s("Capital Gains")],
        rows: rows,
        footer: vec![],
        notes: vec![],
        errors: vec![],
        styles,
    }
}

pub const REGISTERED_ACB_CELL: &str = "N/A (registered)";

/// Renders one row per holding, with its share balance and ACB.
/// ACB is not tracked for registered affiliates, so is shown as N/A.
pub fn render_holdings(
    holdings: &super::holdings::Holdings,
    as_of: time::Date,
    render_full_dollar_values: bool,
) -> RenderTable {
    let s = String::from;
    let ph = PrintHelper::new(render_full_dollar_values);

    let mut styles = TableStyles::default();
    let rows = holdings
        .holdings
        .iter()
        .enumerate()
        .map(|(row_idx, h)| {
            let (total_acb, acb_per_share) = match h.status.total_acb {
                Some(acb) => (
                    ph.dollar_str(*acb),
                    ph.opt_dollar_str(h.status.per_share_acb().map(|v| *v)),
                ),
                None => {
                    for col in [3, 4] {
                        styles.cells.insert(
                            (row_idx, col),
                            CellStyle::Whole(CellKind::Muted),
                        );
                    }
                    (s(REGISTERED_ACB_CELL), s(REGISTERED_ACB_CELL))
                }
            };
            vec![
                h.security.clone(),
                h.affiliate.name().to_string(),
                h.status.share_balance.to_string(),
                total_acb,
                acb_per_share,
                h.last_settlement_date.to_string(),
            ]
        })
        .collect();

    RenderTable {
        header: vec![
            s("Security"),
            s("Affiliate"),
            s("Shares"),
            s("Total ACB"),
            s("ACB/Share"),
            s("Last Settlement Date"),
        ],
        rows,
        footer: vec![],
        notes: vec![format!(
            "Holdings as of the end of {as_of}, by settlement date."
        )],
        errors: holdings.errors.clone(),
        styles,
    }
}

pub fn render_total_costs(
    costs: &Costs,
    render_full_dollar_values: bool,
) -> CostsTables {
    let mut securities: Vec<&String> = costs.security_set.iter().collect();
    securities.sort();

    let s = String::from;

    let ph = PrintHelper::new(render_full_dollar_values);

    // Total table:

    let mut total_costs_headers = Vec::<String>::with_capacity(2 + securities.len());
    total_costs_headers.push(s("Date"));
    total_costs_headers.push(s("Total"));
    total_costs_headers
        .append(&mut securities.iter().map(|s| (**s).clone()).collect());

    let mut total_costs_rows = Vec::<Vec<String>>::new();
    for max_day_costs in &costs.total {
        // Row is: Date, Total, Securities...
        let mut row = Vec::<String>::with_capacity(2 + securities.len());
        row.push(max_day_costs.day.to_string());
        row.push(ph.dollar_str(*max_day_costs.total));
        for sec in &securities {
            row.push(
                ph.dollar_str(
                    **max_day_costs.sec_max_cost_for_day.get(*sec).unwrap(),
                ),
            )
        }

        total_costs_rows.push(row);
    }

    let total_table = RenderTable {
        header: total_costs_headers,
        rows: total_costs_rows,
        footer: vec![],
        notes: costs.ignored_deltas.clone(),
        errors: vec![],
        styles: TableStyles::default(),
    };

    // Yearly table:

    let mut yearly_costs_headers =
        Vec::<String>::with_capacity(3 + securities.len());
    yearly_costs_headers.push(s("Year"));
    yearly_costs_headers.push(s("Date"));
    yearly_costs_headers.push(s("Total"));
    yearly_costs_headers
        .append(&mut securities.iter().map(|s| (**s).clone()).collect());

    let mut year_costs_rows = Vec::<Vec<String>>::new();

    for year in costs.sorted_years() {
        // Row is: Year, Date, Total, Securities...
        let max_year_costs = costs.yearly.get(&year).unwrap();

        let mut row = Vec::<String>::with_capacity(3 + securities.len());
        row.push(year.to_string());
        row.push(max_year_costs.day.to_string());
        row.push(ph.dollar_str(*max_year_costs.total));
        for sec in &securities {
            row.push(ph.dollar_str(
                **max_year_costs.sec_max_cost_for_day.get(*sec).unwrap(),
            ))
        }

        year_costs_rows.push(row);
    }

    let yearly_table = RenderTable {
        header: yearly_costs_headers,
        rows: year_costs_rows,
        footer: vec![],
        notes: costs.ignored_deltas.clone(),
        errors: vec![],
        styles: TableStyles::default(),
    };

    CostsTables {
        total: total_table,
        yearly: yearly_table,
    }
}

// MARK: Tests
#[cfg(test)]
mod tests {
    use crate::portfolio::render::wrap_str_to_width;

    #[test]
    fn test_wrap_str_to_width() {
        assert_eq!(wrap_str_to_width("", 10).as_str(), "");
        assert_eq!(wrap_str_to_width("Bla", 10).as_str(), "Bla");
        assert_eq!(wrap_str_to_width("  Bla  ", 10).as_str(), "  Bla  ");
        assert_eq!(wrap_str_to_width("Bla\n  ", 10).as_str(), "Bla\n  ");
        assert_eq!(wrap_str_to_width("Bla\nbla", 10).as_str(), "Bla\nbla");

        assert_eq!(
            wrap_str_to_width("Verylongword\nbla", 5).as_str(),
            "Verylongword\nbla"
        );
        assert_eq!(
            wrap_str_to_width("Verylongword bla", 5).as_str(),
            "Verylongword\nbla"
        );
        assert_eq!(
            wrap_str_to_width("Bla Verylongword", 5).as_str(),
            "Bla\nVerylongword"
        );
        assert_eq!(
            wrap_str_to_width("Bla1 bla2 bla3 bla4", 10).as_str(),
            "Bla1 bla2\nbla3 bla4"
        );
    }

    #[test]
    #[rustfmt::skip]
    fn test_render_summary_gain() {
        use rust_decimal_macros::dec;

        use crate::gezdec as gez;
        use crate::portfolio::{
            bookkeeping::txs_to_delta_list, calc_security_cumulative_capital_gains,
            testlib::TTx, SummaryGainTxSpecifics, TxAction as A, TxActionSpecifics,
        };

        let summary_gain = |t_day, amount| {
            let mut tx = TTx{t_day, act: A::SummaryGain, t_amt: gez!(1),
                             memo: "a gain summary".to_string(), ..Default::default()}.x();
            tx.action_specifics =
                TxActionSpecifics::SummaryGain(SummaryGainTxSpecifics { amount });
            tx
        };
        // Summary rows come first for a security, so these are on a zero-share
        // position.
        let txs = vec![
            summary_gain(0, dec!(-12.5)),
            summary_gain(1, dec!(3)),
            TTx{t_day: 2, act: A::Buy, shares: gez!(2), price: gez!(5),
                ..Default::default()}.x(),
        ];
        let deltas = txs_to_delta_list(&txs).unwrap_full_deltas();
        let gains = calc_security_cumulative_capital_gains(&deltas);
        let table = super::render_tx_table_model(&deltas, &gains, false);

        let col = |name: &str| table.header.iter().position(|h| h == name)
            .unwrap_or_else(|| panic!("no column {name} in {:?}", table.header));
        let row0 = &table.rows[0];
        assert_eq!(row0[col("TX")], "Summarized Gain");
        assert_eq!(row0[col("Amount")], "-$12.50");
        assert_eq!(row0[col("Shares")], super::empty_cell());
        assert_eq!(row0[col("Cap. Gain")], "-$12.50 (S)");
        assert_eq!(row0[col("ACB +/-")], super::empty_cell());

        let row1 = &table.rows[1];
        assert_eq!(row1[col("Amount")], "$3.00");
        assert_eq!(row1[col("Cap. Gain")], "$3.00 (S)");

        assert!(table.notes.iter().any(|n| n.contains("(S) = Capital gain/loss carried forward")));
    }

    #[test]
    #[rustfmt::skip]
    fn test_render_tx_table_styles() {
        use crate::gezdec as gez;
        use crate::portfolio::{
            bookkeeping::txs_to_delta_list, calc_security_cumulative_capital_gains,
            testlib::TTx, TxAction as A,
        };
        use super::{CellKind as K, CellStyle};

        let txs = vec![
            TTx{t_day: 0, act: A::Buy, shares: gez!(10), price: gez!(10),
                memo: "first".to_string(), ..Default::default()}.x(),
            // Gain
            TTx{t_day: 1, act: A::Sell, shares: gez!(2), price: gez!(12),
                ..Default::default()}.x(),
            // Loss
            TTx{t_day: 50, act: A::Sell, shares: gez!(2), price: gez!(5),
                ..Default::default()}.x(),
            // Superficial loss (re-bought within 30 days, shares still held)
            TTx{t_day: 100, act: A::Sell, shares: gez!(2), price: gez!(5),
                ..Default::default()}.x(),
            TTx{t_day: 101, act: A::Buy, shares: gez!(1), price: gez!(5),
                ..Default::default()}.x(),
        ];
        let deltas = txs_to_delta_list(&txs).unwrap_full_deltas();
        let gains = calc_security_cumulative_capital_gains(&deltas);
        let table = super::render_tx_table_model(&deltas, &gains, false);

        let col = |name: &str| table.header.iter().position(|h| h == name).unwrap();
        let style = |row: usize, name: &str| table.styles.cells.get(&(row, col(name))).cloned();
        let tx_rows: Vec<&str> = table.rows.iter().map(|r| r[col("TX")].as_str()).collect();
        let sell_rows: Vec<usize> = tx_rows.iter().enumerate()
            .filter(|(_, t)| **t == "Sell").map(|(i, _)| i).collect();
        assert_eq!(sell_rows.len(), 3);

        assert_eq!(style(0, "TX"), Some(CellStyle::Whole(K::Action(A::Buy))));
        assert_eq!(style(0, "Memo"), Some(CellStyle::Whole(K::Muted)));
        assert_eq!(style(0, "Cap. Gain"), None);
        assert_eq!(style(sell_rows[0], "TX"), Some(CellStyle::Whole(K::Action(A::Sell))));
        assert_eq!(style(sell_rows[0], "Memo"), None);
        assert_eq!(style(sell_rows[0], "Cap. Gain"), Some(CellStyle::Whole(K::Gain)));
        assert_eq!(style(sell_rows[1], "Cap. Gain"), Some(CellStyle::Whole(K::Loss)));
        assert_eq!(style(sell_rows[2], "Cap. Gain"),
                   Some(CellStyle::Whole(K::SuperficialLoss)));

        // Footer: total, then each year
        let footer_style = table.styles.footer.get(&col("Cap. Gain")).unwrap();
        let n_footer_lines = table.footer[col("Cap. Gain")].lines().count();
        assert!(n_footer_lines >= 2);
        for i in 0..n_footer_lines {
            let line = table.footer[col("Cap. Gain")].lines().nth(i).unwrap();
            let exp = if line.starts_with('-') { Some(K::Loss) } else { Some(K::Gain) };
            assert_eq!(footer_style.line_kind(i), exp, "line {i}: {line}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn test_render_balance() {
        use crate::gezdec as gez;
        use crate::portfolio::{
            bookkeeping::txs_to_delta_list, calc_security_cumulative_capital_gains,
            testlib::TTx, BalanceTxSpecifics, TxAction as A, TxActionSpecifics,
        };

        let balance = |t_day, shares, total_acb, af_name| {
            let mut tx = TTx{t_day, act: A::Balance, shares: gez!(1), af_name,
                             memo: "Summary".to_string(), ..Default::default()}.x();
            tx.action_specifics =
                TxActionSpecifics::Balance(BalanceTxSpecifics { shares, total_acb });
            tx
        };
        let txs = vec![
            balance(0, gez!(3), Some(gez!(10)), ""),
            balance(0, gez!(2), None, "(R)"),
            TTx{t_day: 2, act: A::Buy, shares: gez!(2), price: gez!(5),
                ..Default::default()}.x(),
        ];
        let deltas = txs_to_delta_list(&txs).unwrap_full_deltas();
        let gains = calc_security_cumulative_capital_gains(&deltas);
        let table = super::render_tx_table_model(&deltas, &gains, false);

        let col = |name: &str| table.header.iter().position(|h| h == name)
            .unwrap_or_else(|| panic!("no column {name} in {:?}", table.header));
        let row0 = &table.rows[0];
        assert_eq!(row0[col("TX")], "Balance");
        assert_eq!(row0[col("Amount")], "$10.00");
        assert_eq!(row0[col("Shares")], "3");
        assert_eq!(row0[col("Amt/Share")], "");
        assert_eq!(row0[col("Cap. Gain")], super::empty_cell());
        assert_eq!(row0[col("Share Balance")], "3");
        assert_eq!(row0[col("ACB +/-")], super::empty_cell());
        assert_eq!(row0[col("New ACB")], "$10.00");
        assert_eq!(row0[col("New ACB/Share")], "$3.33");

        let row1 = &table.rows[1];
        assert_eq!(row1[col("TX")], "Balance");
        assert_eq!(row1[col("Amount")], "");
        assert_eq!(row1[col("Shares")], "2");
        assert_eq!(row1[col("Share Balance")], "2 / 5");
    }
}
