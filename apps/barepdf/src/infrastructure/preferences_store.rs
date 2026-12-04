use barepdf_core::UserPreferences;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

const MAX_PREFERENCES_FILE_BYTES: u64 = 1024 * 1024; // 1 MiB limit

#[derive(Debug, thiserror::Error)]
pub(crate) enum PreferencesLoadError {
    #[error("failed to read preferences: {0}")]
    Read(#[from] std::io::Error),
    #[error("failed to parse preferences: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("preferences file size {size} bytes exceeds 1 MiB limit")]
    Oversized { size: u64 },
}

#[must_use]
pub(crate) fn default_config_path() -> PathBuf {
    std::env::var_os("APPDATA").map_or_else(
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
    let metadata = fs::metadata(path)?;
    if metadata.len() > MAX_PREFERENCES_FILE_BYTES {
        return Err(PreferencesLoadError::Oversized {
            size: metadata.len(),
        });
    }
    let content = fs::read_to_string(path)?;
    let mut prefs: UserPreferences = serde_json::from_str(&content)?;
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
            let _ = fs::rename(path, &corrupt_path);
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
}
