use std::ffi::OsStr;
use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{reload, Registry};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DiagnosticEvent {
    ClipboardWrite,
    PreferencesLoad,
    PreferencesSave,
    PrintShutdown,
    PrintWorkerStart,
    ReleasePageOpen,
    RenderShutdown,
    Update,
    UpdaterShutdown,
}

impl DiagnosticEvent {
    const fn code(self) -> &'static str {
        match self {
            Self::ClipboardWrite => "clipboard_write_failed",
            Self::PreferencesLoad => "preferences_load_failed",
            Self::PreferencesSave => "preferences_save_failed",
            Self::PrintShutdown => "print_shutdown_failed",
            Self::PrintWorkerStart => "print_worker_start_failed",
            Self::ReleasePageOpen => "release_page_open_failed",
            Self::RenderShutdown => "render_shutdown_failed",
            Self::Update => "update_failed",
            Self::UpdaterShutdown => "updater_shutdown_failed",
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::ClipboardWrite => "selected text could not be copied",
            Self::PreferencesLoad => "preferences could not be loaded",
            Self::PreferencesSave => "preferences could not be saved",
            Self::PrintShutdown => "print worker shutdown was incomplete",
            Self::PrintWorkerStart => "print worker could not be started",
            Self::ReleasePageOpen => "release page could not be opened",
            Self::RenderShutdown => "render worker shutdown was incomplete",
            Self::Update => "update operation failed",
            Self::UpdaterShutdown => "updater shutdown was incomplete",
        }
    }
}

struct LogFileState {
    file: Option<File>,
    path: Option<PathBuf>,
    written: u64,
}

#[derive(Clone, Default)]
struct TeeWriter {
    state: Option<Arc<Mutex<LogFileState>>>,
}

impl TeeWriter {
    #[cfg(test)]
    fn new(file: Option<File>) -> Self {
        Self::with_path(file, None)
    }

    fn with_path(file: Option<File>, path: Option<PathBuf>) -> Self {
        let state = file.map(|f| {
            let written = f.metadata().map_or(0, |meta| meta.len());
            Arc::new(Mutex::new(LogFileState {
                file: Some(f),
                path,
                written,
            }))
        });
        Self { state }
    }
}

