use barepdf_platform::PlatformError;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

#[must_use]
pub fn detect_total_ram_mb() -> Option<u64> {
    let contents = fs::read_to_string("/proc/meminfo").ok()?;
    parse_proc_meminfo_total_mb(&contents)
}

#[must_use]
pub fn parse_proc_meminfo_total_mb(contents: &str) -> Option<u64> {
    for line in contents.lines() {
        let Some(rest) = line.strip_prefix("MemTotal:") else {
            continue;
        };
        let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        let mb = kb / 1024;
        return (mb > 0).then_some(mb);
    }
    None
}

#[must_use]
pub fn is_installed_build() -> bool {
    let in_usr = std::env::current_exe().is_ok_and(|path| path.starts_with("/usr"));
    let in_appimage = std::env::var_os("APPIMAGE").is_some_and(|value| !value.is_empty());
    in_usr || in_appimage
}

#[must_use]
pub fn parse_gtk_animations_disabled(ini: &str) -> Option<bool> {
    let mut in_settings = false;
    for raw_line in ini.lines() {
        let line = raw_line.split(['#', ';']).next()?.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_settings = section.trim().eq_ignore_ascii_case("Settings");
            continue;
        }
        if !in_settings {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("gtk-enable-animations") {
            let v = value.trim();
            if v == "0" || v.eq_ignore_ascii_case("false") {
                return Some(true);
            }
            if v == "1" || v.eq_ignore_ascii_case("true") {
                return Some(false);
            }
        }
    }
    None
}

#[must_use]
pub fn reduce_visual_effects() -> bool {
    if let Some(val) = std::env::var_os("PREFERS_REDUCED_MOTION") {
        let s = val.to_string_lossy();
        if s == "1" || s.eq_ignore_ascii_case("true") {
            return true;
        }
    }
    if let Some(val) = std::env::var_os("GTK_ENABLE_ANIMATIONS") {
        let s = val.to_string_lossy();
        if s == "0" || s.eq_ignore_ascii_case("false") {
            return true;
        }
    }

    let config_root = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        });

    if let Some(root) = config_root {
        for dir in ["gtk-4.0", "gtk-3.0"] {
            let ini_path = root.join(dir).join("settings.ini");
            if let Ok(contents) = fs::read_to_string(ini_path) {
                if let Some(disabled) = parse_gtk_animations_disabled(&contents) {
                    return disabled;
                }
            }
        }
    }

    false
}

#[must_use]
pub fn parse_lang_lcid(locale: &str) -> u16 {
    let lower = locale.trim().to_ascii_lowercase();
    if lower.starts_with("tr") {
        0x041F
    } else if lower.starts_with("en") {
        0x0409
    } else {
        0
    }
}

/// Detects the UI locale ID from `LC_ALL`, `LC_MESSAGES`, or `LANG`.
///
/// Recognizes `tr` (`0x041F`) and `en` (`0x0409`) prefixes; returns `0` for other locales.
#[must_use]
pub fn system_ui_lcid() -> u16 {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(val) = std::env::var_os(var) {
            let s = val.to_string_lossy();
            let lcid = parse_lang_lcid(&s);
            if lcid != 0 {
                return lcid;
            }
        }
    }
    0
}

/// Reads the fixed four-part version of an executable (not applicable to Linux binaries).
///
/// # Errors
///
/// Always returns [`PlatformError::Unavailable`] on Linux.
pub fn executable_file_version(_path: &Path) -> Result<[u16; 4], PlatformError> {
    Err(PlatformError::Unavailable {
        operation: "executable_file_version",
    })
}

#[must_use]
pub fn install_file_drop() -> Option<Receiver<Vec<PathBuf>>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_meminfo_total_mb() {
        let sample = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
";
        assert_eq!(parse_proc_meminfo_total_mb(sample), Some(16000));
        assert_eq!(parse_proc_meminfo_total_mb("MemFree: 100 kB\n"), None);
        assert_eq!(parse_proc_meminfo_total_mb("MemTotal: 0 kB\n"), None);
    }

    #[test]
    fn parses_gtk_settings_animations_flag() {
        let disabled = "[Settings]\ngtk-enable-animations = 0\n";
        assert_eq!(parse_gtk_animations_disabled(disabled), Some(true));

        let enabled = "[Settings]\ngtk-enable-animations=true\n";
        assert_eq!(parse_gtk_animations_disabled(enabled), Some(false));

        assert_eq!(parse_gtk_animations_disabled("[Settings]\n"), None);

        let wrong_section = "[Other]\ngtk-enable-animations = 0\n[Settings]\n";
        assert_eq!(parse_gtk_animations_disabled(wrong_section), None);
    }

    #[test]
    fn maps_locale_strings_to_lcid() {
        assert_eq!(parse_lang_lcid("tr_TR.UTF-8"), 0x041F);
        assert_eq!(parse_lang_lcid("en_US.UTF-8"), 0x0409);
        assert_eq!(parse_lang_lcid("C"), 0);
    }
}
