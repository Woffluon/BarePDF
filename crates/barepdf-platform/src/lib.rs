#![forbid(unsafe_code)]

mod error;
pub mod printing;
mod url;
pub mod watcher;

pub use error::PlatformError;
pub use url::validate_external_url;
pub use watcher::{
    DocumentFileWatcher, FileChangeEvent, FileChangeWatcher, FileWatcher, DEFAULT_DEBOUNCE_DURATION,
};
