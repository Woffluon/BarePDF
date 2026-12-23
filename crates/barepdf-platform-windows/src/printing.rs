use crate::ffi::{self, DialogPrinter, PrinterJob};
use barepdf_core::{PageCount, PageIndex};
use barepdf_platform::printing::{
    Copies, PrintError, PrintJobId, PrintPage, PrintRange, PrintSelection, PrinterDialog,
    PrinterSink,
};
use windows_sys::Win32::Foundation::HWND;

pub struct WindowsPrinterDialog {
    owner: HWND,
    target_dpi: u16,
}

pub use barepdf_platform::printing::{PrintDuplex, PrintOrientation};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrintDialogOptions {
    range: PrintRange,
    orientation: PrintOrientation,
    duplex: PrintDuplex,
}

impl PrintDialogOptions {
    pub(crate) fn new(
        range: PrintRange,
        orientation: PrintOrientation,
        duplex: PrintDuplex,
    ) -> Self {
        Self {
            range,
            orientation,
            duplex,
        }
    }

    pub(crate) fn range(&self) -> &PrintRange {
        &self.range
    }

    pub(crate) const fn orientation(&self) -> PrintOrientation {
        self.orientation
    }

    pub(crate) const fn duplex(&self) -> PrintDuplex {
        self.duplex
    }
}

impl WindowsPrinterDialog {
    pub const DEFAULT_DPI: u16 = 300;
    pub const MAX_DPI: u16 = 600;
    const MIN_DPI: u16 = 1;

    /// Creates a new printer dialog anchored to the specified owner window.
    ///
    /// If `owner` is non-null and not a valid live window (checked via `IsWindow`),
    /// it safely defaults to `std::ptr::null_mut()` (parentless dialog) to prevent passing invalid
    /// window handles into the Win32 common dialog subsystem.
    #[allow(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND handle is validated with IsWindow before use and safely falls back to null"
    )]
    #[must_use]
    pub fn new(owner: HWND) -> Self {
        // SAFETY: `IsWindow` safely inspects a handle value without dereferencing it in Rust.
        let is_valid_window = !owner.is_null()
            && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(owner) } != 0;
        let owner = if is_valid_window {
            owner
        } else {
            std::ptr::null_mut()
        };
        Self {
            owner,
            target_dpi: Self::DEFAULT_DPI,
        }
    }

    /// Overrides raster target DPI while retaining driver-owned paper and orientation settings.
    ///
    /// # Errors
    ///
    /// Returns [`PrintError::InvalidDpi`] unless `dpi` is in `1..=600`.
    pub fn with_target_dpi(mut self, dpi: u16) -> Result<Self, PrintError> {
        if !(Self::MIN_DPI..=Self::MAX_DPI).contains(&dpi) {
            return Err(PrintError::InvalidDpi(dpi));
        }
        self.target_dpi = dpi;
        Ok(self)
    }

    /// Shows the native dialog with the in-app preview choices selected initially.
    /// The native dialog remains authoritative and may change either choice.
    ///
    /// # Errors
    ///
    /// Returns an error when the native dialog fails or returns invalid settings.
    pub fn select_with_defaults(
        &mut self,
        job_id: PrintJobId,
        page_count: PageCount,
        range: PrintRange,
        orientation_index: i32,
    ) -> Result<Option<PrintSelection<WindowsPrinterSink>>, PrintError> {
        let options = PrintDialogOptions::new(
            range,
            PrintOrientation::from_index(orientation_index),
            PrintDuplex::OneSided,
        );
        let Some(selection) = ffi::show_print_dialog(self.owner, page_count.get(), &options)
            .inspect_err(|error| {
                tracing::warn!(job_id = job_id.get(), %error, "Native print dialog failed");
            })?
        else {
            tracing::debug!(job_id = job_id.get(), "User cancelled native print dialog");
            return Ok(None);
        };
        selection_from_dialog(selection, job_id, page_count, self.target_dpi)
            .inspect_err(|error| {
                tracing::warn!(
                    job_id = job_id.get(),
                    %error,
                    "Native print dialog returned invalid selection"
                );
            })
            .map(Some)
    }
}

