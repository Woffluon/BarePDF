use std::error::Error;

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error("{operation}: {source}")]
    Io {
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{operation}: {source}")]
    External {
        operation: &'static str,
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    #[error("{operation} failed with Windows error code {code}")]
    Windows { operation: &'static str, code: u32 },
    #[error("{operation}: {reason}")]
    InvalidData {
        operation: &'static str,
        reason: &'static str,
    },
    #[error("{operation} is unavailable")]
    Unavailable { operation: &'static str },
}

#[cfg(test)]
mod tests {
    use super::PlatformError;
    use std::error::Error as _;

    #[test]
    fn io_error_preserves_operation_and_source() {
        let error = PlatformError::Io {
            operation: "Could not launch process",
            source: std::io::Error::other("blocked"),
        };

        assert_eq!(error.to_string(), "Could not launch process: blocked");
        assert!(error.source().is_some());
    }

    #[test]
    fn all_variants_format_display_and_source() {
        let external = PlatformError::External {
            operation: "Clipboard",
            source: Box::new(std::io::Error::other("denied")),
        };
        assert_eq!(external.to_string(), "Clipboard: denied");
        assert!(external.source().is_some());

        let windows = PlatformError::Windows {
            operation: "OpenPrinterW",
            code: 5,
        };
        assert_eq!(
            windows.to_string(),
            "OpenPrinterW failed with Windows error code 5"
        );
        assert!(windows.source().is_none());

        let invalid = PlatformError::InvalidData {
            operation: "Could not open URL",
            reason: "invalid scheme",
        };
        assert_eq!(invalid.to_string(), "Could not open URL: invalid scheme");
        assert!(invalid.source().is_none());

        let unavailable = PlatformError::Unavailable {
            operation: "executable_file_version",
        };
        assert_eq!(
            unavailable.to_string(),
            "executable_file_version is unavailable"
        );
        assert!(unavailable.source().is_none());
    }

    #[test]
    fn external_error_is_send_sync_and_preserves_source_chain() {
        fn assert_send_sync<T: Send + Sync + std::error::Error + 'static>() {}
        assert_send_sync::<PlatformError>();

        let error = PlatformError::External {
            operation: "Dialog",
            source: Box::new(std::io::Error::other("backend failed")),
        };
        assert_eq!(error.to_string(), "Dialog: backend failed");
        assert!(error.source().is_some());
        assert_eq!(
            error.source().map(ToString::to_string).as_deref(),
            Some("backend failed")
        );
    }
}
