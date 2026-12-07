//! Detection of identical (duplicate) transaction rows across all inputs.
//!
//! Broker exports often overlap (e.g. a Jan-Feb export and a full-year
//! export). If both are loaded, the overlapping transactions are applied twice,
//! and the results are quietly wrong. Real identical trades are possible
//! though, so duplicates only produce warnings. Rows which differ in any field
//! (including the memo) are not duplicates, so users can distinguish real
//! identical trades by giving them different memos.

use std::collections::HashMap;

use time::Date;

use crate::portfolio::{Affiliate, CsvTx, Security};

/// Where a transaction row was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxSource {
    /// The description of the input (usually the file path).
    pub file: String,
    /// The 1-based line of the row in the file (the header is line 1).
    pub line: u64,
}

/// A row read from an input, with where it was read from.
#[derive(Clone, Debug)]
pub struct SourcedCsvTx {
    pub tx: CsvTx,
    pub source: TxSource,
}

/// A set of rows which are identical in every field.
#[derive(Clone, Debug)]
pub struct DuplicateTxGroup {
    /// The first of the identical rows (in load order).
    pub tx: CsvTx,
    /// The sources of all copies, in load order. Always at least 2.
    pub sources: Vec<TxSource>,
}

/// Whether `a` and `b` are identical in every field (other than read order).
fn csv_txs_identical(a: &CsvTx, b: &CsvTx) -> bool {
    CsvTx {
        read_index: b.read_index,
        ..a.clone()
    } == *b
}

/// Finds groups of rows which are identical in every field except their read
/// order (memo included).
///
/// Groups are returned in the load order of their first copy.
pub fn find_duplicate_txs(txs: &[SourcedCsvTx]) -> Vec<DuplicateTxGroup> {
    // Bucket by a cheap key first, to avoid comparing every pair of rows.
    // Each bucket holds lists of indices of identical rows.
    let mut buckets =
        HashMap::<(Option<&Security>, Option<Date>), Vec<Vec<usize>>>::new();
    for (i, stx) in txs.iter().enumerate() {
        let key = (stx.tx.security.as_ref(), stx.tx.settlement_date);
        let sets = buckets.entry(key).or_default();
        match sets.iter_mut().find(|set| csv_txs_identical(&txs[set[0]].tx, &stx.tx))
        {
            Some(set) => set.push(i),
            None => sets.push(vec![i]),
        }
    }

    let mut dup_sets: Vec<Vec<usize>> =
        buckets.into_values().flatten().filter(|set| set.len() > 1).collect();
    dup_sets.sort_by_key(|set| set[0]);

    dup_sets
        .into_iter()
        .map(|set| DuplicateTxGroup {
            tx: txs[set[0]].tx.clone(),
            sources: set.iter().map(|i| txs[*i].source.clone()).collect(),
        })
        .collect()
}

fn opt_str<T: ToString>(v: &Option<T>) -> String {
    v.as_ref().map(|v| v.to_string()).unwrap_or_else(|| "?".to_string())
}

/// A short description of the duplicated tx, like
/// "FOO Buy of 10 shares, settled 2024-01-05".
pub fn duplicate_tx_group_summary(group: &DuplicateTxGroup) -> String {
    let tx = &group.tx;
    let mut s = format!("{} {}", opt_str(&tx.security), opt_str(&tx.action));
    if let Some(shares) = tx.shares {
        s += &format!(" of {} shares", shares.normalize());
    }
    if let Some(af) = &tx.affiliate {
        if *af != Affiliate::default() {
            s += &format!(" ({})", af.name());
        }
    }
    s += &format!(", settled {}", opt_str(&tx.settlement_date));
    s
}

/// The warning message for a duplicate group (without a "Warning: " prefix).
pub fn duplicate_tx_group_message(group: &DuplicateTxGroup) -> String {
    let sources: Vec<String> = group
        .sources
        .iter()
        .map(|s| format!("{} line {}", s.file, s.line))
        .collect();
    format!(
        "Duplicate transaction ({} identical rows): {}: {}",
        group.sources.len(),
        duplicate_tx_group_summary(group),
        sources.join(", ")
    )
}

/// Advice to print once after the duplicate warnings.
pub const DUPLICATE_TXS_NOTE: &str = "\
All copies of duplicate transactions are applied. If they come from \
overlapping exports, remove the extra copies. If they are separate \
transactions, give them different memos (or use --no-dup-warnings) to \
silence these warnings.";

#[cfg(test)]
mod tests {
    use rust_decimal_macros::dec;

