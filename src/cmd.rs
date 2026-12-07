use std::io::Write;
use std::{path::PathBuf, process::ExitCode};

use clap::{CommandFactory, FromArgMatches, Parser, ValueEnum};
use time::Date;

use crate::app::{run_acb_app_to_console, OutputFormat};
use crate::fx::io::{CsvRatesCache, JsonRemoteRateLoader, RateLoader};
use crate::portfolio::io::tx_csv::TxCsvParseOptions;
use crate::portfolio::AffiliateFilter;
use crate::util::date::{parse_dyn_date_format, parse_standard_date, DateRange};
use crate::util::http::standalone::StandaloneAppRequester;
use crate::{
    portfolio::csv_common::CsvCol,
    util::rw::{DescribedReader, WriteHandle},
    write_errln,
};

const ABOUT: &str = "Adjusted cost basis (ACB) calculation tool";

fn get_long_about() -> String {
    format!(
        "\
A cli tool which can be used to perform Adjusted cost basis (ACB)
calculations on RSU and stock transactions.

Stocks and transactions can be in other currencies, and conversion rates for
certain currencies* can be automatically downloaded or provided manually.

* Supported conversion rate pairs are:
- CAD/USD

Each CSV provided should contain a header with these column names:
{}
Non-essential columns like exchange rates and currency columns are optional.

Exchange rates are always provided to be multiplied with the given amount to produce
the equivalent value in the default (local) currency.",
        CsvCol::export_order_non_deprecated_cols().join(", ")
    )
}

#[derive(Parser, Debug)]
#[command(version = crate::app::ACB_APP_VERSION,
          styles = crate::util::cli_style::CLI_STYLES,
          about = ABOUT, long_about = get_long_about())]
pub struct Args {
    /// Transaction CSV files. All files are merged before calculating.
    ///
    /// Use "-" to read a CSV from stdin (at most once). It is parsed and
    /// merged the same way as a file, and is called "<stdin>" in errors.
    #[arg(required = true, value_name = "CSV_FILES")]
    csv_files: Vec<String>,

    /// Print verbose output
    #[arg(short, long, default_value_t = false)]
    pub verbose: bool,

    /// Only render trasnactions pertaining to this affiliate
    /// (e.g. "default"/"", "spouse"). Is case-insensitive.
    #[arg(long)]
    pub affiliate: Option<String>,

    /// Only render securities matching this regular expression.
    /// (--help for more)
    ///
    /// The pattern is case-sensitive and only needs to partially match the
    /// security (use ^ and $ to anchor it), the same as tx-export-convert.
    /// To match several securities, use alternation (e.g. 'ZEQT|VFV').
    ///
    /// This only filters output. ACB is still calculated using all
    /// transactions. Aggregate gains and total costs tables only include
    /// the matching securities.
    #[arg(long, alias = "symbol")]
    pub security: Option<regex::Regex>,

    /// Only render transactions settling on or after this date
    /// (YYYY-MM-DD format). (--help for more)
    ///
    /// This only filters output. ACB is still calculated using all
    /// transactions, so every rendered value is the same as without the filter.
    ///
    /// Each security's table starts with a display-only opening balance row
    /// (one per affiliate with a position), dated the day before this date.
    /// Securities with no transactions in the range are only shown if they
    /// have an opening balance.
    ///
    /// Dates are compared against the settlement date, which is also what
    /// determines the year of a capital gain. The aggregate gains table only
    /// includes gains in the range.
    #[arg(long, value_parser = parse_date_arg)]
    pub from_date: Option<Date>,

    /// Only render transactions settling on or before this date
    /// (YYYY-MM-DD format). See --from-date.
    #[arg(long, value_parser = parse_date_arg)]
    pub to_date: Option<Date>,

    /// Only render transactions settling in this year. Shorthand for
    /// --from-date YYYY-01-01 --to-date YYYY-12-31.
    #[arg(long, conflicts_with_all = ["from_date", "to_date"])]
    pub year: Option<i32>,

    /// Download exchange rates, even if they are cached
    #[arg(short, long, default_value_t = false)]
    pub force_download: bool,

