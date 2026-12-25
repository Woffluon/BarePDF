use crate::png_stream::{
    flush_deflate_block, write_streamed_chunk, StreamingAdler32, StreamingCrc32, MAX_DEFLATE_BLOCK,
};
use barepdf_core::PageCount;
use barepdf_platform::printing::{
    Copies, InstalledPrinter, PrintDuplex, PrintError, PrintJobId, PrintOrientation, PrintPage,
    PrintRange, PrintSelection, PrinterDialog, PrinterSink,
};
use std::borrow::Cow;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

/// Subprocess command execution runner trait for CUPS and Linux print commands.
pub trait CommandRunner: Send + Sync {
    /// Executes the specified program with arguments and returns its output.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if the command cannot be spawned or fails at the OS level.
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, io::Error>;
}

/// The output of a completed subprocess command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status_success: bool,
    pub status_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Standard system command runner using [`std::process::Command`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, io::Error> {
        let output = std::process::Command::new(program).args(args).output()?;
        Ok(CommandOutput {
            status_success: output.status.success(),
            status_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

/// Checks if CUPS or a system printing spooler is available and responsive.
pub fn is_cups_available(runner: &dyn CommandRunner) -> bool {
    let command_ok = |program, args| {
        runner
            .run(program, args)
            .is_ok_and(|out| out.status_success)
    };
    command_ok("lpstat", &["-r"]) || command_ok("lp", &["--help"]) || command_ok("lpr", &["-V"])
}

/// Enumerates all installed printers on the system via CUPS `lpstat`.
#[must_use]
pub fn enumerate_installed_printers() -> Vec<InstalledPrinter> {
    enumerate_printers_with_runner(&SystemCommandRunner)
}

/// Enumerates installed printers using a specific [`CommandRunner`].
#[must_use]
pub fn enumerate_printers_with_runner(runner: &dyn CommandRunner) -> Vec<InstalledPrinter> {
    let raw_a_output = match runner.run("lpstat", &["-a"]) {
        Ok(output) if output.status_success => output.stdout,
        _ => return Vec::new(),
    };
    let a_output = String::from_utf8_lossy(&raw_a_output);

    let default_dest = match runner.run("lpstat", &["-d"]) {
        Ok(output) if output.status_success => {
            parse_lpstat_default_dest(&String::from_utf8_lossy(&output.stdout))
        }
        _ => None,
    };

    parse_lpstat_printers(&a_output, default_dest.as_deref())
}

/// Parses the default destination string from `lpstat -d` output.
#[must_use]
pub fn parse_lpstat_default_dest(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some((_, dest)) = trimmed.split_once(':') {
            let dest = dest.trim();
            if !dest.is_empty() && !dest.eq_ignore_ascii_case("no system default destination") {
                return Some(dest.to_string());
            }
        }
    }
    None
}

/// Parses printer entries from `lpstat -a` output and flags the default printer if matched.
#[must_use]
pub fn parse_lpstat_printers(output_a: &str, default_dest: Option<&str>) -> Vec<InstalledPrinter> {
    let mut printers = Vec::new();
    for line in output_a.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(name) = trimmed.split_whitespace().next() else {
            continue;
        };
        if name.is_empty() || printers.iter().any(|p: &InstalledPrinter| p.name == name) {
            continue;
        }
        let is_default = default_dest.is_some_and(|d| d == name);
        printers.push(InstalledPrinter {
            name: name.to_string(),
            is_default,
        });
    }
    printers
}

/// Streams a 32-bit BGRA [`PrintPage`] directly into a PNG writer using `O(width)` scratch RAM.
///
/// # Errors
///
/// Returns [`PrintError::InvalidPage`] for invalid dimensions or [`PrintError::Platform`] on I/O failure.
pub fn write_print_page_png_to_writer<W: std::io::Write + std::io::Seek>(
    page: PrintPage<'_>,
    writer: &mut W,
) -> Result<(), PrintError> {
    let width = page.width();
    let height = page.height();
    let bgra = page.bgra();

    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or(PrintError::InvalidPage)?;
    let filtered_row_len = row_bytes.checked_add(1).ok_or(PrintError::InvalidPage)?;
    let total_filtered_len = usize::try_from(height)
        .ok()
        .and_then(|h| h.checked_mul(filtered_row_len))
        .ok_or(PrintError::InvalidPage)?;

    let io_err = |err: std::io::Error| PrintError::Platform {
        operation: "write page png",
        code: io_error_code(&err),
    };

    writer
        .write_all(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])
        .map_err(io_err)?;

    let mut ihdr = [0_u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    write_streamed_chunk(writer, *b"IHDR", &ihdr).map_err(io_err)?;

    let idat_len_pos = writer.stream_position().map_err(io_err)?;
    writer.write_all(&[0_u8; 4]).map_err(io_err)?;
    writer.write_all(b"IDAT").map_err(io_err)?;

    let mut idat_crc = StreamingCrc32::new();
    idat_crc.update(b"IDAT");
    let mut adler = StreamingAdler32::new();
    let mut idat_len = 0_u64;

    let zlib_header = [0x78_u8, 0x01_u8];
    writer.write_all(&zlib_header).map_err(io_err)?;
    idat_crc.update(&zlib_header);
    idat_len += 2;

    let mut block_buf = Vec::new();
    block_buf
        .try_reserve_exact(MAX_DEFLATE_BLOCK)
        .map_err(|_| PrintError::InvalidPage)?;
    let mut row_rgba = Vec::new();
    row_rgba
        .try_reserve_exact(filtered_row_len)
        .map_err(|_| PrintError::InvalidPage)?;

    let mut emitted_filtered = 0_usize;
    let height_usize = usize::try_from(height).map_err(|_| PrintError::InvalidPage)?;
    for row in 0..height_usize {
        row_rgba.clear();
        row_rgba.push(0_u8);
        let start = row * row_bytes;
        for pixel in bgra[start..start + row_bytes].as_chunks::<4>().0 {
            row_rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
        adler.update(&row_rgba);

        let mut slice = row_rgba.as_slice();
        while !slice.is_empty() {
            let space = MAX_DEFLATE_BLOCK - block_buf.len();
            let take = space.min(slice.len());
            block_buf.extend_from_slice(&slice[..take]);
            slice = &slice[take..];
            emitted_filtered += take;
            if block_buf.len() == MAX_DEFLATE_BLOCK {
                let is_last = emitted_filtered == total_filtered_len;
                flush_deflate_block(
                    &mut block_buf,
                    is_last,
                    writer,
                    &mut idat_crc,
                    &mut idat_len,
                )
                .map_err(io_err)?;
            }
        }
    }
    flush_deflate_block(&mut block_buf, true, writer, &mut idat_crc, &mut idat_len)
        .map_err(io_err)?;

    let adler_bytes = adler.finalize().to_be_bytes();
    writer.write_all(&adler_bytes).map_err(io_err)?;
    idat_crc.update(&adler_bytes);
    idat_len += 4;

    let idat_crc_bytes = idat_crc.finalize().to_be_bytes();
    writer.write_all(&idat_crc_bytes).map_err(io_err)?;

    let end_pos = writer.stream_position().map_err(io_err)?;
    let idat_len_u32 = u32::try_from(idat_len).map_err(|_| PrintError::InvalidPage)?;
    writer
        .seek(std::io::SeekFrom::Start(idat_len_pos))
        .map_err(io_err)?;
    writer
        .write_all(&idat_len_u32.to_be_bytes())
        .map_err(io_err)?;
    writer
        .seek(std::io::SeekFrom::Start(end_pos))
        .map_err(io_err)?;

    write_streamed_chunk(writer, *b"IEND", &[]).map_err(io_err)?;
    Ok(())
}

/// Encodes a tightly packed 32-bit BGRA [`PrintPage`] into a valid standard PNG byte vector.
///
/// # Errors
///
/// Returns [`PrintError::InvalidPage`] if page dimensions or byte length are invalid.
pub fn encode_print_page_to_png(page: PrintPage<'_>) -> Result<Vec<u8>, PrintError> {
    let row_bytes = usize::try_from(page.width())
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or(PrintError::InvalidPage)?;
    let filtered_row_len = row_bytes.checked_add(1).ok_or(PrintError::InvalidPage)?;
    let total_filtered_len = usize::try_from(page.height())
        .ok()
        .and_then(|h| h.checked_mul(filtered_row_len))
        .ok_or(PrintError::InvalidPage)?;
    let deflate_blocks = total_filtered_len.div_ceil(MAX_DEFLATE_BLOCK);
    let exact_png_len = 8_usize
        .checked_add(25) // IHDR
        .and_then(|n| n.checked_add(12 + 2 + total_filtered_len + deflate_blocks * 5 + 4)) // IDAT
        .and_then(|n| n.checked_add(12)) // IEND
        .ok_or(PrintError::InvalidPage)?;

    let mut png = Vec::new();
    png.try_reserve_exact(exact_png_len)
        .map_err(|_| PrintError::InvalidPage)?;
    let mut cursor = std::io::Cursor::new(png);
    write_print_page_png_to_writer(page, &mut cursor)?;
    Ok(cursor.into_inner())
}

fn validate_cups_printer_name(name: &str) -> Result<(), PrintError> {
    if name.starts_with('-') || name.chars().any(char::is_control) {
        return Err(PrintError::Platform {
            operation: "invalid printer name",
            code: 1,
        });
    }
    Ok(())
}

fn validate_cups_title(title: &str) -> Result<(), PrintError> {
    if title.starts_with('-') || title.chars().any(char::is_control) {
        return Err(PrintError::Platform {
            operation: "invalid job title",
            code: 1,
        });
    }
    Ok(())
}

fn exit_code_to_u32(code: Option<i32>) -> u32 {
    code.and_then(|c| u32::try_from(c).ok()).unwrap_or(1)
}

fn io_error_code(err: &io::Error) -> u32 {
    err.raw_os_error()
        .and_then(|c| u32::try_from(c).ok())
        .unwrap_or(0)
}

fn push_common_cups_options(
    args: &mut Vec<Cow<'_, str>>,
    orientation: PrintOrientation,
    duplex: PrintDuplex,
) {
    match orientation {
        PrintOrientation::Portrait => {
            args.push(Cow::Borrowed("-o"));
            args.push(Cow::Borrowed("orientation-requested=3"));
        }
        PrintOrientation::Landscape => {
            args.push(Cow::Borrowed("-o"));
            args.push(Cow::Borrowed("orientation-requested=4"));
        }
        PrintOrientation::Auto => {}
    }
    match duplex {
        PrintDuplex::TwoSidedLongEdge => {
            args.push(Cow::Borrowed("-o"));
            args.push(Cow::Borrowed("sides=two-sided-long-edge"));
        }
        PrintDuplex::TwoSidedShortEdge => {
            args.push(Cow::Borrowed("-o"));
            args.push(Cow::Borrowed("sides=two-sided-short-edge"));
        }
        PrintDuplex::OneSided => {
            args.push(Cow::Borrowed("-o"));
            args.push(Cow::Borrowed("sides=one-sided"));
        }
    }
}

fn build_lp_args<'a>(
    printer_name: &'a str,
    copies: u16,
    title: Option<&'a str>,
    orientation: PrintOrientation,
    duplex: PrintDuplex,
    page_files: &'a [PathBuf],
) -> Result<Vec<Cow<'a, str>>, PrintError> {
    let mut args = Vec::new();
    if !printer_name.is_empty() {
        validate_cups_printer_name(printer_name)?;
        args.push(Cow::Borrowed("-d"));
        args.push(Cow::Borrowed(printer_name));
    }
    if copies > 1 {
        args.push(Cow::Borrowed("-n"));
        args.push(Cow::Owned(copies.to_string()));
    }
    if let Some(title) = title {
        validate_cups_title(title)?;
        args.push(Cow::Borrowed("-t"));
        args.push(Cow::Borrowed(title));
    }
    push_common_cups_options(&mut args, orientation, duplex);
    args.push(Cow::Borrowed("--"));
    for path in page_files {
        args.push(path.to_string_lossy());
    }
    Ok(args)
}

fn build_lpr_args<'a>(
    printer_name: &'a str,
    copies: u16,
    title: Option<&'a str>,
    orientation: PrintOrientation,
    duplex: PrintDuplex,
    page_files: &'a [PathBuf],
) -> Result<Vec<Cow<'a, str>>, PrintError> {
    let mut args = Vec::new();
    if !printer_name.is_empty() {
        validate_cups_printer_name(printer_name)?;
        args.push(Cow::Owned(format!("-P{printer_name}")));
    }
    if copies > 1 {
        args.push(Cow::Owned(format!("-#{copies}")));
    }
    if let Some(title) = title {
        validate_cups_title(title)?;
        args.push(Cow::Borrowed("-T"));
        args.push(Cow::Borrowed(title));
    }
    push_common_cups_options(&mut args, orientation, duplex);
    args.push(Cow::Borrowed("--"));
    for path in page_files {
        args.push(path.to_string_lossy());
    }
    Ok(args)
}

