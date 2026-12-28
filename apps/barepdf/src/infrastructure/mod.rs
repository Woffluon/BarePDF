mod document_saver;
pub(crate) mod pdf_runtime;
pub(crate) mod platform;
mod preferences_store;
mod print_worker;
mod tool_worker;
mod update;

pub(crate) use document_saver::save_annotations_with_secret_password;
#[cfg(test)]
pub(crate) use pdf_runtime::CancellationToken;
pub(crate) use pdf_runtime::{
    ConversionDpi, ConversionFormat, OutlineNode, PdfEngineHandle, PdfOperationStage,
};
#[cfg(test)]
pub(crate) use preferences_store::try_load_from_file;
pub(crate) use preferences_store::{
    default_config_path, flush_preferences, load, persist_preferences_async,
    persist_preferences_sync, PreferencesLoadError,
};
pub(crate) use print_worker::{PrintEvent, PrintWorker};
pub(crate) use tool_worker::{LazyToolWorker, ToolEvent, ToolJobKey, ToolOperation, ToolOutcome};
#[cfg(test)]
pub(crate) use tool_worker::{ToolRequest, ToolWorker};
pub(crate) use update::{
    check_not_rollback, start_worker as start_update_worker, UpdateCheckCanceller, UpdateCommand,
    UpdateEvent, UpdateWorker, CURRENT_VERSION,
};
#[cfg(test)]
pub(crate) use update::{UpdateFailure, VerifiedUpdate, AUTO_CHECK_INTERVAL_SECONDS};

/// Formats an error along with its `source()` chain without duplicating substrings.
pub(crate) fn format_error_with_source(error: &(impl std::error::Error + ?Sized)) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_str = cause.to_string();
        if !message.contains(&cause_str) {
            message.push_str(": ");
            message.push_str(&cause_str);
        }
        source = cause.source();
    }
    message
}
