#![cfg_attr(not(test), windows_subsystem = "windows")]
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    barepdf::run().map_err(Into::into)
}