/// Linux printer spooling sink that writes rendered pages as PNG files and spools them via CUPS `lp`/`lpr`.
pub struct LinuxPrinterSink {
    job_id: PrintJobId,
    target_dpi: u16,
    printer_name: String,
    orientation: PrintOrientation,
    duplex: PrintDuplex,
    copies: u16,
    title: Option<String>,
    temp_dir: Option<tempfile::TempDir>,
    page_files: Vec<PathBuf>,
    started: bool,
    runner: Option<Arc<dyn CommandRunner>>,
}

impl LinuxPrinterSink {
    pub const DEFAULT_DPI: u16 = 300;
    pub const MAX_DPI: u16 = 600;
    const MIN_DPI: u16 = 1;

    /// Creates a printer sink targeting a specific printer directly, without showing a GUI dialog.
    ///
    /// # Errors
    ///
    /// Returns [`PrintError::InvalidDpi`] if DPI is invalid, [`PrintError::InvalidCopies`] if copies is zero,
    /// [`PrintError::Unavailable`] if CUPS is not present, or [`PrintError::Platform`] if the printer is unknown.
    pub fn direct(
        job_id: PrintJobId,
        target_dpi: u16,
        printer_name: &str,
        orientation: PrintOrientation,
        duplex: PrintDuplex,
        copies: u16,
    ) -> Result<Self, PrintError> {
        Self::direct_with_runner(
            job_id,
            target_dpi,
            printer_name,
            orientation,
            duplex,
            copies,
            None,
        )
    }