    /// Format of how dates appear in the csv file.
    /// The default is "[year]-[month]-[day]".
    ///
    /// See https://time-rs.github.io/book/api/well-known-format-descriptions.html
    #[arg(long)]
    pub date_fmt: Option<String>,

    /// Do not warn about duplicate transaction rows. (--help for more)
    ///
    /// By default, a warning is printed for each set of rows (across all
    /// CSV files) which are identical in every column, including the memo.
    /// These usually come from loading overlapping broker exports, which
    /// would apply the same transactions more than once.
    ///
    /// Duplicates are still processed normally. To mark real identical
    /// transactions as distinct without this flag, give them different memos.
    #[arg(long, default_value_t = false)]
    pub no_dup_warnings: bool,

    /// Print all digits in output values
    #[arg(long, default_value_t = false)]
    pub print_full_values: bool,

    /// Generate a summary CSV for transactions before the provided date
    /// (YYYY-MM-DD format). (--help for more)
    ///
    /// Each affiliate's holdings are summarized as a single Balance row, which
    /// records its share balance and total ACB, dated at its latest summarized
    /// transaction.
    ///
    /// You should include all transactions made up to the
    /// present for an accurate summary.
    #[arg(long, conflicts_with_all = ["from_date", "to_date", "year"])]
    pub summarize_before: Option<String>,

    /// Summary will include transactions which represent annual capital gains/losses.
    ///
    /// Adds one SummaryGain row per year with capital gains/losses (dated Jan 1
    /// of that year), before each affiliate's Balance row. SummaryGain rows
    /// record a gain (or loss, if negative) without affecting shares or ACB.
    ///
    /// Only valid with --summarize-before.
    #[arg(long, default_value_t = false)]
    pub summarize_annual_gains: bool,

