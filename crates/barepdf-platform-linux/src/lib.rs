#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod clipboard;
mod dialogs;
mod image_decoder;
mod image_encoder;
mod png_stream;
pub mod printing;
mod shell;
mod system;
mod watcher;

pub use clipboard::LinuxClipboard;
pub use dialogs::{ask_yes_no, show_fatal_error, LinuxFileDialogs};
pub use image_decoder::{decode_image_rgba, LinuxImageDecoder};
pub use image_encoder::LinuxImageEncoder;
pub use printing::{
    enumerate_installed_printers, CommandOutput, CommandRunner, LinuxPrinterDialog,
    LinuxPrinterSink, SystemCommandRunner,
};
pub use shell::{launch_package_installer, open_url, trigger_virtual_keyboard};
pub use system::{
    detect_total_ram_mb, executable_file_version, install_file_drop, is_installed_build,
    reduce_visual_effects, system_ui_lcid,
};
pub use watcher::LinuxDocumentFileWatcher;

pub use barepdf_platform::printing::{InstalledPrinter, PrintOrientation};
