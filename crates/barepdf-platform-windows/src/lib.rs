#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod dialogs;
#[cfg(windows)]
mod drop_target;
#[cfg(windows)]
mod executable;
#[cfg(windows)]
mod ffi;
#[cfg(windows)]
mod image_encoder;
#[cfg(windows)]
mod printers;
#[cfg(windows)]
mod printing;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod watcher;
#[cfg(windows)]
mod window_chrome;

#[cfg(windows)]
pub use clipboard::WindowsClipboard;
#[cfg(windows)]
pub use dialogs::{ask_yes_no, show_fatal_error, WindowsFileDialogs};
#[cfg(windows)]
pub use drop_target::install_file_drop;
#[cfg(windows)]
pub use executable::{executable_file_version, is_installed_build, launch_installer};
#[cfg(windows)]
pub use image_encoder::{decode_image_rgba, WindowsImageDecoder, WindowsImageEncoder};
#[cfg(windows)]
pub use printers::{enumerate_installed_printers, InstalledPrinter};
#[cfg(windows)]
pub use printing::{PrintOrientation, WindowsPrinterDialog, WindowsPrinterSink};
#[cfg(windows)]
pub use shell::{enable_safe_dll_search_order, open_url, trigger_virtual_keyboard};
#[cfg(windows)]
pub use watcher::{DocumentFileWatcher, FileChangeWatcher, WindowsDocumentFileWatcher};
#[cfg(windows)]
pub use window_chrome::{
    apply_frameless_style, apply_window_placement, begin_native_drag, capture_window_placement,
    is_window_maximized, is_window_minimized, send_window_command, set_fullscreen_window_bounds,
    WindowCommand, WindowHit, WindowPlacementState,
};

#[cfg(windows)]
#[must_use]
pub fn reduce_visual_effects() -> bool {
    use std::mem::size_of;
    use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
    };

    let mut high_contrast = HIGHCONTRASTW {
        cbSize: u32::try_from(size_of::<HIGHCONTRASTW>()).unwrap_or(u32::MAX),
        dwFlags: 0,
        lpszDefaultScheme: std::ptr::null_mut(),
    };
    let mut client_area_animations = 0;
    let high_contrast_active = unsafe {
        // SAFETY: Windows writes a HIGHCONTRASTW structure to the valid mutable pointer.
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            high_contrast.cbSize,
            (&raw mut high_contrast).cast(),
            0,
        ) != 0
    }
    .then_some(high_contrast.dwFlags & HCF_HIGHCONTRASTON != 0);
    let animations_enabled = unsafe {
        // SAFETY: Windows writes a BOOL to the valid mutable pointer.
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&raw mut client_area_animations).cast(),
            0,
        ) != 0
    }
    .then_some(client_area_animations != 0);

    should_reduce_visual_effects(high_contrast_active, animations_enabled)
}

#[cfg(windows)]
#[must_use]
pub fn system_ui_lcid() -> u16 {
    use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

    // SAFETY: `GetUserDefaultUILanguage` takes no pointers, has no thread-affinity requirement,
    // and returns the caller's UI `LANGID` by value.
    unsafe { GetUserDefaultUILanguage() }
}

#[cfg(windows)]
#[must_use]
pub fn detect_total_ram_mb() -> Option<u64> {
    use std::mem::size_of;
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).ok()?,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    // SAFETY: `status` is a valid, stack-allocated, properly aligned `MEMORYSTATUSEX` buffer
    // with `dwLength` initialized to its exact byte size; `GlobalMemoryStatusEx` writes only
    // within that buffer and does not retain the pointer after returning.
    let ok = unsafe { GlobalMemoryStatusEx(&raw mut status) };
    if ok == 0 || status.ullTotalPhys == 0 {
        return None;
    }
    Some(status.ullTotalPhys / (1024 * 1024))
}

/// Fails safe by reducing visual effects whenever accessibility queries return `None`.
#[cfg(any(windows, test))]
fn should_reduce_visual_effects(
    high_contrast_active: Option<bool>,
    animations_enabled: Option<bool>,
) -> bool {
    high_contrast_active != Some(false) || animations_enabled != Some(true)
}

#[cfg(test)]
mod tests {
    use super::should_reduce_visual_effects;

    #[test]
    fn visual_effects_are_reduced_when_accessibility_data_requires_or_cannot_confirm_them() {
        assert!(should_reduce_visual_effects(Some(true), Some(true)));
        assert!(should_reduce_visual_effects(Some(false), Some(false)));
        assert!(should_reduce_visual_effects(None, Some(true)));
        assert!(should_reduce_visual_effects(Some(false), None));
        assert!(!should_reduce_visual_effects(Some(false), Some(true)));
    }

    #[cfg(windows)]
    #[test]
    fn detect_total_ram_mb_returns_positive_physical_ram() {
        let ram_mb = super::detect_total_ram_mb().expect("GlobalMemoryStatusEx should succeed");
        assert!(ram_mb >= 256);
    }

    #[cfg(windows)]
    #[test]
    fn system_ui_lcid_returns_nonzero_language_identifier() {
        let lcid = super::system_ui_lcid();
        assert_ne!(lcid, 0);
    }
}