impl<'a> MakeWriter<'a> for TeeWriter {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Ignore stderr write errors to avoid recursive logging from inside the subscriber writer.
        let _ = io::stderr().write_all(buf);
        if let Some(state) = &self.state {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let buf_len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
            if let Some(path) = guard.path.clone() {
                if guard.written.saturating_add(buf_len) > MAX_LOG_FILE_BYTES && guard.written > 0 {
                    // Close the handle before renaming so rotation succeeds on Windows too.
                    guard.file = None;
                    rotate_log_file(&path);
                    guard.file = open_log_file_only(&path).ok();
                    guard.written = 0;
                }
            }
            if let Some(file) = guard.file.as_mut() {
                if file.write_all(buf).is_ok() {
                    guard.written = guard.written.saturating_add(buf_len);
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // Ignore stderr/file flush errors to avoid recursive logging from inside the subscriber writer.
        let _ = io::stderr().flush();
        if let Some(state) = &self.state {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(file) = guard.file.as_mut() {
                let _ = file.flush();
            }
        }
        Ok(())
    }
}

static RELOAD_HANDLE: OnceLock<reload::Handle<LevelFilter, Registry>> = OnceLock::new();
static INIT_MUTEX: Mutex<()> = Mutex::new(());

pub(crate) fn init() {
    let has_log_flag = std::env::args_os().any(|arg| arg == "--log");
    let Some(level) =
        resolve_opt_in_with_args(std::env::var_os("BAREPDF_LOG").as_deref(), has_log_flag)
    else {
        return;
    };
    install_or_raise_level(LevelFilter::from_level(level));
}

/// Ensures structured `tracing` output is at least `INFO` level during update operations,
/// honoring the explicit `--log` / `BAREPDF_LOG` opt-in so no log file is created silently.
pub(crate) fn ensure_update_logging() {
    let has_log_flag = std::env::args_os().any(|arg| arg == "--log");
    if resolve_opt_in_with_args(std::env::var_os("BAREPDF_LOG").as_deref(), has_log_flag).is_none()
    {
        return;
    }
    install_or_raise_level(LevelFilter::INFO);
}

fn install_or_raise_level(min_level: LevelFilter) {
    let _guard = match INIT_MUTEX.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(handle) = RELOAD_HANDLE.get() {
        if let Err(err) = handle.modify(|current| {
            if *current < min_level {
                *current = min_level;
            }
        }) {
            let _ = writeln!(io::stderr(), "log level reload failed: {err}");
        }
        return;
    }
    let (log_path, log_file) = match default_log_path() {
        Some(path) => {
            let file = open_log_file_at(&path).ok();
            (Some(path), file)
        }
        None => (None, None),
    };
    let writer = TeeWriter::with_path(log_file, log_path);
    let (filter_layer, reload_handle) = reload::Layer::new(min_level);
    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(writer);
    let subscriber = tracing_subscriber::registry()
        .with(filter_layer)
        .with(fmt_layer);
    if subscriber.try_init().is_ok() {
        // First initializer wins; concurrent race cannot occur while INIT_MUTEX is held.
        if RELOAD_HANDLE.set(reload_handle).is_err() {
            let _ = writeln!(io::stderr(), "log reload handle was already initialized");
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) fn windows_log_path(local_app_data: Option<&OsStr>) -> Option<PathBuf> {
    let base = local_app_data.filter(|value| !value.is_empty())?;
    Some(
        PathBuf::from(base)
            .join("BarePDF")
            .join("logs")
            .join("barepdf.log"),
    )
}

#[cfg(any(not(windows), test))]
pub(crate) fn linux_log_path(
    xdg_cache_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(cache_home) = xdg_cache_home.filter(|value| !value.is_empty()) {
        return Some(
            PathBuf::from(cache_home)
                .join("barepdf")
                .join("logs")
                .join("barepdf.log"),
        );
    }
    let home = home.filter(|value| !value.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".cache")
            .join("barepdf")
            .join("logs")
            .join("barepdf.log"),
    )
}

pub(crate) fn default_log_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        windows_log_path(std::env::var_os("LOCALAPPDATA").as_deref())
    }
    #[cfg(not(windows))]
    {
        linux_log_path(
            std::env::var_os("XDG_CACHE_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
        )
    }
}

const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64")
))]
pub(crate) const LINUX_O_NOFOLLOW: i32 = 0o400_000;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) const LINUX_O_NOFOLLOW: i32 = 0o100_000;

fn reject_symlink_or_non_regular(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let file_type = meta.file_type();
            if file_type.is_symlink() || !file_type.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "log path must be a regular non-symlink file",
                ));
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
                if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "log path must not be a reparse point",
                    ));
                }
            }
            Ok(Some(meta))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn rotate_log_file(log_path: &Path) {
    let rotated = log_path.with_extension("log.1");
    if let Err(err) = fs::remove_file(&rotated) {
        if err.kind() != io::ErrorKind::NotFound {
            let _ = writeln!(io::stderr(), "log rotation remove failed: {err}");
        }
    }
    if let Err(err) = fs::rename(log_path, &rotated) {
        if err.kind() != io::ErrorKind::NotFound {
            let _ = writeln!(io::stderr(), "log rotation rename failed: {err}");
        }
    }
}

fn open_log_file_only(log_path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        #[cfg(all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "riscv64",
                target_arch = "aarch64"
            )
        ))]
        opts.custom_flags(LINUX_O_NOFOLLOW);
    }
    opts.open(log_path)
}

pub(crate) fn open_log_file_at(log_path: &Path) -> io::Result<File> {
    if let Some(parent) = log_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    if let Some(meta) = reject_symlink_or_non_regular(log_path)? {
        if meta.len() >= MAX_LOG_FILE_BYTES {
            rotate_log_file(log_path);
        }
    }
    open_log_file_only(log_path)
}

#[cfg(test)]
pub(crate) fn init_log_file_in_dir(base_dir: &Path) -> io::Result<File> {
    let log_path = base_dir.join("BarePDF").join("logs").join("barepdf.log");
    open_log_file_at(&log_path)
}

pub(crate) fn resolve_opt_in_with_args(
    env_val: Option<&OsStr>,
    has_log_flag: bool,
) -> Option<tracing::Level> {
    if let Some(level) = parse_opt_in(env_val) {
        return Some(level);
    }
    if has_log_flag {
        return Some(tracing::Level::INFO);
    }
    None
}

