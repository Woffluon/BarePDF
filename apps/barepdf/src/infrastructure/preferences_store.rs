use crate::diagnostics::{self, DiagnosticEvent};
use barepdf_core::UserPreferences;
use std::collections::HashMap;
use std::fs;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_PREFERENCES_FILE_BYTES: u64 = 1024 * 1024; // 1 MiB limit
const PREFS_QUEUE_CAPACITY: usize = 64;

static NEXT_PREFS_SEQ: AtomicU64 = AtomicU64::new(1);
static FILE_WRITE_STATE: Mutex<Option<HashMap<PathBuf, u64>>> = Mutex::new(None);

fn next_prefs_seq() -> u64 {
    NEXT_PREFS_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn save_to_file_with_seq(
    preferences: &UserPreferences,
    path: &Path,
    seq: u64,
) -> Result<(), std::io::Error> {
    let mut guard = FILE_WRITE_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let written = guard.get_or_insert_with(HashMap::new);
    if let Some(&last_seq) = written.get(path) {
        if seq < last_seq {
            return Ok(());
        }
    }
    save_to_file(preferences, path)?;
    written.insert(path.to_path_buf(), seq);
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum PreferencesLoadError {
    #[error("failed to read preferences: {0}")]
    Read(#[from] std::io::Error),
    #[error("failed to parse preferences: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("preferences file size {size} bytes exceeds 1 MiB limit")]
    Oversized { size: u64 },
}

#[must_use]
pub(crate) fn default_config_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()))
        .map_or_else(
            || PathBuf::from("config.json"),
            |app_data| PathBuf::from(app_data).join("BarePDF").join("config.json"),
        )
}

/// Reads preferences while enforcing size bounds and sanitizing values.
///
/// # Errors
///
/// Returns an error when the preference file cannot be read, exceeds size limits, or cannot be parsed.
pub(crate) fn try_load_from_file(path: &Path) -> Result<UserPreferences, PreferencesLoadError> {
    let file = fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(PreferencesLoadError::Read(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "preferences path is not a regular file",
        )));
    }
    if metadata.len() > MAX_PREFERENCES_FILE_BYTES {
        return Err(PreferencesLoadError::Oversized {
            size: metadata.len(),
        });
    }

    let initial_cap = usize::try_from(metadata.len().min(MAX_PREFERENCES_FILE_BYTES)).unwrap_or(0);
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(initial_cap)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;

    file.take(MAX_PREFERENCES_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).is_ok_and(|len| len > MAX_PREFERENCES_FILE_BYTES) {
        return Err(PreferencesLoadError::Oversized {
            size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        });
    }

    let mut prefs: UserPreferences = serde_json::from_slice(&bytes)?;
    prefs.sanitize_bounds();
    Ok(prefs)
}

/// Self-healing loader: loads preferences if valid; on corruption, backs up the bad file
/// to `.json.corrupt`, logs a redacted diagnostic warning, and returns `UserPreferences::default()`.
pub(crate) fn load(path: &Path) -> UserPreferences {
    match try_load_from_file(path) {
        Ok(prefs) => prefs,
        Err(PreferencesLoadError::Read(ref error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            UserPreferences::default()
        }
        Err(error) => {
            let corrupt_path = path.with_extension("json.corrupt");
            if let Err(rename_error) = fs::rename(path, &corrupt_path) {
                if rename_error.kind() != std::io::ErrorKind::NotFound {
                    crate::diagnostics::warn_redacted(
                        crate::diagnostics::DiagnosticEvent::PreferencesLoad,
                        &rename_error,
                    );
                }
            }
            crate::diagnostics::warn_redacted(
                crate::diagnostics::DiagnosticEvent::PreferencesLoad,
                &error,
            );
            UserPreferences::default()
        }
    }
}

/// Atomically replaces the preference file using a unique named temporary file in the target directory.
///
/// # Errors
///
/// Returns an error when the preference file cannot be serialized, created, written, or replaced.
pub(crate) fn try_save_to_file(
    preferences: &UserPreferences,
    path: &Path,
) -> Result<(), std::io::Error> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = BufWriter::new(&mut file);
        serde_json::to_writer_pretty(&mut writer, preferences)?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn save_to_file(
    preferences: &UserPreferences,
    path: &Path,
) -> Result<(), std::io::Error> {
    try_save_to_file(preferences, path)
}

struct PrefsSaveRequest {
    preferences: UserPreferences,
    path: PathBuf,
    seq: u64,
    done: Option<mpsc::SyncSender<bool>>,
}

enum PrefsWorkerMessage {
    Save(Box<PrefsSaveRequest>),
    Flush(mpsc::SyncSender<bool>),
}

static PREFS_SENDER: OnceLock<Option<mpsc::SyncSender<PrefsWorkerMessage>>> = OnceLock::new();

fn get_prefs_sender() -> Option<&'static mpsc::SyncSender<PrefsWorkerMessage>> {
    PREFS_SENDER
        .get_or_init(|| {
            let (sender, receiver) = mpsc::sync_channel(PREFS_QUEUE_CAPACITY);
            match std::thread::Builder::new()
                .name("barepdf-prefs-io".into())
                .spawn(move || run_prefs_worker(&receiver))
            {
                Ok(_) => Some(sender),
                Err(error) => {
                    diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, &error);
                    None
                }
            }
        })
        .as_ref()
}