    use super::{find_duplicate_txs, SourcedCsvTx, TxSource};
    use crate::{
        portfolio::{Affiliate, CsvTx, Currency, TxAction},
        testlib::assert_vec_eq,
        util::date::parse_standard_date,
    };

    fn buy(sec: &str, date: &str, shares: rust_decimal::Decimal) -> CsvTx {
        let d = parse_standard_date(date).unwrap();
        CsvTx {
            security: Some(sec.to_string()),
            trade_date: Some(d),
            settlement_date: Some(d),
            action: Some(TxAction::Buy),
            shares: Some(shares),
            amount_per_share: Some(dec!(10)),
            commission: Some(dec!(1)),
            tx_currency: Some(Currency::cad()),
            memo: Some("m".to_string()),
            affiliate: Some(Affiliate::default()),
            ..CsvTx::default()
        }
    }

    fn sourced(txs: Vec<(CsvTx, &str)>) -> Vec<SourcedCsvTx> {
        txs.into_iter()
            .enumerate()
            .map(|(i, (mut tx, file))| {
                tx.read_index = i as u32;
                SourcedCsvTx {
                    tx,
                    source: TxSource {
                        file: file.to_string(),
                        line: i as u64 + 2,
                    },
                }
            })
            .collect()
    }

    fn src_lines(txs: &[SourcedCsvTx]) -> Vec<Vec<u64>> {
        find_duplicate_txs(txs)
            .iter()
            .map(|g| g.sources.iter().map(|s| s.line).collect())
            .collect()
    }

    #[test]
    fn test_find_duplicate_txs() {
        // No duplicates
        let txs = sourced(vec![
            (buy("FOO", "2024-01-05", dec!(10)), "a"),
            (buy("FOO", "2024-01-05", dec!(11)), "a"),
            (buy("BAR", "2024-01-05", dec!(10)), "a"),
            (buy("FOO", "2024-01-06", dec!(10)), "a"),
        ]);
        assert!(find_duplicate_txs(&txs).is_empty());

        // Any differing field makes rows distinct
        let base = buy("FOO", "2024-01-05", dec!(10));
        let variants: Vec<CsvTx> = vec![
            CsvTx {
                action: Some(TxAction::Sell),
                ..base.clone()
            },
            CsvTx {
                trade_date: Some(parse_standard_date("2024-01-03").unwrap()),
                ..base.clone()
            },
            CsvTx {
                amount_per_share: Some(dec!(10.01)),
                ..base.clone()
            },
            CsvTx {
                commission: Some(dec!(0)),
                ..base.clone()
            },
            CsvTx {
                tx_currency: Some(Currency::usd()),
                ..base.clone()
            },
            CsvTx {
                tx_curr_to_local_exchange_rate: Some(dec!(1.3)),
                ..base.clone()
            },
            CsvTx {
                memo: Some("other".to_string()),
                ..base.clone()
            },
            CsvTx {
                affiliate: Some(Affiliate::default_registered()),
                ..base.clone()
            },
        ];
        for v in variants {
            let txs = sourced(vec![(base.clone(), "a"), (v.clone(), "a")]);
            assert!(find_duplicate_txs(&txs).is_empty(), "{v:?}");
        }

        // Numerically equal decimals are identical
        let txs = sourced(vec![
            (base.clone(), "a"),
            (
                CsvTx {
                    shares: Some(dec!(10.00)),
                    ..base.clone()
                },
                "b",
            ),
        ]);
        assert_vec_eq(src_lines(&txs), vec![vec![2, 3]]);

        // Multiple groups, ordered by first copy, with sources in load order
        let txs = sourced(vec![
            (buy("FOO", "2024-01-06", dec!(1)), "a"), // 2
            (buy("FOO", "2024-01-05", dec!(1)), "a"), // 3
            (buy("FOO", "2024-01-05", dec!(2)), "a"), // 4
            (buy("FOO", "2024-01-05", dec!(1)), "b"), // 5
            (buy("FOO", "2024-01-06", dec!(1)), "b"), // 6
            (buy("FOO", "2024-01-05", dec!(1)), "c"), // 7
        ]);
        assert_vec_eq(src_lines(&txs), vec![vec![2, 6], vec![3, 5, 7]]);
        let groups = find_duplicate_txs(&txs);
        let files: Vec<&str> =
            groups[1].sources.iter().map(|s| s.file.as_str()).collect();
        assert_eq!(files, vec!["a", "b", "c"]);
        assert_eq!(groups[1].tx.read_index, 1);
    }
}
