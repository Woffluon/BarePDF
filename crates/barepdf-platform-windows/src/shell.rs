use crate::ffi;
pub use barepdf_platform::validate_external_url as validate_url;
use barepdf_platform::PlatformError;

const LOAD_LIBRARY_SEARCH_APPLICATION_DIR: u32 = 0x0000_0200;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
const SAFE_DLL_SEARCH_FLAGS: u32 =
    LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;

/// Restricts default DLL search directories to the application directory and `System32`
/// to prevent DLL search-order hijacking from the current working directory or `PATH`.
///
/// Returns `true` when Windows accepts the search-order restriction.
#[must_use]
pub fn enable_safe_dll_search_order() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetDefaultDllDirectories(directory_flags: u32) -> i32;
    }

    // SAFETY: `SetDefaultDllDirectories` takes only a `DWORD` bitmask of documented
    // `LOAD_LIBRARY_SEARCH_*` flags, dereferences no pointers, and is safe to invoke on
    // Windows 8+ (and Windows 7 with KB2533623).
    unsafe { SetDefaultDllDirectories(SAFE_DLL_SEARCH_FLAGS) != 0 }
}

/// Opens a trusted URL in the user's default browser.
///
/// # Errors
///
/// Returns an error when the URL is invalid or Windows cannot open the URL.
pub fn open_url(url: &str) -> Result<(), PlatformError> {
    validate_url(url)?;
    ffi::open_url(url)
}

pub fn trigger_virtual_keyboard() {
    if let Some(tabtip) = resolve_tabtip_path(std::env::var_os("CommonProgramFiles").as_deref()) {
        let _ = std::process::Command::new(tabtip).spawn();
    }
}

fn resolve_tabtip_path(common_files: Option<&std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    let base = std::path::Path::new(common_files?);
    if !base.is_absolute() {
        return None;
    }
    let path = base.join("Microsoft Shared").join("ink").join("TabTip.exe");
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_urls_pass_validation() {
        assert!(validate_url("https://example.com").is_ok());
        assert!(validate_url("http://localhost:8080/test").is_ok());
        assert!(validate_url("https://barepdf.com/docs?query=test&page=1#intro").is_ok());
    }

    #[test]
    fn test_invalid_schemes_are_rejected() {
        let cases = [
            "file:///C:/Windows/System32/calc.exe",
            "cmd.exe /c dir",
            "powershell -c ls",
            "ftp://example.com",
            "javascript:alert(1)",
            "relative/path/index.html",
            "C:\\path\\to\\file",
            "//network-share/file",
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
    fn test_empty_host_is_rejected() {
        let cases = [
            "https://",
            "http://",
            "https:///path",
            "https://:8080",
            "https://@host",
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
    fn test_control_chars_and_whitespace_are_rejected() {
        let cases = [
            "https://example.com/\0evil",
            "https://example.com/\revil",
            "https://example.com/\nevil",
            "https://example.com/\tevil",
            "https://example.com/evil path",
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
    fn test_shell_metacharacters_are_rejected() {
        let cases = [
            "https://example.com/\"injection",
            "https://example.com/'injection",
            "https://example.com/`injection`",
            "https://example.com/^injection",
            "https://example.com/<injection>",
            "https://example.com/|calc.exe",
            "https://example.com/\\path\\traversal",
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
    fn test_resolve_tabtip_path_requires_absolute_existing_file() {
        assert!(resolve_tabtip_path(None).is_none());
        assert!(resolve_tabtip_path(Some(std::ffi::OsStr::new("relative\\dir"))).is_none());

        let dir = tempfile::tempdir().expect("tempdir");
        assert!(resolve_tabtip_path(Some(dir.path().as_os_str())).is_none());

        let ink_dir = dir.path().join("Microsoft Shared").join("ink");
        std::fs::create_dir_all(&ink_dir).expect("create ink dir");
        let exe = ink_dir.join("TabTip.exe");
        std::fs::write(&exe, b"stub").expect("write stub exe");

        assert_eq!(resolve_tabtip_path(Some(dir.path().as_os_str())), Some(exe));
    }

    #[test]
    fn test_enable_safe_dll_search_order_uses_expected_flags_and_succeeds() {
        assert_eq!(SAFE_DLL_SEARCH_FLAGS, 0x0000_0200 | 0x0000_0800);
        assert!(enable_safe_dll_search_order());
        assert!(enable_safe_dll_search_order());
    }
}