impl PrinterDialog for WindowsPrinterDialog {
    type Sink = WindowsPrinterSink;

    fn select(
        &mut self,
        job_id: PrintJobId,
        page_count: PageCount,
    ) -> Result<Option<PrintSelection<Self::Sink>>, PrintError> {
        self.select_with_defaults(job_id, page_count, PrintRange::all(page_count), 0)
    }
}

fn selection_from_dialog(
    selection: DialogPrinter,
    job_id: PrintJobId,
    page_count: PageCount,
    target_dpi: u16,
) -> Result<PrintSelection<WindowsPrinterSink>, PrintError> {
    let range = if selection.page_numbers {
        let first = u32::from(selection.from_page)
            .checked_sub(1)
            .and_then(PageIndex::checked_new)
            .ok_or(PrintError::InvalidRange)?;
        let last = u32::from(selection.to_page)
            .checked_sub(1)
            .and_then(PageIndex::checked_new)
            .ok_or(PrintError::InvalidRange)?;
        PrintRange::new(first, last, page_count)?
    } else {
        PrintRange::all(page_count)
    };
    Ok(PrintSelection {
        sink: WindowsPrinterSink {
            job_id,
            target_dpi,
            device: Some(selection.device),
            job: None,
        },
        range,
        copies: Copies::new(selection.copies)?,
    })
}

pub struct WindowsPrinterSink {
    job_id: PrintJobId,
    target_dpi: u16,
    device: Option<ffi::PrinterDevice>,
    job: Option<PrinterJob>,
}

impl WindowsPrinterSink {
    pub const DEFAULT_DPI: u16 = 300;

    /// Creates a printer sink targeting a specific printer directly, without showing any Windows dialog.
    ///
    /// # Errors
    ///
    /// Returns an error if the printer device context cannot be created.
    pub fn direct(
        job_id: PrintJobId,
        target_dpi: u16,
        printer_name: &str,
        orientation: PrintOrientation,
        duplex: PrintDuplex,
        copies: u16,
    ) -> Result<Self, PrintError> {
        if !(WindowsPrinterDialog::MIN_DPI..=WindowsPrinterDialog::MAX_DPI).contains(&target_dpi) {
            return Err(PrintError::InvalidDpi(target_dpi));
        }
        let device = ffi::create_direct_printer_device(printer_name, orientation, duplex, copies)
            .inspect_err(|error| {
            tracing::warn!(
                job_id = job_id.get(),
                target_dpi,
                %error,
                "Failed to create direct Windows printer device"
            );
        })?;
        Ok(Self {
            job_id,
            target_dpi,
            device: Some(device),
            job: None,
        })
    }
}

impl PrinterSink for WindowsPrinterSink {
    fn job_id(&self) -> PrintJobId {
        self.job_id
    }

    fn target_dpi(&self) -> u16 {
        self.target_dpi
    }

    fn begin(&mut self, title: &str) -> Result<(), PrintError> {
        if self.job.is_some() {
            return Err(PrintError::InvalidState);
        }
        let device = self.device.take().ok_or(PrintError::InvalidState)?;
        let job_id = self.job_id.get();
        self.job = Some(device.start_document(title).inspect_err(|error| {
            tracing::warn!(job_id, %error, "Failed to start Windows print spool document");
        })?);
        Ok(())
    }

    fn write_page(&mut self, page: PrintPage<'_>) -> Result<(), PrintError> {
        let job_id = self.job_id.get();
        self.job
            .as_mut()
            .ok_or(PrintError::InvalidState)?
            .write_page(page)
            .inspect_err(|error| {
                tracing::warn!(job_id, %error, "Failed to spool page to Windows printer");
            })
    }

    fn finish(mut self: Box<Self>) -> Result<(), PrintError> {
        let job_id = self.job_id.get();
        self.job
            .take()
            .ok_or(PrintError::InvalidState)?
            .finish()
            .inspect_err(|error| {
                tracing::warn!(job_id, %error, "Failed to finish Windows print spool job");
            })
    }
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::{PrintDialogOptions, PrintDuplex, PrintOrientation, WindowsPrinterDialog};
    use barepdf_core::{PageCount, PageIndex};
    use barepdf_platform::printing::{PrintError, PrintRange};