fn run_prefs_worker(receiver: &mpsc::Receiver<PrefsWorkerMessage>) {
    while let Ok(message) = receiver.recv() {
        let mut request = match message {
            PrefsWorkerMessage::Save(request) => *request,
            PrefsWorkerMessage::Flush(flush_tx) => {
                if flush_tx.send(true).is_err() {
                    tracing::debug!("preferences flush waiter dropped before completion");
                }
                continue;
            }
        };
        let mut done_senders = Vec::new();
        if let Some(done) = request.done.take() {
            done_senders.push(done);
        }
        let mut flush_waiters = Vec::new();

        while let Ok(next_msg) = receiver.try_recv() {
            match next_msg {
                PrefsWorkerMessage::Save(next) => {
                    if next.path == request.path {
                        if next.seq >= request.seq {
                            request.preferences = next.preferences;
                            request.seq = next.seq;
                        }
                        if let Some(done) = next.done {
                            done_senders.push(done);
                        }
                    } else {
                        let res =
                            save_to_file_with_seq(&request.preferences, &request.path, request.seq);
                        let ok = res.is_ok();
                        if let Err(ref error) = res {
                            diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, error);
                        }
                        for tx in done_senders.drain(..) {
                            if tx.send(ok).is_err() {
                                tracing::debug!(
                                    "preferences save waiter dropped before completion"
                                );
                            }
                        }

                        request = *next;
                        if let Some(done) = request.done.take() {
                            done_senders.push(done);
                        }
                    }
                }
                PrefsWorkerMessage::Flush(flush_tx) => {
                    flush_waiters.push(flush_tx);
                    break;
                }
            }
        }

        let res = save_to_file_with_seq(&request.preferences, &request.path, request.seq);
        let ok = res.is_ok();
        if let Err(ref error) = res {
            diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, error);
        }
        for tx in done_senders {
            if tx.send(ok).is_err() {
                tracing::debug!("preferences save waiter dropped before completion");
            }
        }
        for tx in flush_waiters {
            if tx.send(ok).is_err() {
                tracing::debug!("preferences flush waiter dropped before completion");
            }
        }
    }
}

pub(crate) fn persist_preferences_async(
    preferences: &UserPreferences,
    preferences_path: &Path,
) -> bool {
    let seq = next_prefs_seq();
    if let Some(sender) = get_prefs_sender() {
        let req = PrefsSaveRequest {
            preferences: preferences.clone(),
            path: preferences_path.to_path_buf(),
            seq,
            done: None,
        };
        match sender.try_send(PrefsWorkerMessage::Save(Box::new(req))) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Full(_)) => {
                diagnostics::warn_redacted(
                    DiagnosticEvent::PreferencesSave,
                    &"preferences queue full; falling back to direct save",
                );
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                diagnostics::warn_redacted(
                    DiagnosticEvent::PreferencesSave,
                    &"preferences worker disconnected; falling back to direct save",
                );
            }
        }
    }

    if let Err(error) = save_to_file_with_seq(preferences, preferences_path, seq) {
        diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, &error);
        return false;
    }
    true
}

pub(crate) fn persist_preferences_sync(
    preferences: &UserPreferences,
    preferences_path: &Path,
) -> bool {
    let seq = next_prefs_seq();
    if let Some(sender) = get_prefs_sender() {
        let (tx, rx) = mpsc::sync_channel(1);
        let req = PrefsSaveRequest {
            preferences: preferences.clone(),
            path: preferences_path.to_path_buf(),
            seq,
            done: Some(tx),
        };
        match sender.try_send(PrefsWorkerMessage::Save(Box::new(req))) {
            Ok(()) => {
                return match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(ok) => ok,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        diagnostics::warn_redacted(
                            DiagnosticEvent::PreferencesSave,
                            &"preferences save timed out waiting for worker",
                        );
                        false
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        if let Err(error) =
                            save_to_file_with_seq(preferences, preferences_path, seq)
                        {
                            diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, &error);
                            return false;
                        }
                        true
                    }
                };
            }
            Err(mpsc::TrySendError::Full(_)) => {
                diagnostics::warn_redacted(
                    DiagnosticEvent::PreferencesSave,
                    &"preferences queue full; falling back to direct sync save",
                );
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                diagnostics::warn_redacted(
                    DiagnosticEvent::PreferencesSave,
                    &"preferences worker disconnected; falling back to direct sync save",
                );
            }
        }
    }

    if let Err(error) = save_to_file_with_seq(preferences, preferences_path, seq) {
        diagnostics::warn_redacted(DiagnosticEvent::PreferencesSave, &error);
        return false;
    }
    true
}

