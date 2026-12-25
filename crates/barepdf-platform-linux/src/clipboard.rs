use arboard::Clipboard;
use barepdf_platform::{ClipboardProvider, PlatformError};
use std::sync::Mutex;

pub struct LinuxClipboard {
    inner: Mutex<Option<Clipboard>>,
}

impl LinuxClipboard {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Clipboard::new().ok()),
        }
    }

    fn with_clipboard<T>(
        &self,
        operation: &'static str,
        action: impl FnOnce(&mut Clipboard) -> Result<T, arboard::Error>,
    ) -> Result<T, PlatformError> {
        let mut guard = self.inner.lock().map_err(|_| PlatformError::Unavailable {
            operation: "Clipboard",
        })?;
        if guard.is_none() {
            let clipboard = Clipboard::new().map_err(|source| PlatformError::External {
                operation: "Clipboard",
                source: Box::new(source),
            })?;
            *guard = Some(clipboard);
        }
        let cb = guard.as_mut().ok_or(PlatformError::Unavailable {
            operation: "Clipboard",
        })?;
        action(cb).map_err(|source| PlatformError::External {
            operation,
            source: Box::new(source),
        })
    }

    /// Writes `text` to the system clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError::Unavailable`] if the clipboard state lock is poisoned, or
    /// [`PlatformError::External`] if initializing or writing to the clipboard fails.
    pub fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        self.with_clipboard("Could not write clipboard text", |cb| cb.set_text(text))
    }

    /// Reads text from the system clipboard.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformError::Unavailable`] if the clipboard state lock is poisoned, or
    /// [`PlatformError::External`] if initializing or reading from the clipboard fails.
    pub fn get_text(&self) -> Result<String, PlatformError> {
        self.with_clipboard("Could not read clipboard text", Clipboard::get_text)
    }
}

impl Default for LinuxClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardProvider for LinuxClipboard {
    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        LinuxClipboard::set_text(self, text)
    }

    fn get_text(&self) -> Result<String, PlatformError> {
        LinuxClipboard::get_text(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_linux_clipboard_construction() {
        let clipboard = LinuxClipboard::new();
        let default_clipboard = LinuxClipboard::default();
        let _ = clipboard.set_text("test");
        let _ = default_clipboard.set_text("test");
    }
}