pub(crate) fn warn_redacted(event: DiagnosticEvent, sensitive_detail: &dyn Display) {
    let (code, message) = redacted_event(event, sensitive_detail);
    tracing::warn!(event = code, "{message}");
}

fn parse_opt_in(value: Option<&OsStr>) -> Option<tracing::Level> {
    let value = value?.to_str()?.trim();
    if value == "1" || value.eq_ignore_ascii_case("true") {
        return Some(tracing::Level::INFO);
    }
    value.parse().ok()
}

fn is_path_start_boundary(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b'"' | b'\'' | b'(' | b':' | b',' | b'=')
}

fn looks_like_path_start(bytes: &[u8], i: usize) -> bool {
    let rem = &bytes[i..];
    let at_boundary = i == 0 || is_path_start_boundary(bytes[i - 1]);
    // Windows drive path: C:\... or C:/...
    let is_win_drive = at_boundary
        && rem.len() >= 3
        && rem[0].is_ascii_alphabetic()
        && rem[1] == b':'
        && (rem[2] == b'\\' || rem[2] == b'/');
    // UNC path: \\server\share
    let is_unc = at_boundary && rem.starts_with(br"\\");
    // Unix absolute path (avoid breaking URL "https://" or inline ratios like "I/O")
    let is_unix = at_boundary
        && rem.len() >= 2
        && rem[0] == b'/'
        && !rem[1].is_ascii_whitespace()
        && rem[1] != b'/';
    is_win_drive || is_unc || is_unix
}

fn consume_path_span(raw: &str, start: usize) -> usize {
    let bytes = raw.as_bytes();
    let quoted = start > 0 && (bytes[start - 1] == b'"' || bytes[start - 1] == b'\'');
    let quote_char = if quoted { Some(bytes[start - 1]) } else { None };
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote_char {
            if b == q {
                break;
            }
        } else if matches!(b, b'\r' | b'\n' | b'"' | b'\'' | b'(' | b')' | b',' | b';') {
            break;
        } else if b == b':' && i > start + 2 && bytes.get(i + 1) == Some(&b' ') {
            // Stop at ": reason" error suffix after path without splitting Unix colons
            break;
        }
        i += 1;
    }
    // Snap back trailing whitespace if unquoted
    while i > start && bytes[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    i
}

const REDACTED_KEYS: &[&str] = &[
    "token=",
    "key=",
    "password=",
    "passwd=",
    "secret=",
    "sig=",
    "signature=",
    "apikey=",
    "api_key=",
    "access_token=",
];

fn starts_with_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack
        .get(..needle.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(needle))
}

fn is_secret_start_boundary(bytes: &[u8], i: usize) -> bool {
    i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')
}

