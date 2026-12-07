use std::collections::HashMap;
use std::io::Write;

use regex::Regex;
use time::Date;

use crate::{
    app::config::AcbConfig,
    fx::io::RateLoader,
    portfolio::{
        bookkeeping::{txs_to_delta_list, DeltaListResult},
        duplicate_txs::{
            duplicate_tx_group_message, find_duplicate_txs, DuplicateTxGroup,
            SourcedCsvTx, TxSource, DUPLICATE_TXS_NOTE,
        },
        io::{
            tx_csv::{parse_tx_csv, TxCsvParseOptions},
            tx_loader::load_tx_rates,
        },
        tx_utils::apply_security_rename,
        AffiliateFilter, Security, Tx,
    },
    util::{
        date::DateRange,
        rw::{DescribedReader, WriteHandle},
    },
    write_errln,
};

pub type Error = String;

/// The format of output written to stdout.
/// Does not apply to -d/-z (csv_output_dir/zip), which always write CSV files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// Console tables
    #[default]
    Text,
    /// All tables in a single CSV stream (see CsvStreamWriter)
    Csv,
    /// A single JSON document (see outfmt::json). Not supported in summary
    /// mode.
    Json,
}

pub struct Options {
    pub affiliate_render_filter: Option<AffiliateFilter>,
    /// Only render securities matching this (unanchored) regex.
    /// Does not affect calculations.
    pub security_render_filter: Option<Regex>,
    /// Only render rows settling within this (inclusive) range, plus opening
    /// balances. Does not affect calculations.
    pub date_render_filter: Option<DateRange>,
    pub render_full_dollar_values: bool,
    pub summary_mode_latest_date: Option<Date>,
    /// If set, render the holdings report as of this date, instead of the
    /// regular calculation output.
    pub holdings_as_of: Option<Date>,
    pub split_annual_summary_gains: bool,
    pub render_total_costs: bool,
    pub csv_output_dir: Option<String>,
    pub csv_output_zip: Option<String>,
    pub csv_parse_options: TxCsvParseOptions,
    /// Add ANSI colours to console text tables. Ignored for CSV output.
    pub text_color: bool,
    pub output_format: OutputFormat,
}

impl Options {
    pub fn summary_mode(&self) -> bool {
        self.summary_mode_latest_date.is_some()
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            affiliate_render_filter: None,
            security_render_filter: None,
            date_render_filter: None,
            render_full_dollar_values: false,
            summary_mode_latest_date: None,
            holdings_as_of: None,
            split_annual_summary_gains: false,
            render_total_costs: false,
            csv_output_dir: None,
            csv_output_zip: None,
            csv_parse_options: TxCsvParseOptions::default(),
            text_color: false,
            output_format: OutputFormat::default(),
        }
    }
}

pub enum AppRenderMode {
    Default,
    ByAffiliateIfMultiple,
}

/// The output of run_acb_app_to_delta_models.
pub struct DeltaModels {
    pub deltas_by_sec: HashMap<Security, DeltaListResult>,
    /// Identical tx rows found in the inputs (empty if
    /// TxCsvParseOptions::warn_duplicate_txs is false). These have already
    /// been written to err_printer as warnings.
    // Only read by the JSON output, which is not in the wasm build.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub duplicate_txs: Vec<DuplicateTxGroup>,
}

/// This is a partial component of the app as a whole, just to generate TxDeltas.
/// What this does _not_ do is do any aggregation calculations, like
/// yearly capital gains and costs.
pub async fn run_acb_app_to_delta_models(
    csv_file_readers: Vec<DescribedReader>,
    csv_parse_options: &TxCsvParseOptions,
    config: Option<&AcbConfig>,
    rate_loader: &mut RateLoader,
    mut err_printer: WriteHandle,
) -> Result<DeltaModels, Error> {
    let mut all_txs = Vec::<Tx>::new();
    let mut sourced_csv_txs = Vec::<SourcedCsvTx>::new();
    let mut global_read_index: u32 = 0;
    for mut csv_reader in csv_file_readers {
        let mut csv_txs = parse_tx_csv(
            &mut csv_reader,
            global_read_index,
            &csv_parse_options,
            &mut err_printer,
        )?;

        if let Some(cfg) = config {
            for tx in &mut csv_txs {
                apply_security_rename(tx, &cfg.symbol_renames);
            }
        }

        load_tx_rates(&mut csv_txs, rate_loader).await?;

        if csv_parse_options.warn_duplicate_txs {
            // parse_tx_csv returns one tx per record, in order, after the
            // header line.
            sourced_csv_txs.extend(csv_txs.iter().enumerate().map(|(i, tx)| {
                SourcedCsvTx {
                    tx: tx.clone(),
                    source: TxSource {
                        file: csv_reader.desc().to_string(),
                        line: i as u64 + 2,
                    },
                }
            }));
        }

        let mut txs = Vec::<Tx>::with_capacity(csv_txs.len());
        for csv_tx in csv_txs {
            txs.push(Tx::try_from(csv_tx)?)
        }

        global_read_index += txs.len() as u32;
        all_txs.append(&mut txs);
    }

    let duplicate_txs = find_duplicate_txs(&sourced_csv_txs);
    for group in &duplicate_txs {
        write_errln!(
            err_printer,
            "Warning: {}",
            duplicate_tx_group_message(group)
        );
    }
    if !duplicate_txs.is_empty() {
        write_errln!(err_printer, "{DUPLICATE_TXS_NOTE}");
    }

    all_txs.sort();
    let txs_by_sec = crate::portfolio::split_txs_by_security(all_txs);

    let mut delta_results = HashMap::<Security, DeltaListResult>::new();

    for (sec, mut sec_txs) in txs_by_sec {
        crate::portfolio::global_affiliate_txs::replace_global_security_txs(
            &mut sec_txs,
        )?;

        let deltas_res = txs_to_delta_list(&sec_txs);
        delta_results.insert(sec, deltas_res);
    }

    Ok(DeltaModels {
        deltas_by_sec: delta_results,
        duplicate_txs,
    })
}
