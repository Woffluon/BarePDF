use barepdf_platform::FileDialogProvider;
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use std::path::PathBuf;

pub struct WindowsFileDialogs;

pub fn show_fatal_error(title: &str, description: &str) {
    MessageDialog::new()
        .set_level(MessageLevel::Error)
        .set_title(title)
        .set_description(description)
        .set_buttons(MessageButtons::Ok)
        .show();
}

#[must_use]
pub fn ask_yes_no(title: &str, description: &str) -> bool {
    MessageDialog::new()
        .set_level(MessageLevel::Info)
        .set_title(title)
        .set_description(description)
        .set_buttons(MessageButtons::YesNo)
        .show()
        == MessageDialogResult::Yes
}

impl WindowsFileDialogs {
    #[must_use]
    pub fn pick_file(&self) -> Option<PathBuf> {
        FileDialog::new()
            .add_filter("PDF Document", &["pdf"])
            .pick_file()
    }

    #[must_use]
    pub fn pick_multiple_files(&self) -> Vec<PathBuf> {
        FileDialog::new()
            .add_filter("PDF Document", &["pdf"])
            .pick_files()
            .unwrap_or_default()
    }

    #[must_use]
    pub fn save_file(&self, default_name: &str) -> Option<PathBuf> {
        FileDialog::new()
            .add_filter("PDF Document", &["pdf"])
            .set_file_name(default_name)
            .save_file()
    }

    #[must_use]
    pub fn pick_directory(&self) -> Option<PathBuf> {
        FileDialog::new().pick_folder()
    }

    #[must_use]
    pub fn pick_image_file(&self) -> Option<PathBuf> {
        FileDialog::new()
            .add_filter("Image", &["png", "jpg", "jpeg"])
            .pick_file()
    }

    #[must_use]
    pub fn pick_json_file(&self) -> Option<PathBuf> {
        FileDialog::new()
            .add_filter("BarePDF Theme JSON", &["json"])
            .pick_file()
    }

    #[must_use]
    pub fn save_json_file(&self, default_name: &str) -> Option<PathBuf> {
        FileDialog::new()
            .add_filter("BarePDF Theme JSON", &["json"])
            .set_file_name(default_name)
            .save_file()
    }
}

impl FileDialogProvider for WindowsFileDialogs {
    fn pick_file(&self) -> Option<PathBuf> {
        WindowsFileDialogs::pick_file(self)
    }

    fn pick_multiple_files(&self) -> Vec<PathBuf> {
        WindowsFileDialogs::pick_multiple_files(self)
    }

    fn save_file(&self, default_name: &str) -> Option<PathBuf> {
        WindowsFileDialogs::save_file(self, default_name)
    }

    fn pick_directory(&self) -> Option<PathBuf> {
        WindowsFileDialogs::pick_directory(self)
    }

    fn pick_image_file(&self) -> Option<PathBuf> {
        WindowsFileDialogs::pick_image_file(self)
    }

    fn pick_json_file(&self) -> Option<PathBuf> {
        WindowsFileDialogs::pick_json_file(self)
    }

    fn save_json_file(&self, default_name: &str) -> Option<PathBuf> {
        WindowsFileDialogs::save_json_file(self, default_name)
    }
}
