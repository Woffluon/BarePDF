#![cfg_attr(not(test), windows_subsystem = "windows")]
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    if !barepdf_platform_windows::enable_safe_dll_search_order() {
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            b"barepdf: warning: failed to restrict Windows DLL search order\n",
        );
    }
    barepdf::run_entry()
}