    /// Creates a printer sink with a custom [`CommandRunner`] for testing and mocking.
    ///
    /// # Errors
    ///
    /// Returns an error if settings are invalid or CUPS is unavailable.
    pub fn direct_with_runner(
        job_id: PrintJobId,
        target_dpi: u16,
        printer_name: &str,
        orientation: PrintOrientation,
        duplex: PrintDuplex,
        copies: u16,
        runner: Option<Arc<dyn CommandRunner>>,
    ) -> Result<Self, PrintError> {
        if !(Self::MIN_DPI..=Self::MAX_DPI).contains(&target_dpi) {
            return Err(PrintError::InvalidDpi(target_dpi));
        }
        if copies == 0 || copies > Copies::MAX {
            return Err(PrintError::InvalidCopies(copies));
        }
        if !printer_name.is_empty() {
            validate_cups_printer_name(printer_name)?;
        }

        let cmd_runner: &dyn CommandRunner = runner.as_deref().unwrap_or(&SystemCommandRunner);
        if !is_cups_available(cmd_runner) {
            return Err(PrintError::Unavailable);
        }

        if !printer_name.is_empty() {
            let installed = enumerate_printers_with_runner(cmd_runner);
            if !installed.iter().any(|p| p.name == printer_name) {
                return Err(PrintError::Platform {
                    operation: "printer not found",
                    code: 1,
                });
            }
        }

        Ok(Self {
            job_id,
            target_dpi,
            printer_name: printer_name.to_string(),
            orientation,
            duplex,
            copies,
            title: None,
            temp_dir: None,
            page_files: Vec::new(),
            started: false,
            runner,
        })
    }
}

