//! Diagnostics for Sells which take a share balance below zero.
//!
//! When a Sell exceeds the current holdings, delta calculation stops, and only
//! the transactions before it are rendered. To avoid fixing these one at a time
//! (run, add a correction, re-run), this lists every balance-changing
//! transaction from the failing one onward, with the running balance it would
//! have if it were allowed to go negative. This only depends on share counts,
//! not on ACB, so it can be computed even though the ACB calculation failed.

use rust_decimal::Decimal;

use crate::portfolio::{Tx, TxActionSpecifics};

use super::AffiliatePortfolioSecurityStatuses;

struct TraceRow<'a> {
    tx: &'a Tx,
    change: Decimal,
    balance: Decimal,
    /// How much further the balance dropped below the previous lowest
    /// balance, if this tx set a new low.
    new_shortfall: Option<Decimal>,
}

fn share_change(tx: &Tx, balance: Decimal) -> Option<Decimal> {
    match &tx.action_specifics {
        TxActionSpecifics::Buy(specs) => Some(*specs.shares),
        TxActionSpecifics::Sell(specs) => Some(-*specs.shares),
        TxActionSpecifics::Split(specs) => {
            let new_balance =
                (balance * *specs.ratio.post_split) / *specs.ratio.pre_split;
            Some(new_balance - balance)
        }
        TxActionSpecifics::Balance(specs) => Some(*specs.shares - balance),
        TxActionSpecifics::Roc(_)
        | TxActionSpecifics::RiCGDist(_)
        | TxActionSpecifics::RiDiv(_)
        | TxActionSpecifics::CGDiv(_)
        | TxActionSpecifics::Sfla(_)
        | TxActionSpecifics::SummaryGain(_) => None,
    }
}

fn signed_str(d: Decimal) -> String {
    if d.is_sign_negative() && !d.is_zero() {
        d.to_string()
    } else {
        format!("+{}", d)
    }
}

