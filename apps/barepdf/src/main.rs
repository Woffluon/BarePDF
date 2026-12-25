#![cfg_attr(not(test), windows_subsystem = "windows")]
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    let _ = barepdf_platform_windows::enable_safe_dll_search_order();
    barepdf::run_entry()
}
