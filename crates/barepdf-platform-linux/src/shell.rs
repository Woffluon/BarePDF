use barepdf_platform::{validate_external_url, PlatformError};
use std::fs;
use std::path::Path;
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

/// Launches the system package installer for a verified local `.deb` package.
///
/// # Errors
///
/// Returns [`PlatformError::InvalidData`] if the path is relative, a symlink, not a regular
/// `.deb` file, or [`PlatformError::Io`] if spawning fails.
pub fn launch_package_installer(path: &Path) -> Result<(), PlatformError> {
    if !path.is_absolute() {
        return Err(PlatformError::InvalidData {
            operation: "launch_package_installer",
            reason: "package installer path must be absolute",
        });
    }
    let has_deb_ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("deb"));
    if !has_deb_ext {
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
    let canonical = fs::canonicalize(path).map_err(|source| PlatformError::Io {
        operation: "launch_package_installer",
        source,
    })?;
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
    let _ = Command::new("onboard")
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
}
