use crate::ffi;
pub use barepdf_platform::validate_external_url as validate_url;
use barepdf_platform::PlatformError;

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
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "tabtip.exe"])
        .spawn();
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
}
