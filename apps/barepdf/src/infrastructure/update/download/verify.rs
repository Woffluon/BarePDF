#[cfg(windows)]
use super::super::manifest::expected_file_version;
use super::super::manifest::VerifiedUpdate;
use super::super::transport::check_cancelled;
use super::super::UpdateFailure;
use super::stream::PartialTempFile;
#[cfg(windows)]
use super::stream::FILE_SHARE_READ;
#[cfg(windows)]
use super::FILE_ATTRIBUTE_REPARSE_POINT;
use super::{safe_file_label, sha256_hex_digest};
#[cfg(windows)]
use crate::infrastructure::platform::executable_file_version;
#[cfg(windows)]
use semver::Version;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::Read;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use tempfile::{NamedTempFile, TempPath};

static VERIFIED_INSTALLER_LOCK: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);

pub(super) fn retain_verified_installer_lock(path: &Path, file: File) {
    let mut guard = match VERIFIED_INSTALLER_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = Some((path.to_path_buf(), file));
}

pub(super) fn release_verified_installer_lock(path: &Path) {
    let mut guard = match VERIFIED_INSTALLER_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard
        .as_ref()
        .is_some_and(|(locked_path, _)| locked_path == path)
    {
        *guard = None;
    }
}

pub(super) fn persist_verified_partial(
    temp_path: TempPath,
    final_path: &Path,
    version: &str,
) -> Result<(), UpdateFailure> {
    let partial_to_persist = NamedTempFile::from_parts((), temp_path);
    partial_to_persist
        .persist(final_path)
        .map_err(|error| UpdateFailure::Io {
            operation: "Could not finalize update",
            source: error.error,
        })?;
    tracing::info!(
        event = "update_atomic_rename_succeeded",
        version = %version,
        file = safe_file_label(final_path),
        "Atomic update file rename succeeded"
    );
    Ok(())
}

#[cfg(test)]
pub(super) fn finalize_partial_download(
    partial: PartialTempFile,
    update: &VerifiedUpdate,
    final_path: &Path,
    cancelled: &AtomicBool,
) -> Result<PathBuf, UpdateFailure> {
    finalize_partial_download_with(
        partial,
        update,
        final_path,
        cancelled,
        false,
        verify_download,
    )
}

pub(super) fn finalize_partial_download_with<V>(
    partial: PartialTempFile,
    update: &VerifiedUpdate,
    final_path: &Path,
    cancelled: &AtomicBool,
    stream_verified: bool,
    mut verify: V,
) -> Result<PathBuf, UpdateFailure>
where
    V: FnMut(&Path, &VerifiedUpdate) -> Result<(), UpdateFailure>,
{
    if stream_verified {
        #[cfg(windows)]
        verify_pe_version(partial.path(), update)?;
    }
    let (partial_file, temp_path) = partial.into_parts();
    drop(partial_file);
    if !stream_verified {
        verify(&temp_path, update)?;
        release_verified_installer_lock(&temp_path);
    }
    release_verified_installer_lock(final_path);
    check_cancelled(cancelled)?;
    persist_verified_partial(temp_path, final_path, update.version())?;
    verify(final_path, update)?;
    Ok(final_path.to_path_buf())
}

#[cfg(windows)]
fn verify_pe_version(path: &Path, update: &VerifiedUpdate) -> Result<(), UpdateFailure> {
    let actual_version = executable_file_version(path).map_err(|source| {
        tracing::warn!(
            event = "update_pe_version_failed",
            version = %update.version(),
            file = safe_file_label(path),
            "Windows PE file version verification failed"
        );
        UpdateFailure::Platform {
            operation: "Could not read downloaded update version",
            source,
        }
    })?;
    let expected_version = Version::parse(update.version())
        .map_err(|source| UpdateFailure::Version {
            operation: "Invalid release version",
            source,
        })
        .and_then(|version| expected_file_version(&version))?;
    if actual_version != expected_version {
        tracing::warn!(
            event = "update_pe_version_mismatch",
            version = %update.version(),
            file = safe_file_label(path),
            actual_pe_version = ?actual_version,
            expected_pe_version = ?expected_version,
            "Downloaded Windows PE file version does not match metadata"
        );
        return Err(UpdateFailure::Rejected(
            "Downloaded installer version does not match update metadata",
        ));
    }
    tracing::info!(
        event = "update_pe_version_verified",
        version = %update.version(),
        file = safe_file_label(path),
        pe_version = ?actual_version,
        "Windows PE file version verified"
    );
    Ok(())
}

pub(in crate::infrastructure::update) fn verify_download(
    path: &Path,
    update: &VerifiedUpdate,
) -> Result<(), UpdateFailure> {
    let locked_file =
        verify_file_integrity(path, update.installer_size(), update.installer_sha256())?;
    #[cfg(windows)]
    verify_pe_version(path, update)?;
    retain_verified_installer_lock(path, locked_file);
    Ok(())
}

pub(super) fn verify_file_integrity(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<File, UpdateFailure> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.share_mode(FILE_SHARE_READ);
    let mut file = options.open(path).map_err(|source| UpdateFailure::Io {
        operation: "Could not reopen downloaded update",
        source,
    })?;
    let metadata = file.metadata().map_err(|source| UpdateFailure::Io {
        operation: "Could not inspect downloaded update",
        source,
    })?;
    #[cfg(windows)]
    if !metadata.is_file() || (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(UpdateFailure::Rejected(
            "Downloaded installer must be a regular non-reparse file",
        ));
    }
    validate_download_size(metadata.len(), expected_size)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|source| UpdateFailure::Io {
            operation: "Could not rehash downloaded update",
            source,
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    if sha256_hex_digest(hasher.finalize().as_ref()) != expected_sha256 {
        tracing::warn!(
            event = "update_file_sha256_mismatch",
            file = safe_file_label(path),
            "Installer file SHA-256 integrity verification failed"
        );
        return Err(UpdateFailure::Rejected(
            "Downloaded installer changed after verification",
        ));
    }
    tracing::info!(
        event = "update_file_sha256_verified",
        file = safe_file_label(path),
        bytes = expected_size,
        "Installer file SHA-256 integrity verified"
    );
    Ok(file)
}

pub(super) fn validate_download_size(actual: u64, expected: u64) -> Result<(), UpdateFailure> {
    if actual < expected {
        return Err(UpdateFailure::Rejected(
            "Downloaded installer size does not match metadata",
        ));
    }
    if actual > expected {
        return Err(UpdateFailure::Rejected(
            "Downloaded installer exceeds the declared size",
        ));
    }
    Ok(())
}