impl PrinterSink for LinuxPrinterSink {
    fn job_id(&self) -> PrintJobId {
        self.job_id
    }

    fn target_dpi(&self) -> u16 {
        self.target_dpi
    }

    fn begin(&mut self, title: &str) -> Result<(), PrintError> {
        if self.started {
            return Err(PrintError::InvalidState);
        }
        validate_cups_title(title)?;
        let cmd_runner: &dyn CommandRunner = self.runner.as_deref().unwrap_or(&SystemCommandRunner);
        if !is_cups_available(cmd_runner) {
            return Err(PrintError::Unavailable);
        }

        let temp_dir = tempfile::Builder::new()
            .prefix("barepdf_print_")
            .tempdir()
            .map_err(|err| PrintError::Platform {
                operation: "create temp directory",
                code: io_error_code(&err),
            })?;

        self.temp_dir = Some(temp_dir);
        self.title = Some(title.to_string());
        self.page_files.clear();
        self.started = true;
        Ok(())
    }

    fn write_page(&mut self, page: PrintPage<'_>) -> Result<(), PrintError> {
        if !self.started {
            return Err(PrintError::InvalidState);
        }
        let temp_dir = self.temp_dir.as_ref().ok_or(PrintError::InvalidState)?;

        let page_filename = format!("page_{:04}.png", self.page_files.len());
        let page_path = temp_dir.path().join(page_filename);
        let file = std::fs::File::create(&page_path).map_err(|err| PrintError::Platform {
            operation: "create page file",
            code: io_error_code(&err),
        })?;
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
        if let Err(err) = write_print_page_png_to_writer(page, &mut writer) {
            drop(writer);
            let _ = std::fs::remove_file(&page_path);
            return Err(err);
        }
        writer.flush().map_err(|err| PrintError::Platform {
            operation: "flush page file",
            code: io_error_code(&err),
        })?;

        self.page_files.push(page_path);
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<(), PrintError> {
        if !self.started || self.page_files.is_empty() {
            return Err(PrintError::InvalidState);
        }

        let cmd_runner: &dyn CommandRunner = self.runner.as_deref().unwrap_or(&SystemCommandRunner);

        let lp_args = build_lp_args(
            &self.printer_name,
            self.copies,
            self.title.as_deref(),
            self.orientation,
            self.duplex,
            &self.page_files,
        )?;
        let lp_args_refs: Vec<&str> = lp_args.iter().map(Cow::as_ref).collect();
        match cmd_runner.run("lp", &lp_args_refs) {
            Ok(output) if output.status_success => {
                tracing::info!(job_id = self.job_id.get(), "Spool job finished via lp");
                return Ok(());
            }
            Ok(output) => {
                let code = exit_code_to_u32(output.status_code);
                return Err(PrintError::Platform {
                    operation: "lp print command failed",
                    code,
                });
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                tracing::debug!("lp command not found, falling back to lpr");
            }
            Err(e) => {
                return Err(PrintError::Platform {
                    operation: "lp execution error",
                    code: exit_code_to_u32(e.raw_os_error()),
                });
            }
        }

        let lpr_args = build_lpr_args(
            &self.printer_name,
            self.copies,
            self.title.as_deref(),
            self.orientation,
            self.duplex,
            &self.page_files,
        )?;
        let fallback_args_refs: Vec<&str> = lpr_args.iter().map(Cow::as_ref).collect();
        match cmd_runner.run("lpr", &fallback_args_refs) {
            Ok(output) if output.status_success => {
                tracing::info!(job_id = self.job_id.get(), "Spool job finished via lpr");
                Ok(())
            }
            Ok(output) => {
                let code = exit_code_to_u32(output.status_code);
                Err(PrintError::Platform {
                    operation: "lpr print command failed",
                    code,
                })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(PrintError::Unavailable),
            Err(e) => Err(PrintError::Platform {
                operation: "lpr execution error",
                code: exit_code_to_u32(e.raw_os_error()),
            }),
        }
    }
}

/// Linux printer dialog implementation using CUPS printer enumeration and direct sink creation.
pub struct LinuxPrinterDialog {
    target_dpi: u16,
    runner: Option<Arc<dyn CommandRunner>>,
}

impl LinuxPrinterDialog {
    pub const DEFAULT_DPI: u16 = 300;
    pub const MAX_DPI: u16 = 600;
    const MIN_DPI: u16 = 1;

    #[must_use]
    pub fn new() -> Self {
        Self {
            target_dpi: Self::DEFAULT_DPI,
            runner: None,
        }
    }

    /// Creates a dialog with a custom runner for mocking.
    #[must_use]
    pub fn with_runner(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            target_dpi: Self::DEFAULT_DPI,
            runner: Some(runner),
        }
    }

    /// Sets the target raster DPI for the dialog.
    ///
    /// # Errors
    ///
    /// Returns [`PrintError::InvalidDpi`] if DPI is outside `1..=600`.
    pub fn with_target_dpi(mut self, dpi: u16) -> Result<Self, PrintError> {
        if !(Self::MIN_DPI..=Self::MAX_DPI).contains(&dpi) {
            return Err(PrintError::InvalidDpi(dpi));
        }
        self.target_dpi = dpi;
        Ok(self)
    }

    /// Selects the default (or first available) CUPS printer non-interactively using the
    /// supplied defaults. No graphical printer dialog is displayed by this implementation.
    ///
    /// # Errors
    ///
    /// Returns [`PrintError::Unavailable`] if CUPS is not installed, or other [`PrintError`] on failure.
    pub fn select_with_defaults(
        &mut self,
        job_id: PrintJobId,
        _page_count: PageCount,
        range: PrintRange,
        orientation_index: i32,
    ) -> Result<Option<PrintSelection<LinuxPrinterSink>>, PrintError> {
        let runner_ref: &dyn CommandRunner = self.runner.as_deref().unwrap_or(&SystemCommandRunner);

        if !is_cups_available(runner_ref) {
            return Err(PrintError::Unavailable);
        }

        let printers = enumerate_printers_with_runner(runner_ref);
        if printers.is_empty() {
            return Ok(None);
        }

        let Some(selected) = printers
            .iter()
            .find(|p| p.is_default)
            .or_else(|| printers.first())
        else {
            return Ok(None);
        };

        let orientation = PrintOrientation::from_index(orientation_index);
        let sink = LinuxPrinterSink::direct_with_runner(
            job_id,
            self.target_dpi,
            &selected.name,
            orientation,
            PrintDuplex::OneSided,
            1,
            self.runner.clone(),
        )?;

        Ok(Some(PrintSelection {
            sink,
            range,
            copies: Copies::default(),
        }))
    }
}

impl Default for LinuxPrinterDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl PrinterDialog for LinuxPrinterDialog {
    type Sink = LinuxPrinterSink;

