use crate::ffi;
use barepdf_platform::PlatformError;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_READ};

#[must_use]
pub fn is_installed_build() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("unins000.exe")))
        .is_some_and(|path| is_regular_non_reparse_file(&path))
}

fn is_regular_non_reparse_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    })
}

/// Reads the fixed four-part version embedded in a Windows executable.
///
/// # Errors
///
/// Returns an error when the file has no valid fixed PE version resource.
pub fn executable_file_version(path: &Path) -> Result<[u16; 4], PlatformError> {
    let (ms, ls) = ffi::executable_file_version_words(path)?;
    Ok(fixed_file_version(ms, ls))
}

fn fixed_file_version(ms: u32, ls: u32) -> [u16; 4] {
    let ms = ms.to_be_bytes();
    let ls = ls.to_be_bytes();
    [
        u16::from_be_bytes([ms[0], ms[1]]),
        u16::from_be_bytes([ms[2], ms[3]]),
        u16::from_be_bytes([ls[0], ls[1]]),
        u16::from_be_bytes([ls[2], ls[3]]),
    ]
}

fn safe_file_label(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("installer")
}

fn lock_executable_for_launch(path: &Path) -> Result<File, PlatformError> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|source| {
            tracing::warn!(
                event = "installer_launch_lock_failed",
                file = safe_file_label(path),
                os_error = ?source.raw_os_error(),
                kind = ?source.kind(),
                "Could not lock installer for launch"
            );
            PlatformError::Io {
                operation: "Could not lock installer for launch",
                source,
            }
        })?;
    let metadata = file.metadata().map_err(|source| PlatformError::Io {
        operation: "Could not inspect locked installer",
        source,
    })?;
    if !metadata.is_file() || (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        tracing::warn!(
            event = "installer_launch_lock_rejected",
            file = safe_file_label(path),
            "Installer is not a regular non-reparse file"
        );
        return Err(PlatformError::InvalidData {
            operation: "Could not validate locked installer",
            reason: "Installer must be a regular non-reparse file",
        });
    }
    Ok(file)
}

/// Starts a previously verified installer without silent-install arguments.
///
/// # Errors
///
/// Returns an error when Windows cannot start the installer.
pub fn launch_installer(path: &Path) -> Result<(), PlatformError> {
    let file = safe_file_label(path);
    let _locked_file = lock_executable_for_launch(path)?;
    tracing::info!(
        event = "installer_spawn_started",
        file,
        "Spawning verified installer process"
    );
    match Command::new(path).spawn() {
        Ok(child) => {
            tracing::info!(
                event = "installer_spawn_succeeded",
                file,
                pid = child.id(),
                "Verified installer process started"
            );
            Ok(())
        }
        Err(source) => {
            tracing::warn!(
                event = "installer_spawn_failed",
                file,
                os_error = ?source.raw_os_error(),
                kind = ?source.kind(),
                "Could not start verified installer process"
            );
            Err(PlatformError::Io {
                operation: "Could not start installer",
                source,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{fixed_file_version, is_regular_non_reparse_file, lock_executable_for_launch};
    use std::fs::{self, OpenOptions};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn fixed_windows_version_words_are_decoded_in_order() {
        assert_eq!(
            fixed_file_version(0x000C_0022, 0x0038_0000),
            [12, 34, 56, 0]
        );
    }

    #[test]
    fn executable_launch_lock_denies_concurrent_writes_and_rejects_active_writers() {
        let dir = std::env::temp_dir().join(format!(
            "barepdf-exe-lock-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        assert!(fs::create_dir_all(&dir).is_ok());
        let path = dir.join("setup.exe");
        assert!(fs::write(&path, b"MZ-verified-payload").is_ok());

        let lock = lock_executable_for_launch(&path).expect("read-share lock succeeds");
        assert!(
            OpenOptions::new().write(true).open(&path).is_err(),
            "concurrent write must be denied while launch lock is held"
        );
        assert!(
            fs::remove_file(&path).is_err(),
            "concurrent delete must be denied while launch lock is held"
        );
        drop(lock);

        let writer = OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("writer opens after lock release");
        assert!(
            lock_executable_for_launch(&path).is_err(),
            "launch lock must reject file with active writer handle"
        );
        drop(writer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn simultaneous_read_share_launch_locks_do_not_conflict() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("setup.exe");
        fs::write(&path, b"MZ-verified-payload").expect("write installer stub");

        let first = lock_executable_for_launch(&path).expect("first FILE_SHARE_READ lock");
        let second = lock_executable_for_launch(&path).expect("second FILE_SHARE_READ lock");
        drop((first, second));
    }

    #[test]
    fn launch_installer_returns_error_for_missing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing-setup.exe");
        assert!(super::launch_installer(&missing).is_err());
    }

    #[test]
    fn regular_non_reparse_file_accepts_regular_file_and_rejects_dir_missing_and_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!is_regular_non_reparse_file(dir.path()));
        assert!(!is_regular_non_reparse_file(
            &dir.path().join("missing.exe")
        ));

        let file_path = dir.path().join("unins000.exe");
        fs::write(&file_path, b"stub").expect("write regular file");
        assert!(is_regular_non_reparse_file(&file_path));

        let link_path = dir.path().join("link_unins000.exe");
        match std::os::windows::fs::symlink_file(&file_path, &link_path) {
            Ok(()) => assert!(!is_regular_non_reparse_file(&link_path)),
            Err(err) if err.raw_os_error() == Some(1314) => {
                // ERROR_PRIVILEGE_NOT_HELD: creating symlinks requires Developer Mode or admin.
            }
            Err(err) => panic!("unexpected symlink error: {err}"),
        }
    }
}
