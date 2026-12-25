use crate::PlatformError;

/// Abstract interface for reading and writing plain text on the system clipboard.
pub trait ClipboardProvider: Send + Sync {
    /// Writes `text` to the system clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] when the clipboard is unavailable or writing fails.
    fn set_text(&self, text: &str) -> Result<(), PlatformError>;

    /// Reads plain text from the system clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError`] when the clipboard is unavailable or reading fails.
    fn get_text(&self) -> Result<String, PlatformError>;
}

#[cfg(test)]
mod tests {
    use super::ClipboardProvider;
    use crate::PlatformError;
    use std::sync::Mutex;

    struct FakeClipboard(Mutex<String>);

    impl ClipboardProvider for FakeClipboard {
        fn set_text(&self, text: &str) -> Result<(), PlatformError> {
            let mut guard = self.0.lock().map_err(|_| PlatformError::Unavailable {
                operation: "Clipboard",
            })?;
            guard.clear();
            guard.push_str(text);
            Ok(())
        }

        fn get_text(&self) -> Result<String, PlatformError> {
            let guard = self.0.lock().map_err(|_| PlatformError::Unavailable {
                operation: "Clipboard",
            })?;
            Ok(guard.clone())
        }
    }

    #[test]
    fn clipboard_provider_is_dyn_compatible() {
        let clipboard = FakeClipboard(Mutex::new(String::new()));
        let provider: &dyn ClipboardProvider = &clipboard;
        assert!(provider.set_text("hello").is_ok());
        assert_eq!(provider.get_text().ok().as_deref(), Some("hello"));
    }
}
