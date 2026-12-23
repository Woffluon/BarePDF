use barepdf_platform::{validate_external_url, PlatformError};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Opens a validated `http` or `https` URL using `xdg-open`.
///
/// # Errors
///
/// Returns [`PlatformError::InvalidData`] if the URL is invalid or [`PlatformError::Io`] if
/// spawning `xdg-open` fails.
pub fn open_url(url: &str) -> Result<(), PlatformError> {
    validate_external_url(url)?;
    Command::new("xdg-open")
        .arg("--")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|source| PlatformError::Io {
            operation: "xdg-open",
            source,
        })
}

fn has_deb_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("deb"))
}

fn validate_package_installer_path(path: &Path) -> Result<(PathBuf, fs::File), PlatformError> {
    if !path.is_absolute() {
        return Err(PlatformError::InvalidData {
            operation: "launch_package_installer",
            reason: "package installer path must be absolute",
        });
    }
    if !has_deb_extension(path) {
        return Err(PlatformError::InvalidData {
            operation: "launch_package_installer",
            reason: "package installer must be a .deb file",
        });
    }
    let meta = fs::symlink_metadata(path).map_err(|source| PlatformError::Io {
        operation: "launch_package_installer",
        source,
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(PlatformError::InvalidData {
            operation: "launch_package_installer",
            reason: "package installer path must be a regular non-symlink file",
        });
    }
    let file = fs::File::open(path).map_err(|source| PlatformError::Io {
        operation: "launch_package_installer",
        source,
    })?;
    let file_meta = file.metadata().map_err(|source| PlatformError::Io {
        operation: "launch_package_installer",
        source,
    })?;
    if !file_meta.file_type().is_file() {
        return Err(PlatformError::InvalidData {
            operation: "launch_package_installer",
            reason: "package installer path must be a regular non-symlink file",
        });
    }
    let canonical = fs::canonicalize(path).map_err(|source| PlatformError::Io {
        operation: "launch_package_installer",
        source,
    })?;
    if !has_deb_extension(&canonical) {
        return Err(PlatformError::InvalidData {
            operation: "launch_package_installer",
            reason: "canonical package installer path must be a .deb file",
        });
    }
    let canonical_meta = fs::symlink_metadata(&canonical).map_err(|source| PlatformError::Io {
        operation: "launch_package_installer",
        source,
    })?;
    if canonical_meta.file_type().is_symlink() || !canonical_meta.file_type().is_file() {
        return Err(PlatformError::InvalidData {
            operation: "launch_package_installer",
            reason: "canonical package installer path must be a regular non-symlink file",
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let initial_id = (meta.dev(), meta.ino());
        let opened_id = (file_meta.dev(), file_meta.ino());
        let canonical_id = (canonical_meta.dev(), canonical_meta.ino());
        if initial_id != opened_id || canonical_id != opened_id {
            return Err(PlatformError::InvalidData {
                operation: "launch_package_installer",
                reason: "package installer file changed during validation",
            });
        }
    }
    Ok((canonical, file))
}

/// Launches the system package installer for a verified local `.deb` package.
///
/// Callers are responsible for verifying package signature and hash before invoking this
/// function. Without an OS-level `O_NOFOLLOW`/`flock` binding (no `libc` dependency in this
/// crate) and because `xdg-open` only accepts a path, a residual kernel-level TOCTOU window
/// remains between validation here and `xdg-open` reading the file.
///
/// # Errors
///
/// Returns [`PlatformError::InvalidData`] if the path is relative, a symlink, swapped during
/// validation, or not a regular `.deb` file, or [`PlatformError::Io`] if opening or spawning fails.
pub fn launch_package_installer(path: &Path) -> Result<(), PlatformError> {
    let (canonical, _verified_file) = validate_package_installer_path(path)?;
    Command::new("xdg-open")
        .arg("--")
        .arg(&canonical)
        .spawn()
        .map(|_| ())
        .map_err(|source| PlatformError::Io {
            operation: "launch_package_installer",
            source,
        })
}

pub fn trigger_virtual_keyboard() {
    let result = Command::new("onboard")
        .spawn()
        .or_else(|_| Command::new("maliit-keyboard").spawn())
        .or_else(|_| {
            Command::new("dbus-send")
                .args([
                    "--type=method_call",
                    "--dest=org.onboard.Onboard",
                    "/org/onboard/Onboard/Keyboard",
                    "org.onboard.Onboard.Keyboard.ToggleVisible",
                ])
                .spawn()
        });
    if let Err(err) = result {
        tracing::debug!(error = %err, "Failed to trigger Linux virtual keyboard");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::tempdir;

    #[test]
    fn test_open_url_rejects_disallowed_schemes_and_flags() {
        let cases = [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "smb://server/share",
            "-flag",
            "--option",
            "https://example.com/has space",
        ];
        for case in cases {
            let res = open_url(case);
            assert!(
                matches!(res, Err(PlatformError::InvalidData { .. })),
                "Expected InvalidData for {case:?}, got {res:?}"
            );
        }
    }

    #[test]
    fn test_launch_package_installer_rejects_relative_path() {
        let res = launch_package_installer(Path::new("relative/barepdf.deb"));
        assert!(matches!(res, Err(PlatformError::InvalidData { .. })));
    }

    #[test]
    fn test_launch_package_installer_rejects_non_deb_extension() {
        let dir = tempdir().expect("tempdir");
        let sh_path = dir.path().join("installer.sh");
        fs::write(&sh_path, b"#!/bin/sh\n").expect("write test file");
        let res = launch_package_installer(&sh_path);
        assert!(matches!(res, Err(PlatformError::InvalidData { .. })));

        let no_ext = dir.path().join("installer");
        fs::write(&no_ext, b"data").expect("write test file");
        let res_no_ext = launch_package_installer(&no_ext);
        assert!(matches!(res_no_ext, Err(PlatformError::InvalidData { .. })));
    }

    #[test]
    fn test_launch_package_installer_rejects_directory_and_symlink() {
        let dir = tempdir().expect("tempdir");
        let dir_with_deb_name = dir.path().join("fake.deb");
        fs::create_dir(&dir_with_deb_name).expect("create dir");
        let res_dir = launch_package_installer(&dir_with_deb_name);
        assert!(matches!(res_dir, Err(PlatformError::InvalidData { .. })));

        let target = dir.path().join("real.deb");
        fs::write(&target, b"deb-bytes").expect("write target");
        let link = dir.path().join("link.deb");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).expect("create symlink");
            let res_link = launch_package_installer(&link);
            assert!(matches!(res_link, Err(PlatformError::InvalidData { .. })));
        }

        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(&target, &link).is_ok() {
                let res_link = launch_package_installer(&link);
                assert!(matches!(res_link, Err(PlatformError::InvalidData { .. })));
            }
        }
    }

    #[test]
    fn test_launch_package_installer_missing_absolute_deb_returns_io_error() {
        let dir = tempdir().expect("tempdir");
        let missing: PathBuf = dir.path().join("missing.deb");
        let res = launch_package_installer(&missing);
        assert!(matches!(res, Err(PlatformError::Io { .. })));
    }

    #[test]
    fn test_validate_package_installer_path_accepts_regular_deb_file() {
        let dir = tempdir().expect("tempdir");
        let deb_path = dir.path().join("barepdf_1.0.0_amd64.deb");
        fs::write(&deb_path, b"deb-bytes").expect("write deb file");

        let (canonical, file) =
            validate_package_installer_path(&deb_path).expect("regular deb should validate");
        assert!(canonical.is_absolute());
        assert!(has_deb_extension(&canonical));
        assert!(file.metadata().expect("file metadata").is_file());
    }
}
