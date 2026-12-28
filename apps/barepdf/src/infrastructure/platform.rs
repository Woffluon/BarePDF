use raw_window_handle::WindowHandle;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

pub(crate) use barepdf_platform::printing::InstalledPrinter;

#[cfg(windows)]
pub(crate) use barepdf_platform_windows::{
    ask_yes_no, decode_image_rgba, detect_total_ram_mb, enumerate_installed_printers,
    executable_file_version, is_installed_build, launch_installer, open_url, reduce_visual_effects,
    show_fatal_error, system_ui_lcid, WindowsClipboard as PlatformClipboard,
    WindowsDocumentFileWatcher as PlatformFileWatcher, WindowsFileDialogs as PlatformFileDialogs,
    WindowsImageDecoder as PlatformImageDecoder, WindowsImageEncoder as PlatformImageEncoder,
    WindowsPrinterSink as PlatformPrinterSink,
};

#[cfg(windows)]
pub(crate) use barepdf_platform_windows::{
    apply_frameless_style, apply_window_placement, capture_window_placement, is_window_maximized,
    is_window_minimized, send_window_command, set_fullscreen_window_bounds, WindowCommand,
};

#[must_use]
pub(crate) fn install_file_drop(window: WindowHandle<'_>) -> Option<Receiver<Vec<PathBuf>>> {
    barepdf_platform_windows::install_file_drop(window)
}
