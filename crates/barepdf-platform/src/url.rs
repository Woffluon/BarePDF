use crate::PlatformError;

/// Validates that an external URL strictly uses `http` or `https` and contains no
/// control characters, whitespace, quotes, or shell metacharacters.
///
/// # Errors
///
/// Returns [`PlatformError::InvalidData`] if validation fails.
pub fn validate_external_url(url: &str) -> Result<(), PlatformError> {
    let scheme_len = if url
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        8
    } else if url
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        7
    } else {
        return Err(PlatformError::InvalidData {
            operation: "Could not open URL",
            reason: "URL must use http or https scheme",
        });
    };

    for ch in url.chars() {
        if ch.is_ascii_control() || ch.is_whitespace() {
            return Err(PlatformError::InvalidData {
                operation: "Could not open URL",
                reason: "URL contains control characters or whitespace",
            });
        }
        if matches!(ch, '"' | '\'' | '`' | '^' | '<' | '>' | '|' | '\\') {
            return Err(PlatformError::InvalidData {
                operation: "Could not open URL",
                reason: "URL contains disallowed characters or shell metacharacters",
            });
        }
    }

    let rest = url.get(scheme_len..).unwrap_or("");
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.starts_with(':') || host.starts_with('@') {
        return Err(PlatformError::InvalidData {
            operation: "Could not open URL",
            reason: "URL host is missing or invalid",
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_external_url;
    use crate::PlatformError;

    #[test]
    fn accepts_valid_http_and_https_urls() {
        assert!(validate_external_url("https://example.com").is_ok());
        assert!(validate_external_url("http://localhost:8080/test").is_ok());
        assert!(validate_external_url("https://barepdf.com/docs?query=test&page=1#intro").is_ok());
        assert!(validate_external_url("HTTPS://example.com/Path").is_ok());
    }

    #[test]
    fn rejects_disallowed_schemes_and_flag_injections() {
        let cases = [
            "file:///etc/passwd",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "smb://server/share",
            "ftp://example.com",
            "mailto:user@example.com",
            "-flag",
            "--help",
            "relative/path/index.html",
            "//network-share/file",
        ];
        for case in cases {
            let res = validate_external_url(case);
            assert!(
                matches!(res, Err(PlatformError::InvalidData { .. })),
                "Expected InvalidData for {case:?}, got {res:?}"
            );
        }
    }

    #[test]
    fn rejects_whitespace_and_control_characters() {
        let cases = [
            "https://example.com/evil path",
            "https://example.com/\0evil",
            "https://example.com/\revil",
            "https://example.com/\nevil",
            "https://example.com/\tevil",
            "https://example.com/\u{00A0}evil",
        ];
        for case in cases {
            let res = validate_external_url(case);
            assert!(
                matches!(res, Err(PlatformError::InvalidData { .. })),
                "Expected InvalidData for {case:?}, got {res:?}"
            );
        }
    }

    #[test]
    fn rejects_shell_metacharacters_and_invalid_hosts() {
        let cases = [
            "https://example.com/\"injection",
            "https://example.com/'injection",
            "https://example.com/`injection`",
            "https://example.com/^injection",
            "https://example.com/<injection>",
            "https://example.com/|calc.exe",
            "https://example.com/\\path\\traversal",
            "https://",
            "http://",
            "https:///path",
            "https://:8080",
            "https://@host",
        ];
        for case in cases {
            let res = validate_external_url(case);
            assert!(
                matches!(res, Err(PlatformError::InvalidData { .. })),
                "Expected InvalidData for {case:?}, got {res:?}"
            );
        }
    }
}