    #[test]
    fn target_dpi_defaults_to_three_hundred_and_is_capped() {
        let dialog = WindowsPrinterDialog::new(std::ptr::null_mut());
        assert_eq!(dialog.target_dpi, 300);
        assert!(WindowsPrinterDialog::new(std::ptr::null_mut())
            .with_target_dpi(600)
            .is_ok());
        assert!(matches!(
            WindowsPrinterDialog::new(std::ptr::null_mut()).with_target_dpi(0),
            Err(PrintError::InvalidDpi(0))
        ));
        assert!(matches!(
            WindowsPrinterDialog::new(std::ptr::null_mut()).with_target_dpi(601),
            Err(PrintError::InvalidDpi(601))
        ));
    }

    #[test]
    fn invalid_hwnd_is_sanitized_to_null() {
        let invalid_hwnd = std::ptr::without_provenance_mut(0xDEAD_BEEF);
        let dialog = WindowsPrinterDialog::new(invalid_hwnd);
        assert_eq!(dialog.owner, std::ptr::null_mut());
    }

    #[test]
    fn preview_options_preserve_initial_range_and_orientation() {
        let page_count = PageCount::new(8).expect("test page count");
        let range = PrintRange::new(PageIndex::from_raw(1), PageIndex::from_raw(5), page_count)
            .expect("test range");

        let options = PrintDialogOptions::new(
            range.clone(),
            PrintOrientation::Landscape,
            PrintDuplex::TwoSidedLongEdge,
        );

        assert_eq!(options.range(), &range);
        assert_eq!(options.orientation(), PrintOrientation::Landscape);
        assert_eq!(options.duplex(), PrintDuplex::TwoSidedLongEdge);
    }

    #[test]
    fn direct_sink_rejects_empty_printer_name() {
        use super::WindowsPrinterSink;
        use barepdf_platform::printing::PrintJobId;
        let job_id = PrintJobId::new(1).unwrap();
        let result = WindowsPrinterSink::direct(
            job_id,
            300,
            "",
            PrintOrientation::Portrait,
            PrintDuplex::OneSided,
            1,
        );
        assert!(result.is_err());
    }

    #[test]
    fn direct_sink_rejects_empty_or_whitespace_printer_name() {
        use super::WindowsPrinterSink;
        use barepdf_platform::printing::PrintJobId;
        let job_id = PrintJobId::new(1).unwrap();
        assert!(WindowsPrinterSink::direct(
            job_id,
            300,
            "",
            PrintOrientation::Portrait,
            PrintDuplex::OneSided,
            1
        )
        .is_err());
        assert!(WindowsPrinterSink::direct(
            job_id,
            300,
            "   ",
            PrintOrientation::Portrait,
            PrintDuplex::OneSided,
            1
        )
        .is_err());
    }

    #[test]
    fn direct_sink_rejects_non_existent_printer_gracefully() {
        use super::WindowsPrinterSink;
        use barepdf_platform::printing::PrintJobId;
        let job_id = PrintJobId::new(1).unwrap();
        let result = WindowsPrinterSink::direct(
            job_id,
            300,
            "__BarePDF_NonExistent_Printer_12345__",
            PrintOrientation::Portrait,
            PrintDuplex::OneSided,
            1,
        );
        assert!(result.is_err());
    }

    #[test]
    fn direct_sink_creates_device_for_installed_printer_if_any() {
        use super::WindowsPrinterSink;
        use crate::printers::enumerate_installed_printers;
        use barepdf_platform::printing::{PrintJobId, PrinterSink};
        let printers = enumerate_installed_printers();
        if let Some(printer) = printers.first() {
            let job_id = PrintJobId::new(1).unwrap();
            let sink = WindowsPrinterSink::direct(
                job_id,
                300,
                &printer.name,
                PrintOrientation::Landscape,
                PrintDuplex::TwoSidedLongEdge,
                1,
            );
            assert!(sink.is_ok());
            let sink = sink.unwrap();
            assert_eq!(sink.job_id(), job_id);
            assert_eq!(sink.target_dpi(), 300);
        }
    }
}
