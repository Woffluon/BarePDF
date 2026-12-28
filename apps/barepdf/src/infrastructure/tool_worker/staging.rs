use super::super::format_error_with_source;
use super::operations::ToolFailure;
use std::path::{Path, PathBuf};

pub(super) fn parent_directory(path: &Path) -> &Path {
    path.parent().unwrap_or_else(|| Path::new("."))
}

pub(super) fn persist_file(
    staged: tempfile::NamedTempFile,
    output: &Path,
) -> Result<(), ToolFailure> {
    staged
        .persist_noclobber(output)
        .map(|_| ())
        .map_err(|error| ToolFailure::Failed(format_error_with_source(&error.error)))
}

fn rollback_moved_entries(moved: Vec<(PathBuf, PathBuf)>, candidate: &Path) {
    for (dst, src) in moved.into_iter().rev() {
        if let Err(error) = std::fs::rename(&dst, &src) {
            tracing::warn!(
                error = %crate::diagnostics::redact_sensitive_info(&error.to_string()),
                "Failed to roll back moved split file"
            );
        }
    }
    if let Err(error) = std::fs::remove_dir(candidate) {
        tracing::warn!(
            error = %crate::diagnostics::redact_sensitive_info(&error.to_string()),
            "Failed to remove split output directory during rollback"
        );
    }
}

pub(super) fn move_staging_to_unique_dir(
    staging: tempfile::TempDir,
    parent: &Path,
    base_name: &str,
) -> Result<PathBuf, ToolFailure> {
    for suffix in 1..=10_000_u32 {
        let name = if suffix == 1 {
            format!("{base_name}_pages")
        } else {
            format!("{base_name}_pages_{suffix}")
        };
        let candidate = parent.join(name);
        // Atomically claim the destination directory name so neither empty nor
        // non-empty existing directories can be overwritten.
        match std::fs::create_dir(&candidate) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ToolFailure::Failed(format_error_with_source(&error))),
        }
        let entries = match std::fs::read_dir(staging.path()) {
            Ok(entries) => entries,
            Err(error) => {
                if let Err(rm_err) = std::fs::remove_dir(&candidate) {
                    tracing::warn!(
                        error = %crate::diagnostics::redact_sensitive_info(&rm_err.to_string()),
                        "Failed to remove empty split output directory after read_dir failure"
                    );
                }
                return Err(ToolFailure::Failed(format_error_with_source(&error)));
            }
        };
        let mut moved = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    rollback_moved_entries(moved, &candidate);
                    return Err(ToolFailure::Failed(format_error_with_source(&error)));
                }
            };
            let src = entry.path();
            let dst = candidate.join(entry.file_name());
            if let Err(error) = std::fs::rename(&src, &dst) {
                rollback_moved_entries(moved, &candidate);
                return Err(ToolFailure::Failed(format_error_with_source(&error)));
            }
            moved.push((dst, src));
        }
        if let Err(error) = staging.close() {
            tracing::warn!(
                error = %crate::diagnostics::redact_sensitive_info(&error.to_string()),
                "Failed to remove split staging directory"
            );
        }
        return Ok(candidate);
    }
    Err(ToolFailure::Failed(
        "could not allocate a unique split output directory".into(),
    ))
}