pub(crate) fn redact_sensitive_info(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        if looks_like_path_start(bytes, i) {
            let end = consume_path_span(raw, i);
            out.push_str("[path]");
            i = end;
            continue;
        }
        let rest = &raw[i..];
        if starts_with_ignore_ascii_case(rest, "http://")
            || starts_with_ignore_ascii_case(rest, "https://")
        {
            let end = rest
                .find(|c: char| {
                    c.is_ascii_whitespace() || matches!(c, '"' | '\'' | ')' | ',' | ';')
                })
                .map_or(raw.len(), |off| i + off);
            out.push_str("[url]");
            i = end;
            continue;
        }
        if is_secret_start_boundary(bytes, i)
            && starts_with_ignore_ascii_case(rest, "authorization:")
        {
            let end = rest
                .find(['\r', '\n', '"', '\'', ')', ',', ';'])
                .map_or(raw.len(), |off| i + off);
            out.push_str("[redacted]");
            i = end;
            continue;
        }
        if is_secret_start_boundary(bytes, i) && starts_with_ignore_ascii_case(rest, "bearer ") {
            let after_scheme = &rest["bearer ".len()..];
            let trimmed_off = after_scheme.len() - after_scheme.trim_start().len();
            let token_part = &after_scheme[trimmed_off..];
            let token_end = token_part
                .find(|c: char| {
                    c.is_ascii_whitespace() || matches!(c, '"' | '\'' | ')' | ',' | ';' | '&')
                })
                .unwrap_or(token_part.len());
            out.push_str("[redacted]");
            i += "bearer ".len() + trimmed_off + token_end;
            continue;
        }
        if is_secret_start_boundary(bytes, i)
            && REDACTED_KEYS
                .iter()
                .any(|prefix| starts_with_ignore_ascii_case(rest, prefix))
        {
            let end = rest
                .find(|c: char| {
                    c.is_ascii_whitespace() || matches!(c, '"' | '\'' | ')' | ',' | ';' | '&')
                })
                .map_or(raw.len(), |off| i + off);
            out.push_str("[redacted]");
            i = end;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redacted_event(
    event: DiagnosticEvent,
    sensitive_detail: &dyn Display,
) -> (&'static str, String) {
    let sanitized = redact_sensitive_info(&sensitive_detail.to_string());
    let message = if sanitized.is_empty() {
        event.message().to_string()
    } else {
        format!("{}: {}", event.message(), sanitized)
    };
    (event.code(), message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logging_requires_an_explicit_supported_opt_in() {
        assert_eq!(parse_opt_in(None), None);
        assert_eq!(parse_opt_in(Some(OsStr::new(""))), None);
        assert_eq!(parse_opt_in(Some(OsStr::new("off"))), None);
        assert_eq!(
            parse_opt_in(Some(OsStr::new("1"))),
            Some(tracing::Level::INFO)
        );
        assert_eq!(
            parse_opt_in(Some(OsStr::new("debug"))),
            Some(tracing::Level::DEBUG)
        );
    }

    #[test]
    fn resolve_opt_in_with_args_honors_flag_and_env() {
        assert_eq!(resolve_opt_in_with_args(None, false), None);
        assert_eq!(resolve_opt_in_with_args(Some(OsStr::new("")), false), None);
        assert_eq!(
            resolve_opt_in_with_args(Some(OsStr::new("off")), false),
            None
        );
        assert_eq!(
            resolve_opt_in_with_args(None, true),
            Some(tracing::Level::INFO)
        );
        assert_eq!(
            resolve_opt_in_with_args(Some(OsStr::new("off")), true),
            Some(tracing::Level::INFO)
        );
        assert_eq!(
            resolve_opt_in_with_args(Some(OsStr::new("debug")), false),
            Some(tracing::Level::DEBUG)
        );
        assert_eq!(
            resolve_opt_in_with_args(Some(OsStr::new("debug")), true),
            Some(tracing::Level::DEBUG)
        );
    }

    #[test]
    fn init_log_file_in_dir_creates_and_appends_log_lines() {
        let temp = tempfile::tempdir().expect("tempdir should be created");
        let file = init_log_file_in_dir(temp.path()).expect("log file should be created");
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(TeeWriter::new(Some(file)))
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            warn_redacted(
                DiagnosticEvent::Update,
                &r"failed to verify C:\Users\Alice\setup.exe",
            );
        });

        let log_path = temp.path().join("BarePDF").join("logs").join("barepdf.log");
        assert!(log_path.is_file());
        let contents = fs::read_to_string(&log_path).expect("log file should be readable");
        assert!(contents.contains("update_failed"));
        assert!(contents.contains("update operation failed"));
        assert!(contents.contains("[path]"));
        assert!(!contents.contains("Alice"));
        assert!(!contents.contains("\u{1b}["));
    }

    #[test]
    fn diagnostic_events_discard_sensitive_details() {
        let secret = r"C:\Users\private\installer.exe?token=secret";
        let rendered = format!("{:?}", redacted_event(DiagnosticEvent::Update, &secret));
        assert!(!rendered.contains(secret));
        assert!(!rendered.contains("installer.exe"));
        assert!(!rendered.contains("token=secret"));
    }

    #[test]
    fn diagnostic_events_preserve_error_kind_without_leaking_paths() {
        let error = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "access denied to C:\\Users\\Administrator\\secret.json",
        );
        let (code, message) = redacted_event(DiagnosticEvent::PreferencesSave, &error);
        assert_eq!(code, "preferences_save_failed");
        assert!(!message.contains("Administrator"));
        assert!(!message.contains("secret.json"));
        assert!(message.contains("[path]"));
        assert!(message.contains("access denied to"));
    }

    #[test]
    fn windows_log_path_resolves_localappdata_hierarchy() {
        assert_eq!(windows_log_path(None), None);
        assert_eq!(windows_log_path(Some(OsStr::new(""))), None);
        let path = windows_log_path(Some(OsStr::new(r"C:\Users\Alice\AppData\Local")))
            .expect("windows log path");
        assert_eq!(
            path,
            PathBuf::from(r"C:\Users\Alice\AppData\Local")
                .join("BarePDF")
                .join("logs")
                .join("barepdf.log")
        );
    }

    #[test]
    fn linux_log_path_prefers_xdg_cache_home_then_dot_cache() {
        assert_eq!(linux_log_path(None, None), None);
        assert_eq!(
            linux_log_path(Some(OsStr::new("")), Some(OsStr::new(""))),
            None
        );
        let xdg_path = linux_log_path(
            Some(OsStr::new("/var/cache/custom")),
            Some(OsStr::new("/home/alice")),
        )
        .expect("xdg log path");
        assert_eq!(
            xdg_path,
            PathBuf::from("/var/cache/custom")
                .join("barepdf")
                .join("logs")
                .join("barepdf.log")
        );
        let home_path =
            linux_log_path(Some(OsStr::new("")), Some(OsStr::new("/home/alice"))).expect("home");
        assert_eq!(
            home_path,
            PathBuf::from("/home/alice")
                .join(".cache")
                .join("barepdf")
                .join("logs")
                .join("barepdf.log")
        );
    }

    #[test]
    fn reloadable_filter_upgrades_warn_to_info_for_update_logging() {
        let temp = tempfile::tempdir().expect("tempdir should be created");
        let log_path = temp.path().join("barepdf").join("logs").join("barepdf.log");
        let file = open_log_file_at(&log_path).expect("log file should open");
        let (filter_layer, reload_handle) = reload::Layer::new(LevelFilter::WARN);
        let fmt_layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(TeeWriter::new(Some(file)));
        let subscriber = tracing_subscriber::registry()
            .with(filter_layer)
            .with(fmt_layer);

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(event = "hidden_before_upgrade", "should not appear");
            let _ = reload_handle.modify(|current| {
                if *current < LevelFilter::INFO {
                    *current = LevelFilter::INFO;
                }
            });
            tracing::info!(event = "update_download_started", "visible after upgrade");
        });

        let contents = fs::read_to_string(&log_path).expect("log file should be readable");
        assert!(!contents.contains("hidden_before_upgrade"));
        assert!(contents.contains("update_download_started"));
        assert!(contents.contains("visible after upgrade"));
    }

    #[test]
    fn redact_sensitive_info_redacts_spaced_windows_unc_and_unix_paths() {
        assert_eq!(
            redact_sensitive_info(
                r#"Failed to open "C:\Users\Efe Yilmaz\My Docs\a b.pdf": Access denied"#
            ),
            r#"Failed to open "[path]": Access denied"#
        );
        assert_eq!(
            redact_sensitive_info(
                r"Failed to open C:\Users\Efe Yilmaz\My Docs\a b.pdf: Access denied"
            ),
            "Failed to open [path]: Access denied"
        );
        assert_eq!(
            redact_sensitive_info(
                r"UNC read error \\fileserver\team share\gizli dosya.pdf: Permission denied"
            ),
            "UNC read error [path]: Permission denied"
        );
        assert_eq!(
            redact_sensitive_info(
                "Could not open /home/efe yilmaz/Yeni Klasor/sozlesme.pdf, retrying"
            ),
            "Could not open [path], retrying"
        );
        assert_eq!(
            redact_sensitive_info(
                "I/O error downloading https://example.com/release?token=abc with key=xyz"
            ),
            "I/O error downloading [url] with [redacted]"
        );
    }

    #[test]
    fn open_log_file_at_rotates_oversized_log_to_dot_one() {
        let temp = tempfile::tempdir().expect("tempdir should be created");
        let log_path = temp.path().join("BarePDF").join("logs").join("barepdf.log");
        let rotated_path = log_path.with_extension("log.1");

        // Create an oversized log file right at MAX_LOG_FILE_BYTES.
        fs::create_dir_all(log_path.parent().expect("log parent")).expect("create log dir");
        {
            let file = File::create(&log_path).expect("create initial log");
            file.set_len(MAX_LOG_FILE_BYTES)
                .expect("set log len to rotation threshold");
        }

        // Next open_log_file_at must rotate barepdf.log -> barepdf.log.1 and start fresh.
        {
            let mut file = open_log_file_at(&log_path).expect("rotated log open");
            file.write_all(b"fresh-entry\n")
                .expect("write to rotated log");
        }

        assert_eq!(
            fs::metadata(&rotated_path)
                .expect("rotated log exists")
                .len(),
            MAX_LOG_FILE_BYTES
        );
        assert_eq!(
            fs::read_to_string(&log_path).expect("new log readable"),
            "fresh-entry\n"
        );

        // A second rotation overwrites existing barepdf.log.1 cleanly.
        {
            let file = File::create(&log_path).expect("recreate oversized log");
            file.set_len(MAX_LOG_FILE_BYTES + 128)
                .expect("set log len above rotation threshold");
        }
        {
            let mut file = open_log_file_at(&log_path).expect("second rotated log open");
            file.write_all(b"second-entry\n")
                .expect("write to second rotated log");
        }
        assert_eq!(
            fs::metadata(&rotated_path)
                .expect("second rotated log exists")
                .len(),
            MAX_LOG_FILE_BYTES + 128
        );
        assert_eq!(
            fs::read_to_string(&log_path).expect("second new log readable"),
            "second-entry\n"
        );
    }

    #[test]
    fn redact_sensitive_info_handles_case_insensitivity_headers_userinfo_and_unix_colons() {
        assert_eq!(
            redact_sensitive_info("Token=abc KEY=xyz password=s3cr3t secret=top"),
            "[redacted] [redacted] [redacted] [redacted]"
        );
        assert_eq!(
            redact_sensitive_info("Failed at HTTPS://user:pass@example.com/file?sig=123"),
            "Failed at [url]"
        );
        assert_eq!(
            redact_sensitive_info("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9; retrying"),
            "[redacted]; retrying"
        );
        assert_eq!(
            redact_sensitive_info("header Bearer super-secret-token failed"),
            "header [redacted] failed"
        );
        assert_eq!(
            redact_sensitive_info("open /tmp/a:b/doc.pdf: Permission denied"),
            "open [path]: Permission denied"
        );
    }

    #[test]
    fn open_log_file_at_rejects_non_regular_paths() {
        let temp = tempfile::tempdir().expect("tempdir should be created");
        let err = open_log_file_at(temp.path()).expect_err("directory must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn open_log_file_at_rejects_symlinks_and_sets_private_mode() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let temp = tempfile::tempdir().expect("tempdir should be created");
        let target = temp.path().join("target.log");
        fs::write(&target, b"existing").expect("create target");
        let link = temp.path().join("barepdf.log");
        symlink(&target, &link).expect("create symlink");
        let err = open_log_file_at(&link).expect_err("symlink must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let private_log = temp.path().join("private.log");
        let _file = open_log_file_at(&private_log).expect("open private log");
        let mode = fs::metadata(&private_log)
            .expect("log metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn tee_writer_recovers_from_poisoned_mutex_and_rotates_in_session() {
        let temp = tempfile::tempdir().expect("tempdir should be created");
        let log_path = temp.path().join("BarePDF").join("logs").join("barepdf.log");
        let rotated_path = log_path.with_extension("log.1");
        let file = open_log_file_at(&log_path).expect("open log");
        let mut writer = TeeWriter::with_path(Some(file), Some(log_path.clone()));

        if let Some(state) = writer.state.clone() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = state.lock().expect("lock state");
                panic!("simulate writer panic");
            }));
        }

        writer
            .write_all(b"after-poison\n")
            .expect("write after poison");
        writer.flush().expect("flush after poison");
        assert!(fs::read_to_string(&log_path)
            .expect("read log")
            .contains("after-poison"));

        if let Some(state) = writer.state.as_ref() {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.written = MAX_LOG_FILE_BYTES;
        }
        writer
            .write_all(b"post-rotation\n")
            .expect("write triggers rotation");
        assert!(rotated_path.is_file());
        assert_eq!(
            fs::read_to_string(&log_path).expect("read rotated fresh log"),
            "post-rotation\n"
        );
    }
}
