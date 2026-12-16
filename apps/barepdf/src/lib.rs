#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod app_error;
pub mod application;
mod diagnostics;
mod infrastructure;
mod presentation;
mod smoke_test;

pub use app_error::AppError;

/// Runs the `BarePDF` desktop entry point and returns an [`AppError`] on failure.
///
/// # Errors
///
/// Returns [`AppError`] for smoke test failures, preferences errors,
/// or Slint platform initialization failures.
pub fn run() -> Result<(), AppError> {
    if smoke_test::has_smoke_test_flag(std::env::args_os().skip(1)) {
        if let Err(error) = smoke_test::run() {
            eprintln!("BarePDF smoke test failed: {error}");
            return Err(error);
        }
        return Ok(());
    }

    diagnostics::init();
    presentation::run()
}
