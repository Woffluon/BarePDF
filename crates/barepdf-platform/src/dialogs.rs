use std::path::PathBuf;

/// Abstract interface for native file and directory chooser dialogs.
pub trait FileDialogProvider: Send + Sync {
    /// Opens a single PDF file chooser dialog.
    fn pick_file(&self) -> Option<PathBuf>;

    /// Opens a multi-select PDF file chooser dialog.
    fn pick_multiple_files(&self) -> Vec<PathBuf>;

    /// Opens a save dialog for a PDF document pre-filled with `default_name`.
    fn save_file(&self, default_name: &str) -> Option<PathBuf>;

    /// Opens a directory chooser dialog.
    fn pick_directory(&self) -> Option<PathBuf>;

    /// Opens a single image file chooser dialog (PNG/JPG/JPEG).
    fn pick_image_file(&self) -> Option<PathBuf>;

    /// Opens a single `BarePDF` theme JSON file chooser dialog.
    fn pick_json_file(&self) -> Option<PathBuf>;

    /// Opens a save dialog for a `BarePDF` theme JSON file pre-filled with `default_name`.
    fn save_json_file(&self, default_name: &str) -> Option<PathBuf>;
}

#[cfg(test)]
mod tests {
    use super::FileDialogProvider;
    use std::path::PathBuf;

    struct FakeDialogs;

    impl FileDialogProvider for FakeDialogs {
        fn pick_file(&self) -> Option<PathBuf> {
            Some(PathBuf::from("open.pdf"))
        }

        fn pick_multiple_files(&self) -> Vec<PathBuf> {
            vec![PathBuf::from("a.pdf"), PathBuf::from("b.pdf")]
        }

        fn save_file(&self, default_name: &str) -> Option<PathBuf> {
            Some(PathBuf::from(default_name))
        }

        fn pick_directory(&self) -> Option<PathBuf> {
            Some(PathBuf::from("out"))
        }

        fn pick_image_file(&self) -> Option<PathBuf> {
            Some(PathBuf::from("sig.png"))
        }

        fn pick_json_file(&self) -> Option<PathBuf> {
            Some(PathBuf::from("theme.json"))
        }

        fn save_json_file(&self, default_name: &str) -> Option<PathBuf> {
            Some(PathBuf::from(default_name))
        }
    }

    #[test]
    fn file_dialog_provider_is_dyn_compatible() {
        let dialogs: &dyn FileDialogProvider = &FakeDialogs;
        assert_eq!(dialogs.pick_file(), Some(PathBuf::from("open.pdf")));
        assert_eq!(dialogs.pick_multiple_files().len(), 2);
        assert_eq!(
            dialogs.save_file("saved.pdf"),
            Some(PathBuf::from("saved.pdf"))
        );
        assert_eq!(dialogs.pick_directory(), Some(PathBuf::from("out")));
        assert_eq!(dialogs.pick_image_file(), Some(PathBuf::from("sig.png")));
        assert_eq!(dialogs.pick_json_file(), Some(PathBuf::from("theme.json")));
        assert_eq!(
            dialogs.save_json_file("exported.json"),
            Some(PathBuf::from("exported.json"))
        );
    }
}