    fn select(
        &mut self,
        job_id: PrintJobId,
        page_count: PageCount,
    ) -> Result<Option<PrintSelection<Self::Sink>>, PrintError> {
        self.select_with_defaults(job_id, page_count, PrintRange::all(page_count), 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cups_arg_builders_place_double_dash_before_files() {
        let files = vec![
            PathBuf::from("-evil.png"),
            PathBuf::from("/tmp/page_0001.png"),
        ];
        let lp_args = build_lp_args(
            "HP_LaserJet",
            2,
            Some("Q1 - Report"),
            PrintOrientation::Landscape,
            PrintDuplex::TwoSidedLongEdge,
            &files,
        )
        .expect("valid lp args");

        let lp_sep = lp_args
            .iter()
            .position(|a| a == "--")
            .expect("lp -- separator");
        assert_eq!(&lp_args[lp_sep + 1..], &["-evil.png", "/tmp/page_0001.png"]);

        let lpr_args = build_lpr_args(
            "HP_LaserJet",
            2,
            Some("Q1 - Report"),
            PrintOrientation::Portrait,
            PrintDuplex::OneSided,
            &files,
        )
        .expect("valid lpr args");

        let fallback_sep = lpr_args
            .iter()
            .position(|a| a == "--")
            .expect("lpr -- separator");
        assert_eq!(
            &lpr_args[fallback_sep + 1..],
            &["-evil.png", "/tmp/page_0001.png"]
        );
    }

    #[test]
    fn cups_arg_builders_reject_leading_dash_and_control_chars() {
        let files = vec![PathBuf::from("/tmp/page_0000.png")];
        let bad_printers = ["-bad", "--option", "hp\nevil", "hp\0bad", "hp\rbad"];
        for printer in bad_printers {
            assert!(
                matches!(
                    build_lp_args(
                        printer,
                        1,
                        Some("Doc"),
                        PrintOrientation::Auto,
                        PrintDuplex::OneSided,
                        &files,
                    ),
                    Err(PrintError::Platform {
                        operation: "invalid printer name",
                        code: 1
                    })
                ),
                "expected lp rejection for printer {printer:?}"
            );
            assert!(
                matches!(
                    build_lpr_args(
                        printer,
                        1,
                        Some("Doc"),
                        PrintOrientation::Auto,
                        PrintDuplex::OneSided,
                        &files,
                    ),
                    Err(PrintError::Platform {
                        operation: "invalid printer name",
                        code: 1
                    })
                ),
                "expected lpr rejection for printer {printer:?}"
            );
        }

        let bad_titles = ["-o evil", "--title", "Doc\n-o evil", "Doc\0", "Doc\tbad"];
        for title in bad_titles {
            assert!(
                matches!(
                    build_lp_args(
                        "HP_LaserJet",
                        1,
                        Some(title),
                        PrintOrientation::Auto,
                        PrintDuplex::OneSided,
                        &files,
                    ),
                    Err(PrintError::Platform {
                        operation: "invalid job title",
                        code: 1
                    })
                ),
                "expected lp rejection for title {title:?}"
            );
            assert!(
                matches!(
                    build_lpr_args(
                        "HP_LaserJet",
                        1,
                        Some(title),
                        PrintOrientation::Auto,
                        PrintDuplex::OneSided,
                        &files,
                    ),
                    Err(PrintError::Platform {
                        operation: "invalid job title",
                        code: 1
                    })
                ),
                "expected lpr rejection for title {title:?}"
            );
        }
    }

    #[test]
    fn exit_code_to_u32_handles_negative_and_missing_codes_without_wrapping() {
        assert_eq!(exit_code_to_u32(None), 1);
        assert_eq!(exit_code_to_u32(Some(0)), 0);
        assert_eq!(exit_code_to_u32(Some(2)), 2);
        assert_eq!(exit_code_to_u32(Some(-1)), 1);
        assert_eq!(exit_code_to_u32(Some(-9)), 1);
        assert_eq!(exit_code_to_u32(Some(i32::MIN)), 1);
        assert_eq!(
            exit_code_to_u32(Some(i32::MAX)),
            u32::try_from(i32::MAX).expect("i32::MAX fits in u32")
        );
    }

    #[test]
    fn io_error_code_preserves_os_error_and_handles_missing_or_negative() {
        let custom = io::Error::other("synthetic failure");
        assert_eq!(io_error_code(&custom), 0);

        let os_err = io::Error::from_raw_os_error(28);
        assert_eq!(io_error_code(&os_err), 28);

        let negative = io::Error::from_raw_os_error(-5);
        assert_eq!(io_error_code(&negative), 0);
    }
}