    /// Print the holdings as of the end of this date (YYYY-MM-DD, or "today"),
    /// instead of the transaction tables. (--help for more)
    ///
    /// Prints one row per security and affiliate with a non-zero share
    /// balance (or ACB), with its shares, total ACB, ACB per share, and the
    /// settlement date of its last transaction.
    ///
    /// Dates are compared against the settlement date. ACB is calculated
    /// using all transactions, so the values include adjustments (RoC,
    /// splits, superficial losses, etc.) up to the date. Errors in
    /// transactions after the date are ignored.
    ///
    /// ACB is not tracked for registered affiliates, so it is shown as N/A.
    ///
    /// Respects --affiliate, --security, and --print-full-values.
    /// With -d or -z, writes a single holdings.csv.
    #[arg(long, value_name = "DATE", value_parser = parse_date_or_today_arg,
          conflicts_with_all = ["from_date", "to_date", "year", "summarize_before",
                                "total_costs"])]
    pub holdings_as_of: Option<Date>,

    /// Print total costs across all securities (default, non-registered affiliate only)
    #[arg(long, default_value_t = false)]
    pub total_costs: bool,

    /// Write output as CSV files into the specified directory.
    /// (--help for the file layout)
    ///
    /// If the transactions contain only one affiliate (registered and
    /// non-registered variants of an affiliate count as one), files are
    /// written directly into DIR:
    ///
    ///   DIR/<SECURITY>.csv          one per security
    ///   DIR/aggregate-gains.csv
    ///   DIR/total-costs.csv         only with --total-costs
    ///   DIR/yearly-max-costs.csv    only with --total-costs
    ///
    /// If there are multiple affiliates, files are split into subdirectories:
    ///
    ///   DIR/combined/<SECURITY>.csv           all affiliates
    ///   DIR/combined/aggregate-gains.csv
    ///   DIR/combined/total-costs.csv          only with --total-costs
    ///   DIR/combined/yearly-max-costs.csv     only with --total-costs
    ///   DIR/<affiliate>/<SECURITY>.csv        securities the affiliate has
    ///   DIR/<affiliate>/aggregate-gains.csv
    ///
    /// <affiliate> is the lowercased affiliate name, without the registered
    /// suffix (e.g. "default", "spouse"). The registered and non-registered
    /// variants of an affiliate share one directory.
    ///
    /// --affiliate only limits which <affiliate>/ directories are written.
    /// combined/ is still written, and still includes all affiliates.
    /// --security and the date filters apply to every file.
    ///
    /// With --holdings-as-of, only DIR/holdings.csv is written.
    ///
    /// With --verbose, the path of each written file is printed to stderr.
    /// Not used with --summarize-before, which always prints to stdout.
    #[arg(short = 'd', long, value_name = "DIR", verbatim_doc_comment)]
    pub csv_output_dir: Option<String>,

    /// Write output as a zip file containing CSV files.
    /// (--help for the file layout)
    ///
    /// The paths inside the zip are the same as the paths inside DIR for
    /// --csv-output-dir (see its --help).
    #[arg(short = 'z', long, value_name = "ZIP_FILE")]
    pub csv_output_zip: Option<String>,

    /// Output format for stdout. (--help for more)
    ///
    /// "text" prints console tables.
    ///
    /// "csv" prints the same tables as a single CSV stream. Each table starts
    /// with a one-cell title record and any "[!] <error>" records, followed
    /// by its header, rows, footer and notes, and ends with a blank line.
    /// Cells are the same as in the -d/-z files, and --print-full-values
    /// applies. The "[!] There are errors..." summary goes to stderr.
    ///
    /// "json" prints a single JSON document, for scripts and tools. JSON
    /// values are always at full precision (--print-full-values is ignored),
    /// and decimals are strings. JSON field reference: acb --help-json
    ///
    /// Example: acb --format json x.csv | jq '.aggregate_gains.by_year'
    ///
    /// Only applies to stdout, so cannot be used with -d/-z, which always
    /// write CSV files. With --summarize-before (which always prints CSV),
    /// "json" is not supported, and "csv" makes no difference.
    #[arg(long, value_enum, value_name = "FORMAT", default_value_t = FormatArg::Text)]
    pub format: FormatArg,

    /// Print the reference for the --format json output, and exit.
    #[arg(long, exclusive = true)]
    pub help_json: bool,

    /// When to colour the output tables.
    ///
    /// "auto" colours only when stdout is a terminal, and respects the
    /// NO_COLOR, CLICOLOR and CLICOLOR_FORCE environment variables.
    /// CSV output (--format csv, -d/-z, --summarize-before) is never
    /// coloured.
    #[arg(long, value_enum, value_name = "WHEN", default_value_t = ColorWhen::Auto)]
    pub color: ColorWhen,

    /// Path to acb-config.json. Defaults to the platform config dir.
    ///
    ///   Linux:   ~/.config/acb/acb-config.json
    ///   macOS:   ~/Library/Application Support/acb/acb-config.json
    ///   Windows: %APPDATA%\acb\acb-config.json
    #[arg(long, verbatim_doc_comment)]
    pub config: Option<PathBuf>,
}

/// The reference for the JSON output (--help-json).
pub const JSON_OUTPUT_DOC: &str = include_str!("../docs/json-output.md");

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatArg {
    Text,
    Csv,
    Json,
}

impl From<FormatArg> for OutputFormat {
    fn from(f: FormatArg) -> Self {
        match f {
            FormatArg::Text => OutputFormat::Text,
            FormatArg::Csv => OutputFormat::Csv,
            FormatArg::Json => OutputFormat::Json,
        }
    }
}

