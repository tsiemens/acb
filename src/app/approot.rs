pub(crate) mod approot_common;
pub(crate) mod calc_approot;
#[cfg(not(target_arch = "wasm32"))]
mod holdings_approot;
#[cfg(not(target_arch = "wasm32"))]
mod json_approot;
mod summary_approot;

#[cfg(not(target_arch = "wasm32"))]
use crate::{
    app::{config::AcbConfig, outfmt::model::AcbWriter},
    fx::io::RateLoader,
    util::rw::{DescribedReader, WriteHandle},
    write_errln,
};
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;

// Re-exports for all callers
pub use crate::app::approot::approot_common::{
    AppRenderMode, Options, OutputFormat,
};
pub use crate::app::approot::calc_approot::{
    AppRenderResult, ByAffiliateCalcRenderVariants, CalcRenderOutput,
    CalcRenderVariant,
};
pub use crate::app::approot::summary_approot::{
    AppSummaryRenderByAffiliateVariants, AppSummaryRenderOutput,
    AppSummaryRenderVariant,
};
// Re-exports for wasm
#[cfg(not(target_arch = "wasm32"))]
pub use crate::app::approot::json_approot::{
    run_acb_app_to_json_report, run_acb_app_to_json_writer,
};
pub use crate::app::approot::summary_approot::{
    run_acb_app_summary_to_render_model, AppSummaryRenderResult,
};
// Re-exports for tests and wasm
pub use crate::app::approot::calc_approot::run_acb_app_to_writer;

/// This is the main entry point for running the app from the CLI
/// (BOTH regular calculation and summary mode).
#[cfg(not(target_arch = "wasm32"))]
pub async fn run_acb_app_to_console(
    csv_file_readers: Vec<DescribedReader>,
    options: Options,
    config: Option<&AcbConfig>,
    rate_loader: &mut RateLoader,
    mut err_printer: WriteHandle,
) -> Result<(), ()> {
    if let Some(summary_mode_latest_date) = options.summary_mode_latest_date {
        summary_approot::run_acb_app_summary_to_console(
            summary_mode_latest_date,
            csv_file_readers,
            options,
            config,
            rate_loader,
            err_printer,
        )
        .await
    } else if options.output_format == OutputFormat::Json {
        json_approot::run_acb_app_to_json_writer(
            WriteHandle::stdout_write_handle(),
            csv_file_readers,
            &options,
            config,
            rate_loader,
            err_printer,
        )
        .await
    } else {
        let use_csv =
            options.csv_output_dir.is_some() || options.csv_output_zip.is_some();
        let writer = make_console_writer(&options, &mut err_printer)?;

        if let Some(as_of) = options.holdings_as_of {
            return holdings_approot::run_acb_app_holdings_to_writer(
                writer,
                as_of,
                csv_file_readers,
                &options,
                config,
                rate_loader,
                err_printer,
            )
            .await
            .map(|_| ());
        }

        let app_render_mode = if use_csv {
            AppRenderMode::ByAffiliateIfMultiple
        } else {
            AppRenderMode::Default
        };

        calc_approot::run_acb_app_to_writer(
            writer,
            csv_file_readers,
            &options.csv_parse_options,
            config,
            options.affiliate_render_filter,
            options.render_full_dollar_values,
            options.render_total_costs,
            app_render_mode,
            options.security_render_filter.as_ref(),
            options.date_render_filter.as_ref(),
            rate_loader,
            err_printer,
        )
        .await
        .map(|_| ())
    }
}

/// Gets the writer for the CSV output dir or zip if set, or else a text writer
/// to stdout.
#[cfg(not(target_arch = "wasm32"))]
fn make_console_writer(
    options: &Options,
    err_printer: &mut WriteHandle,
) -> Result<Box<dyn AcbWriter>, ()> {
    if let Some(dir_path) = &options.csv_output_dir {
        match super::outfmt::csv::CsvWriter::new_to_output_dir(dir_path) {
            Ok(w) => Ok(Box::new(w)),
            Err(e) => {
                write_errln!(err_printer, "{e}");
                Err(())
            }
        }
    } else if let Some(zip_path) = &options.csv_output_zip {
        let zip_path = std::path::PathBuf::from(zip_path);
        Ok(Box::new(super::outfmt::csv::CsvZipWriter::new_to_file(
            zip_path,
        )))
    } else {
        match options.output_format {
            OutputFormat::Text => {
                Ok(Box::new(super::outfmt::text::TextWriter::new_with_color(
                    WriteHandle::stdout_write_handle(),
                    options.text_color,
                )))
            }
            OutputFormat::Csv => {
                Ok(Box::new(super::outfmt::csv::CsvStreamWriter::new(
                    WriteHandle::stdout_write_handle(),
                    err_printer.clone(),
                )))
            }
            OutputFormat::Json => {
                write_errln!(err_printer, "JSON output does not use an AcbWriter");
                Err(())
            }
        }
    }
}
