use crate::PlatformError;

/// Validates that an external URL strictly uses `http` or `https` and contains no
/// control characters (raw or percent-encoded), BiDi/zero-width characters, whitespace,
/// quotes, shell metacharacters, or authority userinfo (`@`).
///
/// Query parameter `&` is intentionally allowed because callers invoke platform launchers
/// directly without a shell (`ShellExecuteW` on Windows and `xdg-open --` on Linux).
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
        if ch.is_control()
            || ch.is_whitespace()
            || matches!(
                ch,
                '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
            )
        {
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

    let bytes = url.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%') {
            if let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2)) {
                if let Some(decoded) = decode_percent_byte(hi, lo) {
                    if decoded <= 0x1F || decoded == 0x7F {
                        return Err(PlatformError::InvalidData {
                            operation: "Could not open URL",
                            reason: "URL contains percent-encoded control characters",
                        });
                    }
                    i += 3;
                    continue;
                }
            }
        }
        i += 1;
    }

    let rest = url.get(scheme_len..).unwrap_or("");
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.starts_with(':') || host.contains('@') {
        return Err(PlatformError::InvalidData {
            operation: "Could not open URL",
            reason: "URL host is missing or invalid",
        });
    }

    Ok(())
}

const fn decode_percent_byte(hi: u8, lo: u8) -> Option<u8> {
    let Some(h) = hex_nibble(hi) else {
        return None;
    };
    let Some(l) = hex_nibble(lo) else {
        return None;
    };
    Some((h << 4) | l)
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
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
        assert!(
            validate_external_url("https://example.com/my%20file.pdf?q=%C3%A9&c=%E2%82%AC").is_ok()
        );
        assert!(validate_external_url("https://example.com/%2500").is_ok());
    }

    #[test]
    fn rejects_percent_encoded_control_characters() {
        let cases = [
            "https://example.com/%00evil",
            "https://example.com/path?a=%0a",
            "https://example.com/path?a=%0A",
            "https://example.com/path?a=%0d",
            "https://example.com/path?a=%0D",
            "https://example.com/%0d%0aSet-Cookie:x=1",
            "https://example.com/%09tab",
            "https://example.com/%1funit",
            "https://example.com/%1Funit",
            "https://example.com/%7fdel",
            "https://example.com/%7Fdel",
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
            "https://example.com/\u{0085}evil",
            "https://example.com/\u{009B}evil",
            "https://example.com/\u{202E}evil",
            "https://example.com/\u{2066}evil",
            "https://example.com/\u{200B}evil",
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
            "https://user:pass@evil.example",
            "é://example.com",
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
