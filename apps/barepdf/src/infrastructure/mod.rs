mod document_saver;
pub(crate) mod pdf_runtime;
pub(crate) mod platform;
mod preferences_store;
mod print_worker;
mod tool_worker;
mod update;

pub(crate) use document_saver::save_annotations_with_secret_password;
pub(crate) use pdf_runtime::{
    CancellationToken, ConversionDpi, ConversionFormat, OutlineNode, PdfEngineHandle,
    PdfOperationStage,
};
#[cfg(test)]
pub(crate) use preferences_store::try_load_from_file;
pub(crate) use preferences_store::{
    default_config_path, load, persist_preferences_async, persist_preferences_sync,
    PreferencesLoadError,
};
pub(crate) use print_worker::{PrintEvent, PrintWorker};
pub(crate) use tool_worker::{
    ToolEvent, ToolJobKey, ToolOperation, ToolOutcome, ToolRequest, ToolWorker,
};
#[cfg(test)]
pub(crate) use update::UpdateFailure;
#[cfg(test)]
pub(crate) use update::AUTO_CHECK_INTERVAL_SECONDS;
pub(crate) use update::{
    check_not_rollback, start_worker as start_update_worker, UpdateCheckCanceller, UpdateCommand,
    UpdateEvent, UpdateWorker, VerifiedUpdate, CURRENT_VERSION,
};

/// Formats an error along with its `source()` chain without duplicating substrings.
pub(super) fn format_error_with_source(error: &(impl std::error::Error + ?Sized)) -> String {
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