/// If txs[idx] is a Sell which exceeds its affiliate's current share balance,
/// returns a multi-line description of the affiliate's balance from that tx
/// onward. Returns None otherwise.
pub fn oversell_balance_trace(
    idx: usize,
    txs: &[Tx],
    ptf_statuses: &AffiliatePortfolioSecurityStatuses,
) -> Option<String> {
    let first_tx = &txs[idx];
    let sell_shares = match &first_tx.action_specifics {
        TxActionSpecifics::Sell(specs) => *specs.shares,
        _ => return None,
    };
    let af = &first_tx.affiliate;
    let start_balance: Decimal = ptf_statuses
        .get_latest_post_status_for_affiliate(af)
        .map(|s| *s.share_balance)
        .unwrap_or(Decimal::ZERO);
    if sell_shares <= start_balance {
        return None;
    }

    let mut rows = Vec::<TraceRow>::new();
    let mut balance = start_balance;
    let mut lowest = Decimal::ZERO;
    let mut lowest_tx: Option<&Tx> = None;
    for tx in txs[idx..].iter().filter(|tx| &tx.affiliate == af) {
        let change = match share_change(tx, balance) {
            Some(c) => c,
            None => continue,
        };
        balance += change;
        let new_shortfall = if balance < lowest {
            let shortfall = lowest - balance;
            lowest = balance;
            lowest_tx = Some(tx);
            Some(shortfall)
        } else {
            None
        };
        rows.push(TraceRow {
            tx,
            change,
            balance,
            new_shortfall,
        });
    }

    let header = [
        "Trade Date",
        "Settlement Date",
        "TX",
        "Change",
        "Balance",
        "Shortfall",
        "Memo",
    ];
    let cells: Vec<[String; 7]> = rows
        .iter()
        .map(|r| {
            [
                r.tx.trade_date.to_string(),
                r.tx.settlement_date.to_string(),
                r.tx.action().pretty_str().to_string(),
                signed_str(r.change),
                r.balance.to_string(),
                r.new_shortfall.map(|s| format!("+{}", s)).unwrap_or_default(),
                r.tx.memo.clone(),
            ]
        })
        .collect();

    let mut widths = header.map(|h| h.len());
    for row in &cells {
        for (w, cell) in widths.iter_mut().zip(row.iter()) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let fmt_line = |row: &[&str]| -> String {
        let line = row
            .iter()
            .zip(widths.iter())
            .enumerate()
            .map(|(i, (cell, w))| match i {
                // Right-align numeric columns
                3 | 4 | 5 => format!("{:>w$}", cell, w = w),
                _ => format!("{:<w$}", cell, w = w),
            })
            .collect::<Vec<_>>()
            .join("  ");
        format!("  {}", line.trim_end())
    };

    let mut out = format!(
        "Share balance of {} for {} from this transaction onward, if allowed to \
        go negative (start: {}). Shortfall is the additional shares needed \
        each time the balance reaches a new low:\n",
        first_tx.security,
        af.name(),
        start_balance
    );
    out += &fmt_line(&header);
    out += "\n";
    for row in &cells {
        let refs: Vec<&str> = row.iter().map(|s| s.as_str()).collect();
        out += &fmt_line(&refs);
        out += "\n";
    }
    // lowest_tx is always set, since the first row is a new low.
    let lowest_tx = lowest_tx.unwrap();
    out += &format!(
        "Lowest balance: {} (on {}). Total shortfall: {}. Final balance: {}.",
        lowest, lowest_tx.trade_date, -lowest, balance
    );
    Some(out)
}

#[cfg(test)]
mod tests {
    use crate::gezdec as gez;
    use crate::portfolio::bookkeeping::testlib::TPSS;
    use crate::portfolio::bookkeeping::AffiliatePortfolioSecurityStatuses;
    use crate::portfolio::testlib::{default_sec, TTx};
    use crate::portfolio::{Affiliate, SplitRatio, Tx, TxAction as A};
    use crate::util::decimal::GreaterEqualZeroDecimal;

    use super::oversell_balance_trace;

    fn statuses_with_balance(
        af: &Affiliate,
        shares: GreaterEqualZeroDecimal,
    ) -> AffiliatePortfolioSecurityStatuses {
        let mut st = AffiliatePortfolioSecurityStatuses::new(default_sec());
        st.set_latest_post_status(
            af,
            TPSS {
                shares,
                all_shares: shares,
                total_acb: Some(gez!(0)),
                ..TPSS::d()
            }
            .x(),
        );
        st
    }

    /// Returns the data rows, without the date columns, and with whitespace
    /// collapsed.
    fn data_lines(trace: &str) -> Vec<String> {
        // Skip the description and header lines, and the summary line.
        let lines: Vec<&str> = trace.lines().collect();
        lines[2..lines.len() - 1]
            .iter()
            .map(|l| l.split_whitespace().skip(2).collect::<Vec<_>>().join(" "))
            .collect()
    }

    #[test]
    fn test_no_trace_when_not_oversold() {
        let af = Affiliate::default();
        let st = statuses_with_balance(&af, gez!(10));
        let txs: Vec<Tx> = vec![
            TTx {
                t_day: 1,
                act: A::Sell,
                shares: gez!(10),
                price: gez!(1),
                ..TTx::d()
            }
            .x(),
            TTx {
                t_day: 2,
                act: A::Buy,
                shares: gez!(10),
                price: gez!(1),
                ..TTx::d()
            }
            .x(),
        ];
        assert!(oversell_balance_trace(0, &txs, &st).is_none());
        assert!(oversell_balance_trace(1, &txs, &st).is_none());
    }

    #[test]
    fn test_trace_multiple_lows() {
        let af = Affiliate::default();
        let st = statuses_with_balance(&af, gez!(100));
        let txs: Vec<Tx> = vec![
            // Goes to -50 (new low, +50)
            TTx {
                t_day: 1,
                act: A::Sell,
                shares: gez!(150),
                price: gez!(1),
                memo: "first".to_string(),
                ..TTx::d()
            }
            .x(),
            // Other affiliate: ignored
            TTx {
                t_day: 2,
                act: A::Buy,
                shares: gez!(1000),
                price: gez!(1),
                af_name: "B",
                ..TTx::d()
            }
            .x(),
            // Not balance-changing: ignored
            TTx {
                t_day: 2,
                act: A::Roc,
                price: gez!(0.1),
                ..TTx::d()
            }
            .x(),
            // -70 (new low, +20)
            TTx {
                t_day: 3,
                act: A::Sell,
                shares: gez!(20),
                price: gez!(1),
                ..TTx::d()
            }
            .x(),
            // -10
            TTx {
                t_day: 4,
                act: A::Buy,
                shares: gez!(60),
                price: gez!(1),
                ..TTx::d()
            }
            .x(),
            // -20 (not a new low)
            TTx {
                t_day: 5,
                act: A::Split,
                split: Some(SplitRatio::parse("2-for-1").unwrap()),
                ..TTx::d()
            }
            .x(),
            // -100 (new low, +30)
            TTx {
                t_day: 6,
                act: A::Sell,
                shares: gez!(80),
                price: gez!(1),
                ..TTx::d()
            }
            .x(),
            // 0
            TTx {
                t_day: 7,
                act: A::Buy,
                shares: gez!(100),
                price: gez!(1),
                ..TTx::d()
            }
            .x(),
        ];

        let trace = oversell_balance_trace(0, &txs, &st).unwrap();
        if std::env::var("VERBOSE").is_ok() {
            eprintln!("{trace}");
        }
        assert!(trace.contains("start: 100"), "{trace}");
        assert_eq!(
            data_lines(&trace),
            vec![
                "Sell -150 -50 +50 first",
                "Sell -20 -70 +20",
                "Buy +60 -10",
                "Split -10 -20",
                "Sell -80 -100 +30",
                "Buy +100 0",
            ]
        );
        assert!(
            trace.ends_with(&format!(
                "Lowest balance: -100 (on {}). Total shortfall: 100. \
                Final balance: 0.",
                txs[6].trade_date
            )),
            "{trace}"
        );
    }
}
