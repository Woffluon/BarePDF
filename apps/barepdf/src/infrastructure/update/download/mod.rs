mod stream;
mod verify;

#[cfg(test)]
mod tests;

use self::stream::{create_unique_partial, download_to_partial};
use self::verify::finalize_partial_download_with;
use super::manifest::{validate_installer_url, VerifiedUpdate};
use super::transport::check_cancelled;
use super::UpdateFailure;
#[cfg(windows)]
use std::fs;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use ureq::Agent;

pub(super) use self::verify::verify_download;

const INSTALLER_FILE_PREFIX: &str = "BarePDF-Setup-x64-v";
const INSTALLER_FILE_SUFFIX: &str = ".exe";

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

fn update_directory() -> Result<PathBuf, UpdateFailure> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .ok_or(UpdateFailure::Rejected("LOCALAPPDATA is unavailable"))?;
    Ok(PathBuf::from(local_app_data)
        .join("BarePDF")
        .join("Updates"))
}

#[cfg(windows)]
fn check_windows_update_dir_component(
    candidate: &Path,
    allow_missing: bool,
) -> Result<(), UpdateFailure> {
    match fs::symlink_metadata(candidate) {
        Ok(metadata) => {
            if !metadata.is_dir()
                || (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(UpdateFailure::Rejected(
                    "Update directory must not be a reparse point or symlink",
                ));
            }
            Ok(())
        }
        Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(UpdateFailure::Io {
            operation: "Could not inspect update directory",
            source,
        }),
    }
}

fn create_update_directory(directory: &Path) -> Result<(), UpdateFailure> {
    #[cfg(windows)]
    {
        for candidate in [directory.parent(), Some(directory)]
            .into_iter()
            .flatten()
            .filter(|path| !path.as_os_str().is_empty())
        {
            check_windows_update_dir_component(candidate, true)?;
        }
        fs::create_dir_all(directory).map_err(|source| UpdateFailure::Io {
            operation: "Could not create update directory",
            source,
        })?;
        for candidate in [directory.parent(), Some(directory)]
            .into_iter()
            .flatten()
            .filter(|path| !path.as_os_str().is_empty())
        {
            check_windows_update_dir_component(candidate, false)?;
        }
    }
    Ok(())
}

pub(super) fn safe_file_label(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("installer")
}

fn is_matching_installer_name(name: &str) -> bool {
    name.strip_prefix(INSTALLER_FILE_PREFIX)
        .and_then(|rest| rest.strip_suffix(INSTALLER_FILE_SUFFIX))
        .is_some_and(|version| !version.is_empty())
}

fn is_same_file_name(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        a.eq_ignore_ascii_case(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn is_regular_non_reparse_file(path: &Path) -> std::io::Result<bool> {
    let metadata = std::fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        Ok(metadata.is_file()
            && !metadata.file_type().is_symlink()
            && (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0)
    }
    #[cfg(not(windows))]
    {
        Ok(metadata.is_file() && !metadata.file_type().is_symlink())
    }
}

/// Removes stale `BarePDF-Setup-x64-v*.exe` installers from `directory`, preserving `keep_path`.
///
/// Only regular, non-reparse files matching the installer naming pattern are deleted.
/// Errors are logged as warnings and never fail the completed update.
pub(super) fn cleanup_old_installers(directory: &Path, keep_path: &Path) -> (usize, usize) {
    let keep_name = keep_path.file_name().and_then(|name| name.to_str());
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(source) => {
            tracing::warn!(
                event = "update_old_installer_cleanup_failed",
                reason = %crate::diagnostics::redact_sensitive_info(&source.to_string()),
                "Could not read update directory for stale installer cleanup"
            );
            return (0, 0);
        }
    };

    let mut removed = 0_usize;
    let mut skipped = 0_usize;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(source) => {
                skipped += 1;
                tracing::warn!(
                    event = "update_old_installer_cleanup_failed",
                    reason = %crate::diagnostics::redact_sensitive_info(&source.to_string()),
                    "Could not inspect entry during stale installer cleanup"
                );
                continue;
            }
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !is_matching_installer_name(name) {
            continue;
        }
        if keep_name.is_some_and(|keep| is_same_file_name(name, keep)) {
            continue;
        }
        match is_regular_non_reparse_file(&path) {
            Ok(true) => {}
            Ok(false) => {
                skipped += 1;
                continue;
            }
            Err(source) => {
                skipped += 1;
                tracing::warn!(
                    event = "update_old_installer_cleanup_failed",
                    file = name,
                    reason = %crate::diagnostics::redact_sensitive_info(&source.to_string()),
                    "Could not inspect stale installer candidate"
                );
                continue;
            }
        }
        match std::fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(source) => {
                skipped += 1;
                tracing::warn!(
                    event = "update_old_installer_cleanup_failed",
                    file = name,
                    os_error = ?source.raw_os_error(),
                    "Could not remove stale update installer"
                );
            }
        }
    }

    if removed > 0 || skipped > 0 {
        tracing::info!(
            event = "update_old_installers_cleaned",
            removed,
            skipped,
            "Finished stale update installer cleanup"
        );
    }
    (removed, skipped)
}

fn sha256_hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub(super) fn download_update<F>(
    agent: &Agent,
    update: &VerifiedUpdate,
    cancelled: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, UpdateFailure>
where
    F: FnMut(u64, u64, bool),
{
    crate::diagnostics::ensure_update_logging();
    tracing::info!(
        event = "update_download_started",
        version = %update.version(),
        expected_bytes = update.installer_size(),
        "Starting update installer download"
    );
    on_progress(0, update.installer_size(), false);
    let result = download_update_inner(agent, update, cancelled, &mut on_progress);
    match &result {
        Ok(path) => {
            tracing::info!(
                event = "update_download_completed",
                version = %update.version(),
                file = safe_file_label(path),
                "Update installer download and verification completed"
            );
        }
        Err(UpdateFailure::Cancelled) => {
            tracing::warn!(
                event = "update_download_cancelled",
                version = %update.version(),
                "Update installer download cancelled"
            );
        }
        Err(error) => {
            let reason = crate::diagnostics::redact_sensitive_info(&error.to_string());
            tracing::warn!(
                event = "update_download_failed",
                version = %update.version(),
                reason = %reason,
                "Update installer download failed"
            );
        }
    }
    result
}

fn download_update_inner<F>(
    agent: &Agent,
    update: &VerifiedUpdate,
    cancelled: &AtomicBool,
    on_progress: &mut F,
) -> Result<PathBuf, UpdateFailure>
where
    F: FnMut(u64, u64, bool),
{
    validate_installer_url(update.installer_url(), update.version())?;
    let directory = update_directory()?;
    create_update_directory(&directory)?;
    let final_path = directory.join(format!("BarePDF-Setup-x64-v{}.exe", update.version()));
    let mut partial = create_unique_partial(&directory, update.version())?;
    download_to_partial(agent, update, partial.as_file_mut(), cancelled, on_progress)?;
    check_cancelled(cancelled)?;
    on_progress(update.installer_size(), update.installer_size(), true);
    // `create_unique_partial` holds `FILE_SHARE_READ` on Windows from creation,
    // and `download_to_partial` already verified size + SHA-256 on the streamed bytes. Avoid a
    // redundant full-file rehash of `temp_path` before rename; verify Windows PE version before
    // replacing `final_path`, then perform the single authoritative locked verification after rename.
    let verified_path = finalize_partial_download_with(
        partial,
        update,
        &final_path,
        cancelled,
        true,
        verify_download,
    )?;
    cleanup_old_installers(&directory, &verified_path);
    Ok(verified_path)
}
