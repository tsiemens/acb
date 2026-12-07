use std::io::Write;

use crate::{
    app::{
        approot::{
            approot_common::{Error, Options},
            calc_approot::{
                apply_affiliate_render_filter, run_acb_app_to_filtered_delta_models,
            },
            holdings_approot::run_acb_app_to_holdings_model,
        },
        config::AcbConfig,
        outfmt::json::{
            build_fatal_error_report, build_holdings_report,
            build_transactions_report, duplicate_tx_warnings, json_filters,
            write_report, Report,
        },
    },
    fx::io::RateLoader,
    util::rw::{DescribedReader, WriteHandle},
    write_errln,
};

/// Builds the JSON report. This is the "holdings" report if
/// options.holdings_as_of is set, or else the "transactions" report.
pub async fn run_acb_app_to_json_report(
    csv_file_readers: Vec<DescribedReader>,
    options: &Options,
    config: Option<&AcbConfig>,
    rate_loader: &mut RateLoader,
    err_printer: WriteHandle,
) -> Result<Report, Error> {
    if let Some(as_of) = options.holdings_as_of {
        let (holdings, duplicate_txs) = run_acb_app_to_holdings_model(
            as_of,
            csv_file_readers,
            options,
            config,
            rate_loader,
            err_printer,
        )
        .await?;
        let mut report =
            build_holdings_report(&holdings, as_of, json_filters(options));
        report.warnings = duplicate_tx_warnings(&duplicate_txs);
        return Ok(report);
    }

    let models = run_acb_app_to_filtered_delta_models(
        csv_file_readers,
        &options.csv_parse_options,
        config,
        options.security_render_filter.as_ref(),
        options.date_render_filter.as_ref(),
        rate_loader,
        err_printer,
    )
    .await?;
    let deltas_by_sec = apply_affiliate_render_filter(
        models.deltas_by_sec,
        options.affiliate_render_filter.as_ref(),
    );
    let mut report = build_transactions_report(
        &deltas_by_sec,
        json_filters(options),
        options.date_render_filter.as_ref(),
        options.render_total_costs,
    );
    report.warnings = duplicate_tx_warnings(&models.duplicate_txs);
    Ok(report)
}

/// Writes the JSON report to `out`.
///
/// If processing fails entirely, a valid document is still written, with a
/// single global error (which is also written to err_printer).
///
/// Returned Err is for exit code determination only, and follows the
/// text output: errors in individual securities do not cause an Err, except
/// in the holdings report.
pub async fn run_acb_app_to_json_writer(
    mut out: WriteHandle,
    csv_file_readers: Vec<DescribedReader>,
    options: &Options,
    config: Option<&AcbConfig>,
    rate_loader: &mut RateLoader,
    mut err_printer: WriteHandle,
) -> Result<(), ()> {
    let res = run_acb_app_to_json_report(
        csv_file_readers,
        options,
        config,
        rate_loader,
        err_printer.clone(),
    )
    .await;

    let (report, failed) = match res {
        Ok(report) => {
            // Same as the text output's exit code
            let failed =
                options.holdings_as_of.is_some() && !report.errors.is_empty();
            (report, failed)
        }
        Err(e) => {
            write_errln!(err_printer, "{e}");
            let report = build_fatal_error_report(
                options.holdings_as_of,
                json_filters(options),
                &e,
            );
            (report, true)
        }
    };

    if let Err(e) = write_report(&report, &mut out) {
        write_errln!(err_printer, "Writing JSON: {e}");
        return Err(());
    }
    if failed {
        Err(())
    } else {
        Ok(())
    }
}