/// Checks combinations of --format with other args, which clap can't express
/// (since they depend on the value of --format).
fn validate_format_args(args: &Args) -> Result<(), String> {
    if args.format != FormatArg::Text
        && (args.csv_output_dir.is_some() || args.csv_output_zip.is_some())
    {
        return Err(
            "--format only applies to stdout; -d/-z always write CSV files"
                .to_string(),
        );
    }
    if args.format == FormatArg::Json && args.summarize_before.is_some() {
        return Err(
            "--format json is not supported with --summarize-before".to_string()
        );
    }
    Ok(())
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorWhen {
    Auto,
    Always,
    Never,
}

/// Whether text written to stdout should be coloured.
fn stdout_color_enabled(when: ColorWhen) -> bool {
    match when {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => {
            // Handles TTY detection, NO_COLOR, CLICOLOR(_FORCE) and TERM=dumb.
            anstream::AutoStream::choice(&std::io::stdout())
                != anstream::ColorChoice::Never
        }
    }
}

/// Finds the value of --color in the raw command line args, before clap
/// parses them. This is needed so that --help and usage errors (which clap
/// prints during parsing) respect it too.
/// Invalid values are ignored here, and are reported by clap when parsing.
fn color_when_from_raw_args<S: AsRef<std::ffi::OsStr>>(
    raw_args: &[S],
) -> Option<ColorWhen> {
    let mut when = None;
    let mut iter = raw_args.iter().skip(1).map(|a| a.as_ref().to_str());
    while let Some(arg) = iter.next() {
        let value = match arg {
            Some("--") => break,
            Some("--color") => iter.next().flatten(),
            Some(a) => a.strip_prefix("--color="),
            None => None,
        };
        if let Some(v) = value {
            when = ColorWhen::from_str(v, false).ok().or(when);
        }
    }
    when
}

/// Parses the command line args, with clap's own output (--help, errors)
/// coloured according to --color.
fn parse_args() -> Args {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let clap_color = match color_when_from_raw_args(&raw_args) {
        Some(ColorWhen::Always) => clap::ColorChoice::Always,
        Some(ColorWhen::Never) => clap::ColorChoice::Never,
        Some(ColorWhen::Auto) | None => clap::ColorChoice::Auto,
    };
    let mut cmd = Args::command().color(clap_color);
    let parsed = cmd
        .try_get_matches_from_mut(raw_args)
        .and_then(|mut m| Args::from_arg_matches_mut(&mut m));
    match parsed {
        Ok(args) => args,
        // format() applies the command's colour settings to the error.
        Err(e) => e.format(&mut cmd).exit(),
    }
}

fn parse_date_arg(s: &str) -> Result<Date, String> {
    parse_standard_date(s).map_err(|e| e.to_string())
}

fn parse_date_or_today_arg(s: &str) -> Result<Date, String> {
    if s.eq_ignore_ascii_case("today") {
        return Ok(crate::util::date::today_local());
    }
    parse_date_arg(s)
}

const STDIN_CSV_ARG: &str = "-";
const STDIN_CSV_DESC: &str = "<stdin>";

/// Creates a reader for each CSV file argument. A "-" argument reads a CSV
/// from stdin (via read_stdin), and may only appear once.
fn csv_readers_from_args(
    csv_files: &[String],
    read_stdin: impl FnOnce() -> std::io::Result<String>,
) -> Result<Vec<DescribedReader>, String> {
    if csv_files.iter().filter(|f| *f == STDIN_CSV_ARG).count() > 1 {
        return Err(format!(
            "\"{STDIN_CSV_ARG}\" (stdin) may only be given once"
        ));
    }

    let mut read_stdin = Some(read_stdin);
    let mut csv_readers = Vec::<DescribedReader>::with_capacity(csv_files.len());
    for csv_name in csv_files {
        let reader = if csv_name == STDIN_CSV_ARG {
            let read_stdin = read_stdin.take().unwrap();
            let data = read_stdin()
                .map_err(|e| format!("Failed to read {STDIN_CSV_DESC}: {e}"))?;
            DescribedReader::from_string(STDIN_CSV_DESC.to_string(), data)
        } else {
            DescribedReader::from_file_path(PathBuf::from(csv_name))
        };
        csv_readers.push(reader);
    }
    Ok(csv_readers)
}

/// Gets the date render filter from --from-date, --to-date, and --year
fn get_date_render_filter(args: &Args) -> Result<Option<DateRange>, String> {
    if let Some(year) = args.year {
        if Date::from_calendar_date(year, time::Month::January, 1).is_err() {
            return Err(format!("Invalid --year {year}"));
        }
        return Ok(Some(DateRange::for_year(year)));
    }
    if args.from_date.is_none() && args.to_date.is_none() {
        return Ok(None);
    }
    let start = args.from_date.unwrap_or(Date::MIN);
    let end = args.to_date.unwrap_or(Date::MAX);
    if start > end {
        return Err(format!("--from-date ({start}) is after --to-date ({end})"));
    }
    Ok(Some(DateRange::new(start, end)))
}

pub fn command_main() -> Result<(), ExitCode> {
    crate::tracing::setup_tracing();

    let args = parse_args();

    if args.help_json {
        print!("{JSON_OUTPUT_DOC}");
        return Ok(());
    }

    if let Err(e) = validate_format_args(&args) {
        Args::command().error(clap::error::ErrorKind::ArgumentConflict, e).exit();
    }

    if args.verbose {
        crate::log::set_verbose(true);
    }

    let mut err_printer = WriteHandle::stderr_write_handle();

    let date_render_filter = match get_date_render_filter(&args) {
        Ok(f) => f,
        Err(e) => {
            write_errln!(err_printer, "Error: {e}");
            return Err(ExitCode::FAILURE);
        }
    };

    let csv_readers = match csv_readers_from_args(&args.csv_files, || {
        std::io::read_to_string(std::io::stdin())
    }) {
        Ok(r) => r,
        Err(e) => {
            write_errln!(err_printer, "Error: {e}");
            return Err(ExitCode::FAILURE);
        }
    };

    let csv_parse_options = TxCsvParseOptions {
        date_format: match args.date_fmt {
            Some(fmt) => match parse_dyn_date_format(fmt.as_str()) {
                Ok(f) => Some(f),
                Err(e) => {
                    write_errln!(err_printer, "Error parsing --date-fmt: {e}");
                    return Err(ExitCode::FAILURE);
                }
            },
            None => None,
        },
        warn_duplicate_txs: !args.no_dup_warnings,
    };

    let mut options = crate::app::Options {
        affiliate_render_filter: args.affiliate.map(|f| AffiliateFilter::new(&f)),
        security_render_filter: args.security,
        date_render_filter,
        render_full_dollar_values: args.print_full_values,
        summary_mode_latest_date: None, // set below
        holdings_as_of: args.holdings_as_of,
        split_annual_summary_gains: args.summarize_annual_gains,
        render_total_costs: args.total_costs,
        csv_output_dir: args.csv_output_dir,
        csv_output_zip: args.csv_output_zip,
        csv_parse_options: csv_parse_options,
        text_color: args.format == FormatArg::Text
            && stdout_color_enabled(args.color),
        output_format: args.format.into(),
    };

    if let Some(sum_before_date_str) = args.summarize_before {
        options.summary_mode_latest_date =
            match parse_standard_date(&sum_before_date_str) {
                Ok(d) => Some(d),
                Err(e) => {
                    write_errln!(err_printer, "Error: {e}");
                    return Err(ExitCode::FAILURE);
                }
            };
    }

    let config_path =
        args.config.or_else(|| crate::app::config::default_config_path());
    let config = match config_path {
        Some(ref p) => crate::app::config::load_config(p).map_err(|e| {
            write_errln!(err_printer, "{e}");
            ExitCode::FAILURE
        })?,
        None => None,
    };

    let home_dir = match crate::util::os::home_dir_path() {
        Ok(d) => d,
        Err(e) => {
            write_errln!(
                err_printer,
                "Unable to determine user home directory: {e}"
            );
            return Err(ExitCode::FAILURE);
        }
    };

    let mut rate_loader = RateLoader::new(
        args.force_download,
        Box::new(CsvRatesCache::new(home_dir, err_printer.clone())),
        JsonRemoteRateLoader::new_boxed(StandaloneAppRequester::new_boxed()),
        err_printer.clone(),
    );

    async_std::task::block_on(run_acb_app_to_console(
        csv_readers,
        options,
        config.as_ref(),
        &mut rate_loader,
        err_printer,
    ))
    .map_err(|_| ExitCode::FAILURE)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{
        color_when_from_raw_args, csv_readers_from_args, validate_format_args, Args,
        ColorWhen,
    };
    use crate::util::rw::DescribedReader;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn descs(readers: &[DescribedReader]) -> Vec<&str> {
        readers.iter().map(|r| r.desc()).collect()
    }

    #[test]
    fn test_csv_readers_from_args() {
        let no_stdin = || -> std::io::Result<String> { panic!("stdin read") };

        // Files only. Stdin is never read.
        let readers =
            csv_readers_from_args(&args(&["a.csv", "b.csv"]), no_stdin).unwrap();
        assert_eq!(descs(&readers), vec!["a.csv", "b.csv"]);

        // Stdin mixed with files, order preserved.
        let readers = csv_readers_from_args(&args(&["a.csv", "-", "b.csv"]), || {
            Ok("stdin data".to_string())
        })
        .unwrap();
        assert_eq!(descs(&readers), vec!["a.csv", "<stdin>", "b.csv"]);
        match &readers[1] {
            DescribedReader::String((_, data)) => assert_eq!(data, "stdin data"),
            _ => panic!("Expected string reader"),
        }

        // Stdin more than once
        let err = csv_readers_from_args(&args(&["-", "a.csv", "-"]), no_stdin)
            .unwrap_err();
        assert_eq!(err, "\"-\" (stdin) may only be given once");

        // Stdin read failure
        let err = csv_readers_from_args(&args(&["-"]), || {
            Err(std::io::Error::other("boom"))
        })
        .unwrap_err();
        assert_eq!(err, "Failed to read <stdin>: boom");
    }

    #[test]
    fn test_color_when_from_raw_args() {
        let f = |a: &[&str]| color_when_from_raw_args(&args(a));
        assert_eq!(f(&["acb", "x.csv"]), None);
        assert_eq!(
            f(&["acb", "--color", "never", "--help"]),
            Some(ColorWhen::Never)
        );
        assert_eq!(
            f(&["acb", "--help", "--color=always"]),
            Some(ColorWhen::Always)
        );
        assert_eq!(
            f(&["acb", "--color=never", "--color", "auto"]),
            Some(ColorWhen::Auto)
        );
        // Invalid values are left for clap to report
        assert_eq!(f(&["acb", "--color", "bogus"]), None);
        assert_eq!(f(&["acb", "--color"]), None);
        // After "--", args are positional
        assert_eq!(f(&["acb", "--", "--color=always"]), None);
    }

    fn validate_format(a: &[&str]) -> Result<(), String> {
        let args = Args::try_parse_from(a).map_err(|e| e.to_string())?;
        validate_format_args(&args)
    }

    #[test]
    fn test_validate_format_args() {
        assert_eq!(validate_format(&["acb", "x.csv"]), Ok(()));
        assert_eq!(
            validate_format(&["acb", "--format", "csv", "x.csv"]),
            Ok(())
        );
        assert_eq!(
            validate_format(&["acb", "--format=text", "-d", "o", "x.csv"]),
            Ok(())
        );
        let dz_err = Err(
            "--format only applies to stdout; -d/-z always write CSV files"
                .to_string(),
        );
        assert_eq!(
            validate_format(&["acb", "--format", "csv", "-d", "o", "x.csv"]),
            dz_err
        );
        assert_eq!(
            validate_format(&["acb", "--format", "csv", "-z", "o.zip", "x.csv"]),
            dz_err
        );
        // Summary output is already CSV
        assert_eq!(
            validate_format(&[
                "acb",
                "--format",
                "csv",
                "--summarize-before",
                "2020-01-01",
                "x.csv"
            ]),
            Ok(())
        );
        assert_eq!(
            validate_format(&[
                "acb",
                "--format",
                "json",
                "--summarize-before",
                "2020-01-01",
                "x.csv"
            ]),
            Err("--format json is not supported with --summarize-before".to_string())
        );
        assert_eq!(
            validate_format(&[
                "acb",
                "--format",
                "json",
                "--holdings-as-of",
                "today",
                "x.csv"
            ]),
            Ok(())
        );
        assert_eq!(
            validate_format(&["acb", "--format", "json", "-d", "o", "x.csv"]),
            dz_err
        );
        // --help-json needs no CSV files, but must be alone
        assert_eq!(validate_format(&["acb", "--help-json"]), Ok(()));
        assert!(validate_format(&["acb", "--help-json", "x.csv"]).is_err());
        // Not a valid format
        assert!(validate_format(&["acb", "--format", "xml", "x.csv"]).is_err());
    }
}
