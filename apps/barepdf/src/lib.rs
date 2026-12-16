#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod app_error;
pub mod application;
mod cli;
mod diagnostics;
mod infrastructure;
mod presentation;
mod smoke_test;

pub use app_error::AppError;

/// Runs the `BarePDF` CLI/GUI entry point and returns an [`AppError`] on failure.
///
/// # Errors
///
/// Returns [`AppError`] for invalid CLI arguments, PDF/conversion errors, preferences errors,
/// or Slint platform initialization failures.
pub fn run_cli() -> Result<(), AppError> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if smoke_test::has_smoke_test_flag(&args) {
        if let Err(error) = smoke_test::run() {
            eprintln!("BarePDF smoke test failed: {error}");
            return Err(error);
        }
        return Ok(());
    }

    diagnostics::init();
    if cli::should_handle_args(&args) {
        return cli::run_from_args(&args);
    }

    presentation::run()
}

/// Process entry wrapper that prints errors to stderr and maps them to standard exit codes.
pub fn run_entry() -> std::process::ExitCode {
    match run_cli() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("barepdf: {error}");
            error.exit_code()
        }
    }
}