/// Flushes any previously queued asynchronous preference writes up to `timeout`.
pub(crate) fn flush_preferences(timeout: Duration) -> bool {
    let Some(Some(sender)) = PREFS_SENDER.get() else {
        return true;
    };
    let deadline = Instant::now() + timeout;
    let (tx, rx) = mpsc::sync_channel(1);
    let mut message = PrefsWorkerMessage::Flush(tx);
    loop {
        match sender.try_send(message) {
            Ok(()) => break,
            Err(mpsc::TrySendError::Full(returned)) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    diagnostics::warn_redacted(
                        DiagnosticEvent::PreferencesSave,
                        &"preferences flush timed out while queue was full",
                    );
                    return false;
                }
                message = returned;
                std::thread::sleep(remaining.min(Duration::from_millis(1)));
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                diagnostics::warn_redacted(
                    DiagnosticEvent::PreferencesSave,
                    &"preferences worker disconnected during flush",
                );
                return false;
            }
        }
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(remaining) {
        Ok(ok) => ok,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            diagnostics::warn_redacted(
                DiagnosticEvent::PreferencesSave,
                &"preferences flush timed out waiting for worker",
            );
            false
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            diagnostics::warn_redacted(
                DiagnosticEvent::PreferencesSave,
                &"preferences worker disconnected while waiting for flush",
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use barepdf_core::{ThemeMode, MAX_RECENT_FILES};
    use barepdf_i18n::Language;

    #[test]
    fn preferences_round_trip_and_replace_atomically() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("nested").join("config.json");
        let mut preferences = UserPreferences {
            theme: ThemeMode::Dark,
            language: Language::Turkish,
            ..UserPreferences::default()
        };
        preferences.add_recent_file("C:\\Documents\\book.pdf".into());
        save_to_file(&preferences, &path).expect("save preferences");

        let loaded = try_load_from_file(&path).expect("load preferences");
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.language, Language::Turkish);
        assert_eq!(loaded.recent_files, vec!["C:\\Documents\\book.pdf"]);

        preferences.theme = ThemeMode::Light;
        save_to_file(&preferences, &path).expect("replace preferences");
        assert_eq!(
            try_load_from_file(&path)
                .expect("load replaced preferences")
                .theme,
            ThemeMode::Light
        );
    }

    #[test]
    fn missing_preferences_use_defaults() {
        let directory = tempfile::tempdir().expect("create temp directory");

        let loaded = try_load_from_file(&directory.path().join("missing.json")).unwrap_or_default();

        assert_eq!(loaded.theme, ThemeMode::System);
        assert_eq!(loaded.max_recent_files, MAX_RECENT_FILES);
    }

    #[test]
    fn malformed_preferences_are_reported() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("config.json");
        fs::write(&path, "not json").expect("write invalid preferences");

        assert!(matches!(
            try_load_from_file(&path),
            Err(PreferencesLoadError::Parse(_))
        ));
    }

    #[test]
    fn oversized_recent_file_preferences_are_clamped_when_loaded() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("config.json");
        let recent_files: Vec<_> = (0..MAX_RECENT_FILES + 2)
            .map(|index| format!("book-{index}.pdf"))
            .collect();
        let json = serde_json::json!({
            "max_recent_files": usize::MAX,
            "recent_files": recent_files,
        });
        fs::write(&path, json.to_string()).expect("write oversized preferences");

        let preferences = try_load_from_file(&path).expect("load oversized preferences");

        assert_eq!(preferences.max_recent_files, MAX_RECENT_FILES);
        assert_eq!(preferences.recent_files.len(), MAX_RECENT_FILES);
        assert_eq!(preferences.recent_files[0], "book-0.pdf");
        assert_eq!(preferences.recent_files[9], "book-9.pdf");
    }

    #[test]
    fn legacy_memory_budget_is_ignored_and_omitted_when_resaved() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("config.json");
        fs::write(
            &path,
            r#"{
                "language":"System",
                "theme":"System",
                "viewing_mode":"ContinuousVertical",
                "reading_direction":"LeftToRight",
                "zoom_mode":"FitWidth",
                "memory_budget_bytes":67108864,
                "max_recent_files":10,
                "recent_files":[],
                "last_window_width":1100,
                "last_window_height":800,
                "sidebar_visible":true
            }"#,
        )
        .expect("write old preferences");

        let preferences = try_load_from_file(&path).expect("load old preferences");

        assert_eq!(preferences.update_checks_enabled, None);
        assert_eq!(preferences.last_update_check_unix, None);
        assert_eq!(preferences.last_window_x, None);
        assert_eq!(preferences.last_window_y, None);
        assert!(!preferences.onboarding_tour_seen);
        assert!(preferences.window_maximized);

        save_to_file(&preferences, &path).expect("resave old preferences");
        let resaved = fs::read_to_string(&path).expect("read resaved preferences");
        assert!(!resaved.contains("memory_budget_bytes"));
    }

    #[test]
    fn legacy_preferences_with_enhanced_ui_field_still_deserialize() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("config.json");
        fs::write(&path, r#"{"theme":"Dark","enhanced_ui":true}"#)
            .expect("write legacy preferences");

        let preferences = try_load_from_file(&path).expect("load legacy preferences");

        assert_eq!(preferences.theme, ThemeMode::Dark);
    }

    #[test]
    fn oversized_preferences_file_is_rejected() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("oversized.json");
        let file = fs::File::create(&path).expect("create file");
        file.set_len(MAX_PREFERENCES_FILE_BYTES + 10)
            .expect("set len");

        let err = try_load_from_file(&path).expect_err("should reject oversized file");
        assert!(matches!(err, PreferencesLoadError::Oversized { .. }));
    }

    #[test]
    fn corrupt_preferences_file_is_backed_up_and_recovers_defaults() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("config.json");
        fs::write(&path, "invalid { json content").expect("write corrupt config");

        let loaded = load(&path);
        assert_eq!(loaded.theme, ThemeMode::System);

        let corrupt_path = path.with_extension("json.corrupt");
        assert!(corrupt_path.exists());
        assert_eq!(
            fs::read_to_string(&corrupt_path).unwrap(),
            "invalid { json content"
        );
    }

    #[test]
    fn try_save_to_file_uses_named_temp_file_and_persists_atomically() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("test_save.json");
        let prefs = UserPreferences {
            theme: ThemeMode::Dark,
            ..UserPreferences::default()
        };
        assert!(try_save_to_file(&prefs, &path).is_ok());
        let loaded = try_load_from_file(&path).expect("load saved preferences");
        assert_eq!(loaded.theme, ThemeMode::Dark);
    }

    #[test]
    fn window_placement_and_onboarding_round_trip_and_legacy_load() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("window_prefs.json");
        let prefs = UserPreferences {
            last_window_x: Some(-320),
            last_window_y: Some(84),
            last_window_width: 1040,
            last_window_height: 720,
            window_maximized: false,
            onboarding_tour_seen: true,
            ..UserPreferences::default()
        };

        save_to_file(&prefs, &path).expect("save window preferences");
        let loaded = try_load_from_file(&path).expect("load window preferences");
        assert_eq!(loaded.last_window_x, Some(-320));
        assert_eq!(loaded.last_window_y, Some(84));
        assert_eq!(loaded.last_window_width, 1040);
        assert_eq!(loaded.last_window_height, 720);
        assert!(!loaded.window_maximized);
        assert!(loaded.onboarding_tour_seen);

        // Legacy JSON without coordinates or onboarding flag still loads cleanly.
        fs::write(
            &path,
            r#"{"last_window_width":960,"last_window_height":640}"#,
        )
        .expect("write legacy config");
        let legacy = try_load_from_file(&path).expect("load legacy config");
        assert_eq!(legacy.last_window_x, None);
        assert_eq!(legacy.last_window_y, None);
        assert_eq!(legacy.last_window_width, 960);
        assert_eq!(legacy.last_window_height, 640);
        assert!(legacy.window_maximized);
        assert!(!legacy.onboarding_tour_seen);
    }

    #[test]
    fn try_load_from_file_enforces_exact_byte_bound_and_regular_file_check() {
        let directory = tempfile::tempdir().expect("create temp directory");

        // Directory is rejected (PermissionDenied on Windows File::open, InvalidInput on Unix !is_file)
        let dir_err = try_load_from_file(directory.path()).expect_err("directory must be rejected");
        assert!(matches!(
            dir_err,
            PreferencesLoadError::Read(ref io_err)
                if matches!(
                    io_err.kind(),
                    std::io::ErrorKind::InvalidInput | std::io::ErrorKind::PermissionDenied
                )
        ));

        // Exactly MAX_PREFERENCES_FILE_BYTES valid JSON succeeds
        let exact_path = directory.path().join("exact.json");
        let prefix = b"{\"theme\":\"Dark\"}";
        let max_bytes = usize::try_from(MAX_PREFERENCES_FILE_BYTES).expect("fits in usize");
        let mut exact_bytes = Vec::with_capacity(max_bytes);
        exact_bytes.extend_from_slice(prefix);
        exact_bytes.resize(max_bytes, b' ');
        fs::write(&exact_path, &exact_bytes).expect("write exact-limit file");
        let loaded = try_load_from_file(&exact_path).expect("exact limit should succeed");
        assert_eq!(loaded.theme, ThemeMode::Dark);

        // MAX_PREFERENCES_FILE_BYTES + 1 is rejected as Oversized
        let over_path = directory.path().join("over.json");
        exact_bytes.push(b' ');
        fs::write(&over_path, &exact_bytes).expect("write over-limit file");
        let over_err = try_load_from_file(&over_path).expect_err("over-limit must fail");
        assert!(matches!(
            over_err,
            PreferencesLoadError::Oversized { size } if size == MAX_PREFERENCES_FILE_BYTES + 1
        ));

        // Invalid UTF-8 fails single-pass JSON parsing and self-heals to .json.corrupt via load()
        let utf8_path = directory.path().join("bad_utf8.json");
        fs::write(&utf8_path, [0xFF_u8, 0xFE_u8]).expect("write invalid utf8");
        let utf8_err = try_load_from_file(&utf8_path).expect_err("invalid utf8 must fail");
        assert!(matches!(utf8_err, PreferencesLoadError::Parse(_)));
        let healed = load(&utf8_path);
        assert_eq!(healed.theme, ThemeMode::System);
        assert!(utf8_path.with_extension("json.corrupt").exists());
    }

    #[test]
    fn persist_preferences_synchronously_saves_when_window_is_none() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let path = temp_dir.path().join("config.json");
        let prefs = UserPreferences {
            last_window_width: 1234,
            last_window_height: 5678,
            ..UserPreferences::default()
        };

        assert!(persist_preferences_sync(&prefs, &path));

        let loaded = load(&path);
        assert_eq!(loaded.last_window_width, 1234);
        assert_eq!(loaded.last_window_height, 5678);
    }

    #[test]
    fn persist_preferences_coalesces_rapid_updates() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let path = temp_dir.path().join("config_coalesce.json");

        if let Some(sender) = get_prefs_sender() {
            for i in 1..=20 {
                let prefs = UserPreferences {
                    last_window_width: 1000 + i,
                    ..UserPreferences::default()
                };
                let _ = sender.try_send(PrefsWorkerMessage::Save(Box::new(PrefsSaveRequest {
                    preferences: prefs,
                    path: path.clone(),
                    seq: next_prefs_seq(),
                    done: None,
                })));
            }
        }

        let prefs = UserPreferences {
            last_window_width: 9999,
            ..UserPreferences::default()
        };
        assert!(persist_preferences_sync(&prefs, &path));

        let loaded = load(&path);
        assert_eq!(loaded.last_window_width, 9999);
    }

    #[test]
    fn flush_preferences_drains_pending_async_writes() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let path = temp_dir.path().join("config_flush.json");
        let prefs = UserPreferences {
            last_window_width: 4321,
            ..UserPreferences::default()
        };

        assert!(persist_preferences_async(&prefs, &path));
        assert!(flush_preferences(Duration::from_secs(5)));

        let loaded = try_load_from_file(&path).expect("flushed preferences readable");
        assert_eq!(loaded.last_window_width, 4321);
    }

    #[test]
    fn older_sequence_write_does_not_overwrite_newer_preferences() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let path = temp_dir.path().join("config_seq.json");

        let newer = UserPreferences {
            last_window_width: 2222,
            ..UserPreferences::default()
        };
        let older = UserPreferences {
            last_window_width: 1111,
            ..UserPreferences::default()
        };

        let newer_seq = next_prefs_seq();
        let older_seq = newer_seq.saturating_sub(1);

        save_to_file_with_seq(&newer, &path, newer_seq).expect("write newer seq");
        save_to_file_with_seq(&older, &path, older_seq).expect("stale seq is skipped");

        let loaded = load(&path);
        assert_eq!(loaded.last_window_width, 2222);
    }
}
