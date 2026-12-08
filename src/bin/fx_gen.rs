use std::path::PathBuf;

use acb::peripheral::fx_gen_impl::{run_fx_gen, FxGenOptions};
use acb::util::basic::SError;
use acb::util::rw::{DescribedReader, WriteHandle};
use clap::Parser;

/// Generates the reciprocal FX (USD.FX) transactions for the foreign-currency
/// Buys and Sells in one or more ACB transaction CSVs, and writes them to stdout.
///
/// Buying a security in USD sells USD.FX, and selling one buys USD.FX. This is
/// intended for manually recorded trades; filter the input down to the trades
/// whose USD proceeds/costs should be tracked. Txs in registered affiliates
/// are skipped.
#[derive(Parser, Debug)]
#[command(author, version, about, styles = acb::util::cli_style::CLI_STYLES)]
pub struct Args {
    /// One or more ACB transaction CSV files
    #[arg(required = true)]
    pub csv_files: Vec<PathBuf>,

    /// Output the input transactions along with the generated FX transactions,
    /// rather than only the FX transactions.
    #[arg(long)]
    pub merged: bool,

    /// Proceed even if the input already contains FX transactions (eg. USD.FX).
    /// By default this is an error, since it may double-count FX holdings.
    #[arg(long)]
    pub allow_existing_fx: bool,
}

fn main() -> Result<(), SError> {
    let args = Args::parse();

    let mut readers: Vec<DescribedReader> =
        args.csv_files.into_iter().map(DescribedReader::from_file_path).collect();

    run_fx_gen(
        &mut readers,
        &FxGenOptions {
            merged: args.merged,
            allow_existing_fx: args.allow_existing_fx,
        },
        &mut std::io::stdout(),
        &mut WriteHandle::stderr_write_handle(),
    )
}
