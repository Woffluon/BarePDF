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

fn safe_file_label(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("installer")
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
    finalize_partial_download_with(
        partial,
        update,
        &final_path,
        cancelled,
        true,
        verify_download,
    )
}
