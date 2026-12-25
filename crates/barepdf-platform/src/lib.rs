#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod clipboard;
pub mod dialogs;
mod error;
pub mod printing;
mod url;
pub mod watcher;

pub use clipboard::ClipboardProvider;
pub use dialogs::FileDialogProvider;
pub use error::PlatformError;
pub use url::validate_external_url;
pub use watcher::{DocumentFileWatcher, FileChangeEvent, DEFAULT_DEBOUNCE_DURATION};
