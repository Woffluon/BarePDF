use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use crate::types::{
    deserialize_clamped_page_index, PageIndex, ReadingDirection, ViewingMode, ZoomMode,
};
use crate::{MAX_OPEN_TABS, MAX_RECENT_FILES};
use serde::{Deserialize, Serialize};

use crate::language::Language;

pub const MAX_CUSTOM_THEMES: usize = 24;
pub const MAX_CUSTOM_THEME_JSON_BYTES: usize = 65_536;
pub const CUSTOM_THEME_JSON_SCHEMA_VERSION: u32 = 1;
const MAX_CUSTOM_THEME_NAME_CHARS: usize = 64;
const MAX_CUSTOM_THEME_ID_CHARS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DocumentSession {
    pub path: PathBuf,
    #[serde(deserialize_with = "deserialize_clamped_page_index")]
    pub page_index: PageIndex,
    pub scroll_y: f32,
    pub zoom_mode: ZoomMode,
    #[serde(default)]
    pub bookmarks: Vec<BookmarkEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BookmarkEntry {
    #[serde(deserialize_with = "deserialize_clamped_page_index")]
    pub page_index: PageIndex,
    pub title: String,
    pub created_unix: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
    Sepia,
    Midnight,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CustomThemeImportError {
    #[error("theme JSON exceeds {MAX_CUSTOM_THEME_JSON_BYTES} byte limit")]
    PayloadTooLarge,
    #[error("invalid theme JSON: {0}")]
    InvalidJson(String),
    #[error("unsupported theme JSON schema version: {0}")]
    UnsupportedVersion(u64),
    #[error("invalid hex color for '{field}'")]
    InvalidColor { field: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomThemeProfile {
    pub id: String,
    pub name: String,
    pub is_dark: bool,
    pub base_preset: ThemeMode,
    pub canvas: String,
    pub toolbar: String,
    pub sidebar: String,
    pub layer: String,
    pub accent: String,
    pub text: String,
    pub text_muted: String,
    pub stroke: String,
    pub window: Option<String>,
    pub layer_elevated: Option<String>,
    pub control: Option<String>,
    pub divider: Option<String>,
    pub info: Option<String>,
    pub success: Option<String>,
    pub warning: Option<String>,
    pub danger: Option<String>,
}

impl Default for CustomThemeProfile {
    fn default() -> Self {
        Self::from_preset(ThemeMode::Dark, "custom-1", "Custom Theme")
    }
}

impl CustomThemeProfile {
    pub const CORE_SLOT_COUNT: usize = 8;
    pub const TOTAL_SLOT_COUNT: usize = 16;

    #[must_use]
    pub fn from_preset(mode: ThemeMode, id: impl Into<String>, name: impl Into<String>) -> Self {
        let (is_dark, canvas, toolbar, sidebar, layer, accent, text, text_muted, stroke) =
            preset_core_palette(mode);
        Self {
            id: sanitize_id_text(&id.into()),
            name: sanitize_name_text(&name.into()),
            is_dark,
            base_preset: mode,
            canvas: canvas.to_string(),
            toolbar: toolbar.to_string(),
            sidebar: sidebar.to_string(),
            layer: layer.to_string(),
            accent: accent.to_string(),
            text: text.to_string(),
            text_muted: text_muted.to_string(),
            stroke: stroke.to_string(),
            window: None,
            layer_elevated: None,
            control: None,
            divider: None,
            info: None,
            success: None,
            warning: None,
            danger: None,
        }
    }

    pub fn sanitize(&mut self) {
        self.id = sanitize_id_text(&self.id);
        if self.id.is_empty() {
            self.id = generate_custom_theme_id();
        }
        self.name = sanitize_name_text(&self.name);
        if self.name.is_empty() {
            self.name = "Custom Theme".to_string();
        }

        let fallback = preset_core_palette(self.base_preset);
        self.canvas = normalize_hex_color(&self.canvas).unwrap_or_else(|| fallback.1.to_string());
        self.toolbar = normalize_hex_color(&self.toolbar).unwrap_or_else(|| fallback.2.to_string());
        self.sidebar = normalize_hex_color(&self.sidebar).unwrap_or_else(|| fallback.3.to_string());
        self.layer = normalize_hex_color(&self.layer).unwrap_or_else(|| fallback.4.to_string());
        self.accent = normalize_hex_color(&self.accent).unwrap_or_else(|| fallback.5.to_string());
        self.text = normalize_hex_color(&self.text).unwrap_or_else(|| fallback.6.to_string());
        self.text_muted =
            normalize_hex_color(&self.text_muted).unwrap_or_else(|| fallback.7.to_string());
        self.stroke = normalize_hex_color(&self.stroke).unwrap_or_else(|| fallback.8.to_string());

        for slot in [
            &mut self.window,
            &mut self.layer_elevated,
            &mut self.control,
            &mut self.divider,
            &mut self.info,
            &mut self.success,
            &mut self.warning,
            &mut self.danger,
        ] {
            *slot = slot.as_deref().and_then(normalize_hex_color);
        }
    }

    #[must_use]
    pub fn slot_hex(&self, slot: usize) -> Option<&str> {
        match slot {
            0 => Some(self.canvas.as_str()),
            1 => Some(self.toolbar.as_str()),
            2 => Some(self.sidebar.as_str()),
            3 => Some(self.layer.as_str()),
            4 => Some(self.accent.as_str()),
            5 => Some(self.text.as_str()),
            6 => Some(self.text_muted.as_str()),
            7 => Some(self.stroke.as_str()),
            8 => self.window.as_deref(),
            9 => self.layer_elevated.as_deref(),
            10 => self.control.as_deref(),
            11 => self.divider.as_deref(),
            12 => self.info.as_deref(),
            13 => self.success.as_deref(),
            14 => self.warning.as_deref(),
            15 => self.danger.as_deref(),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_slot_override(&self, slot: usize) -> bool {
        (Self::CORE_SLOT_COUNT..Self::TOTAL_SLOT_COUNT).contains(&slot)
            && self.slot_hex(slot).is_some()
    }

    #[must_use]
    pub fn resolved_slot_rgb(&self, slot: usize) -> (u8, u8, u8) {
        if let Some(rgb) = self.slot_hex(slot).and_then(parse_hex_rgb) {
            return rgb;
        }
        let fallback = preset_core_palette(self.base_preset);
        let core = |idx: usize, default_hex: &str| -> (u8, u8, u8) {
            self.slot_hex(idx)
                .and_then(parse_hex_rgb)
                .or_else(|| parse_hex_rgb(default_hex))
                .unwrap_or((128, 128, 128))
        };
        let canvas = core(0, fallback.1);
        let toolbar = core(1, fallback.2);
        let sidebar = core(2, fallback.3);
        let layer = core(3, fallback.4);
        let accent = core(4, fallback.5);
        let text = core(5, fallback.6);
        let text_muted = core(6, fallback.7);
        let stroke = core(7, fallback.8);

        match slot {
            0 => canvas,
            1 => toolbar,
            2 => sidebar,
            4 => accent,
            5 => text,
            6 => text_muted,
            7 => stroke,
            8 => blend_rgb(canvas, toolbar, 0.5),
            9 => {
                if self.is_dark {
                    blend_rgb(layer, (255, 255, 255), 0.04)
                } else {
                    blend_rgb(layer, (255, 255, 255), 0.5)
                }
            }
            10 => {
                if self.is_dark {
                    blend_rgb(layer, (255, 255, 255), 0.025)
                } else {
                    blend_rgb(layer, toolbar, 0.25)
                }
            }
            11 => blend_rgb(stroke, toolbar, 0.35),
            12 => match (self.is_dark, self.base_preset) {
                (true, ThemeMode::Midnight) => (125, 211, 252),
                (true, _) => (96, 205, 255),
                (false, ThemeMode::Sepia) => (29, 93, 140),
                (false, _) => (11, 102, 195),
            },
            13 => match (self.is_dark, self.base_preset) {
                (true, ThemeMode::Midnight) => (74, 222, 128),
                (true, _) => (84, 209, 130),
                (false, ThemeMode::Sepia) => (44, 107, 53),
                (false, _) => (16, 124, 65),
            },
            14 => match (self.is_dark, self.base_preset) {
                (true, ThemeMode::Midnight) => (246, 176, 66),
                (true, _) => (245, 185, 66),
                (false, ThemeMode::Sepia) => (143, 79, 0),
                (false, _) => (154, 91, 0),
            },
            15 => match (self.is_dark, self.base_preset) {
                (true, ThemeMode::Midnight) => (251, 113, 133),
                (true, _) => (255, 142, 153),
                (false, ThemeMode::Sepia) => (179, 38, 30),
                (false, _) => (196, 43, 28),
            },
            _ => layer,
        }
    }

    #[must_use]
    pub fn resolved_slot_hex(&self, slot: usize) -> String {
        format_hex_rgb(self.resolved_slot_rgb(slot))
    }

    #[must_use]
    pub fn resolved_accent_content_rgb(&self) -> (u8, u8, u8) {
        optimal_contrast_fg(self.resolved_slot_rgb(4))
    }

    pub fn set_slot_hex(&mut self, slot: usize, raw_hex: &str) -> bool {
        let Some(hex) = normalize_hex_color(raw_hex) else {
            return false;
        };
        match slot {
            0 => self.canvas = hex,
            1 => self.toolbar = hex,
            2 => self.sidebar = hex,
            3 => self.layer = hex,
            4 => self.accent = hex,
            5 => self.text = hex,
            6 => self.text_muted = hex,
            7 => self.stroke = hex,
            8 => self.window = Some(hex),
            9 => self.layer_elevated = Some(hex),
            10 => self.control = Some(hex),
            11 => self.divider = Some(hex),
            12 => self.info = Some(hex),
            13 => self.success = Some(hex),
            14 => self.warning = Some(hex),
            15 => self.danger = Some(hex),
            _ => return false,
        }
        true
    }

    pub fn reset_slot(&mut self, slot: usize) -> bool {
        let fallback = preset_core_palette(self.base_preset);
        match slot {
            0 => self.canvas = fallback.1.to_string(),
            1 => self.toolbar = fallback.2.to_string(),
            2 => self.sidebar = fallback.3.to_string(),
            3 => self.layer = fallback.4.to_string(),
            4 => self.accent = fallback.5.to_string(),
            5 => self.text = fallback.6.to_string(),
            6 => self.text_muted = fallback.7.to_string(),
            7 => self.stroke = fallback.8.to_string(),
            8 => self.window = None,
            9 => self.layer_elevated = None,
            10 => self.control = None,
            11 => self.divider = None,
            12 => self.info = None,
            13 => self.success = None,
            14 => self.warning = None,
            15 => self.danger = None,
            _ => return false,
        }
        true
    }

    pub fn reset_to_preset(&mut self) {
        let reset = Self::from_preset(self.base_preset, self.id.clone(), self.name.clone());
        *self = reset;
    }
}

#[allow(clippy::type_complexity)]
const fn preset_core_palette(
    mode: ThemeMode,
) -> (
    bool,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
) {
    match mode {
        ThemeMode::System | ThemeMode::Light => (
            false, "#e3e5e8", "#f8f9fa", "#f3f4f6", "#ffffff", "#f69423", "#18191b", "#4a4e57",
            "#d4d7dd",
        ),
        ThemeMode::Dark => (
            true, "#141414", "#252526", "#1f1f20", "#2b2b2b", "#f69423", "#f4f4f5", "#b8b8be",
            "#3e3e42",
        ),
        ThemeMode::Sepia => (
            false, "#e2d4ba", "#f5ecd9", "#efe4ce", "#faf3e3", "#b8560b", "#2b1e12", "#634d36",
            "#cfc0a4",
        ),
        ThemeMode::Midnight => (
            true, "#090e17", "#162032", "#111928", "#182336", "#4eb8f7", "#e8eef7", "#9cb0cc",
            "#2c3d5c",
        ),
    }
}

#[must_use]
pub fn normalize_hex_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(format!("#{}", hex.to_ascii_lowercase())),
        3 => {
            let mut chars = hex.chars();
            let r = chars.next()?.to_ascii_lowercase();
            let g = chars.next()?.to_ascii_lowercase();
            let b = chars.next()?.to_ascii_lowercase();
            Some(format!("#{r}{r}{g}{g}{b}{b}"))
        }
        _ => None,
    }
}

#[must_use]
pub fn parse_hex_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let normalized = normalize_hex_color(raw)?;
    let hex = normalized.strip_prefix('#')?;
    let r = u8::from_str_radix(hex.get(0..2)?, 16).ok()?;
    let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
    let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
    Some((r, g, b))
}

#[must_use]
pub fn format_hex_rgb(rgb: (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2)
}

#[must_use]
pub fn rgb_to_hsv(red: u8, green: u8, blue: u8) -> (f32, f32, f32) {
    let rf = f32::from(red) / 255.0;
    let gf = f32::from(green) / 255.0;
    let bf = f32::from(blue) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;

    let val = max;
    let sat = if max <= 1e-6 { 0.0 } else { delta / max };
    let mut hue = if delta <= 1e-6 {
        0.0
    } else if (max - rf).abs() <= 1e-6 {
        60.0 * ((gf - bf) / delta).rem_euclid(6.0)
    } else if (max - gf).abs() <= 1e-6 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    if hue < 0.0 {
        hue += 360.0;
    }
    if hue >= 360.0 {
        hue = 0.0;
    }
    (hue, sat, val)
}

#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Clamped RGB float values in 0.0..=255.0 always fit losslessly in u8"
)]
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let hue = if h.is_finite() {
        h.rem_euclid(360.0)
    } else {
        0.0
    };
    let sat = if s.is_finite() {
        s.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let val = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };

    let chroma = val * sat;
    let secondary = chroma * (1.0 - ((hue / 60.0).rem_euclid(2.0) - 1.0).abs());
    let offset = val - chroma;
    let sector = (hue / 60.0).floor() as i32;
    let (r1, g1, b1) = match sector {
        0 => (chroma, secondary, 0.0),
        1 => (secondary, chroma, 0.0),
        2 => (0.0, chroma, secondary),
        3 => (0.0, secondary, chroma),
        4 => (secondary, 0.0, chroma),
        _ => (chroma, 0.0, secondary),
    };
    let to_u8 =
        |channel: f32| -> u8 { ((channel + offset) * 255.0).round().clamp(0.0, 255.0) as u8 };
    (to_u8(r1), to_u8(g1), to_u8(b1))
}

#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Blended channel values stay within 0.0..=255.0"
)]
fn blend_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        (f32::from(x) + (f32::from(y) - f32::from(x)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

fn relative_luminance(rgb: (u8, u8, u8)) -> f64 {
    let linearize = |c: u8| -> f64 {
        let s = f64::from(c) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linearize(rgb.0) + 0.7152 * linearize(rgb.1) + 0.0722 * linearize(rgb.2)
}

#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    reason = "Contrast ratio is in 1.0..=21.0 and safely fits in f32"
)]
pub fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let lighter = la.max(lb);
    let darker = la.min(lb);
    ((lighter + 0.05) / (darker + 0.05)) as f32
}

#[must_use]
pub fn optimal_contrast_fg(bg: (u8, u8, u8)) -> (u8, u8, u8) {
    let light_fg = (255, 255, 255);
    let dark_fg = (17, 17, 17);
    if contrast_ratio(bg, light_fg) >= contrast_ratio(bg, dark_fg) {
        light_fg
    } else {
        dark_fg
    }
}

#[must_use]
pub fn make_unique_custom_theme_id(existing: &[CustomThemeProfile], preferred: &str) -> String {
    let base = sanitize_id_text(preferred);
    let base = if base.is_empty() {
        "custom-theme".to_string()
    } else {
        base
    };
    if !existing.iter().any(|p| p.id == base) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let suffix_str = format!("-{suffix}");
        let max_prefix = MAX_CUSTOM_THEME_ID_CHARS.saturating_sub(suffix_str.len());
        let prefix: String = base.chars().take(max_prefix).collect();
        let candidate = format!("{prefix}{suffix_str}");
        if !existing.iter().any(|p| p.id == candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn generate_custom_theme_id() -> String {
    let mut raw = uuid::Uuid::new_v4().simple().to_string();
    raw.truncate(12);
    format!("custom-{raw}")
}

fn sanitize_id_text(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(MAX_CUSTOM_THEME_ID_CHARS)
        .collect()
}

fn sanitize_name_text(raw: &str) -> String {
    raw.trim()
        .chars()
        .take(MAX_CUSTOM_THEME_NAME_CHARS)
        .collect()
}

fn theme_mode_wire_name(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::System => "System",
        ThemeMode::Light => "Light",
        ThemeMode::Dark => "Dark",
        ThemeMode::Sepia => "Sepia",
        ThemeMode::Midnight => "Midnight",
    }
}

fn parse_theme_mode_wire(raw: &str) -> Option<ThemeMode> {
    match raw {
        "System" => Some(ThemeMode::System),
        "Light" => Some(ThemeMode::Light),
        "Dark" => Some(ThemeMode::Dark),
        "Sepia" => Some(ThemeMode::Sepia),
        "Midnight" => Some(ThemeMode::Midnight),
        _ => None,
    }
}

fn push_json_escaped(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_opt_json_string(out: &mut String, value: Option<&str>) {
    match value {
        Some(text) => push_json_escaped(out, text),
        None => out.push_str("null"),
    }
}

#[must_use]
pub fn export_custom_theme_json(profile: &CustomThemeProfile) -> String {
    let mut sanitized = profile.clone();
    sanitized.sanitize();

    let mut out = String::with_capacity(512);
    out.push_str("{\n");
    let _ = writeln!(
        out,
        "  \"schema_version\": {CUSTOM_THEME_JSON_SCHEMA_VERSION},"
    );
    out.push_str("  \"theme\": {\n");
    let fields: [(&str, Option<&str>); 17] = [
        (
            "base_preset",
            Some(theme_mode_wire_name(sanitized.base_preset)),
        ),
        ("canvas", Some(&sanitized.canvas)),
        ("toolbar", Some(&sanitized.toolbar)),
        ("sidebar", Some(&sanitized.sidebar)),
        ("layer", Some(&sanitized.layer)),
        ("accent", Some(&sanitized.accent)),
        ("text", Some(&sanitized.text)),
        ("text_muted", Some(&sanitized.text_muted)),
        ("stroke", Some(&sanitized.stroke)),
        ("window", sanitized.window.as_deref()),
        ("layer_elevated", sanitized.layer_elevated.as_deref()),
        ("control", sanitized.control.as_deref()),
        ("divider", sanitized.divider.as_deref()),
        ("info", sanitized.info.as_deref()),
        ("success", sanitized.success.as_deref()),
        ("warning", sanitized.warning.as_deref()),
        ("danger", sanitized.danger.as_deref()),
    ];

    out.push_str("    \"id\": ");
    push_json_escaped(&mut out, &sanitized.id);
    out.push_str(",\n");
    out.push_str("    \"name\": ");
    push_json_escaped(&mut out, &sanitized.name);
    out.push_str(",\n");
    let _ = writeln!(out, "    \"is_dark\": {},", sanitized.is_dark);

    for (idx, (key, value)) in fields.iter().enumerate() {
        out.push_str("    ");
        push_json_escaped(&mut out, key);
        out.push_str(": ");
        push_opt_json_string(&mut out, *value);
        if idx + 1 < fields.len() {
            out.push(',');
        }
        out.push('\n');
    }

    out.push_str("  }\n}\n");
    out
}

fn parse_theme_profile_entries(
    theme_entries: &[(String, JsonValue)],
) -> Result<CustomThemeProfile, CustomThemeImportError> {
    let id = match find_json_field(theme_entries, "id") {
        Some(JsonValue::String(s)) => {
            let clean = sanitize_id_text(s);
            if clean.is_empty() {
                generate_custom_theme_id()
            } else {
                clean
            }
        }
        None => generate_custom_theme_id(),
        Some(_) => {
            return Err(CustomThemeImportError::InvalidJson(
                "'id' must be a string".into(),
            ))
        }
    };

    let name = match find_json_field(theme_entries, "name") {
        Some(JsonValue::String(s)) => {
            let clean = sanitize_name_text(s);
            if clean.is_empty() {
                "Imported Theme".to_string()
            } else {
                clean
            }
        }
        None => "Imported Theme".to_string(),
        Some(_) => {
            return Err(CustomThemeImportError::InvalidJson(
                "'name' must be a string".into(),
            ))
        }
    };

    let is_dark = match find_json_field(theme_entries, "is_dark") {
        Some(JsonValue::Bool(b)) => *b,
        None => false,
        Some(_) => {
            return Err(CustomThemeImportError::InvalidJson(
                "'is_dark' must be a boolean".into(),
            ))
        }
    };

    let base_preset = match find_json_field(theme_entries, "base_preset") {
        Some(JsonValue::String(s)) => parse_theme_mode_wire(s).ok_or_else(|| {
            CustomThemeImportError::InvalidJson(format!("unknown base_preset '{s}'"))
        })?,
        None => {
            if is_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }
        }
        Some(_) => {
            return Err(CustomThemeImportError::InvalidJson(
                "'base_preset' must be a string".into(),
            ))
        }
    };

    let req_color = |field: &'static str| -> Result<String, CustomThemeImportError> {
        let Some(JsonValue::String(raw_hex)) = find_json_field(theme_entries, field) else {
            return Err(CustomThemeImportError::InvalidColor { field });
        };
        normalize_hex_color(raw_hex).ok_or(CustomThemeImportError::InvalidColor { field })
    };

    let opt_color = |field: &'static str| -> Result<Option<String>, CustomThemeImportError> {
        match find_json_field(theme_entries, field) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(JsonValue::String(raw_hex)) => normalize_hex_color(raw_hex)
                .map(Some)
                .ok_or(CustomThemeImportError::InvalidColor { field }),
            Some(_) => Err(CustomThemeImportError::InvalidColor { field }),
        }
    };

    Ok(CustomThemeProfile {
        id,
        name,
        is_dark,
        base_preset,
        canvas: req_color("canvas")?,
        toolbar: req_color("toolbar")?,
        sidebar: req_color("sidebar")?,
        layer: req_color("layer")?,
        accent: req_color("accent")?,
        text: req_color("text")?,
        text_muted: req_color("text_muted")?,
        stroke: req_color("stroke")?,
        window: opt_color("window")?,
        layer_elevated: opt_color("layer_elevated")?,
        control: opt_color("control")?,
        divider: opt_color("divider")?,
        info: opt_color("info")?,
        success: opt_color("success")?,
        warning: opt_color("warning")?,
        danger: opt_color("danger")?,
    })
}

/// Parses and validates a versioned custom theme JSON payload.
///
/// # Errors
///
/// Returns [`CustomThemeImportError`] if the payload exceeds size limits, has invalid JSON syntax,
/// uses an unsupported schema version, or contains invalid hex colors.
pub fn import_custom_theme_json(raw: &str) -> Result<CustomThemeProfile, CustomThemeImportError> {
    if raw.len() > MAX_CUSTOM_THEME_JSON_BYTES {
        return Err(CustomThemeImportError::PayloadTooLarge);
    }

    let mut parser = MiniJsonParser::new(raw);
    let root = parser.parse_document()?;
    let JsonValue::Object(root_entries) = root else {
        return Err(CustomThemeImportError::InvalidJson(
            "root value must be a JSON object".into(),
        ));
    };

    let version_val = find_json_field(&root_entries, "schema_version")
        .ok_or_else(|| CustomThemeImportError::InvalidJson("missing 'schema_version'".into()))?;
    let JsonValue::Uint(version) = version_val else {
        return Err(CustomThemeImportError::InvalidJson(
            "'schema_version' must be a non-negative integer".into(),
        ));
    };
    if *version != u64::from(CUSTOM_THEME_JSON_SCHEMA_VERSION) {
        return Err(CustomThemeImportError::UnsupportedVersion(*version));
    }

    let theme_val = find_json_field(&root_entries, "theme")
        .ok_or_else(|| CustomThemeImportError::InvalidJson("missing 'theme' object".into()))?;
    let JsonValue::Object(theme_entries) = theme_val else {
        return Err(CustomThemeImportError::InvalidJson(
            "'theme' must be a JSON object".into(),
        ));
    };

    parse_theme_profile_entries(theme_entries)
}

enum JsonValue {
    Null,
    Bool(bool),
    Uint(u64),
    OtherNumber,
    String(String),
    Array,
    Object(Vec<(String, JsonValue)>),
}

fn find_json_field<'a>(entries: &'a [(String, JsonValue)], key: &str) -> Option<&'a JsonValue> {
    entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

struct MiniJsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    node_count: usize,
}

impl<'a> MiniJsonParser<'a> {
    const MAX_DEPTH: usize = 16;
    const MAX_OBJECT_ENTRIES: usize = 64;
    const MAX_ARRAY_ITEMS: usize = 64;
    const MAX_NODES: usize = 256;

    const fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            node_count: 0,
        }
    }

    fn parse_document(&mut self) -> Result<JsonValue, CustomThemeImportError> {
        self.skip_ws();
        let val = self.parse_value(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(CustomThemeImportError::InvalidJson(
                "unexpected trailing data".into(),
            ));
        }
        Ok(val)
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Result<u8, CustomThemeImportError> {
        let b =
            self.bytes.get(self.pos).copied().ok_or_else(|| {
                CustomThemeImportError::InvalidJson("unexpected end of JSON".into())
            })?;
        self.pos += 1;
        Ok(b)
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, CustomThemeImportError> {
        if depth > Self::MAX_DEPTH {
            return Err(CustomThemeImportError::InvalidJson(
                "JSON nesting depth limit exceeded".into(),
            ));
        }
        self.node_count = self.node_count.saturating_add(1);
        if self.node_count > Self::MAX_NODES {
            return Err(CustomThemeImportError::InvalidJson(
                "JSON node count limit exceeded".into(),
            ));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => self.expect_literal(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.expect_literal(b"false", JsonValue::Bool(false)),
            Some(b'n') => self.expect_literal(b"null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(b) => Err(CustomThemeImportError::InvalidJson(format!(
                "unexpected byte '{}'",
                b as char
            ))),
            None => Err(CustomThemeImportError::InvalidJson(
                "unexpected end of JSON".into(),
            )),
        }
    }

    fn expect_literal(
        &mut self,
        lit: &[u8],
        val: JsonValue,
    ) -> Result<JsonValue, CustomThemeImportError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(CustomThemeImportError::InvalidJson(
                "invalid literal".into(),
            ))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, CustomThemeImportError> {
        self.next_byte()?; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(CustomThemeImportError::InvalidJson(
                    "expected object key string".into(),
                ));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.next_byte()? != b':' {
                return Err(CustomThemeImportError::InvalidJson(
                    "expected ':' after key".into(),
                ));
            }
            let value = self.parse_value(depth)?;
            if entries.len() >= Self::MAX_OBJECT_ENTRIES {
                return Err(CustomThemeImportError::InvalidJson(
                    "JSON object entry limit exceeded".into(),
                ));
            }
            entries.push((key, value));
            self.skip_ws();
            match self.next_byte()? {
                b',' => {}
                b'}' => break,
                _ => {
                    return Err(CustomThemeImportError::InvalidJson(
                        "expected ',' or '}' in object".into(),
                    ))
                }
            }
        }
        Ok(JsonValue::Object(entries))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, CustomThemeImportError> {
        self.next_byte()?; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array);
        }
        let mut item_count = 0usize;
        loop {
            if item_count >= Self::MAX_ARRAY_ITEMS {
                return Err(CustomThemeImportError::InvalidJson(
                    "JSON array item limit exceeded".into(),
                ));
            }
            let _ = self.parse_value(depth)?;
            item_count += 1;
            self.skip_ws();
            match self.next_byte()? {
                b',' => {}
                b']' => break,
                _ => {
                    return Err(CustomThemeImportError::InvalidJson(
                        "expected ',' or ']' in array".into(),
                    ))
                }
            }
        }
        Ok(JsonValue::Array)
    }

    fn parse_string(&mut self) -> Result<String, CustomThemeImportError> {
        if self.next_byte()? != b'"' {
            return Err(CustomThemeImportError::InvalidJson("expected '\"'".into()));
        }
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(&b) = self.bytes.get(self.pos) {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            if self.pos > start {
                let slice = self
                    .bytes
                    .get(start..self.pos)
                    .and_then(|s| std::str::from_utf8(s).ok())
                    .ok_or_else(|| {
                        CustomThemeImportError::InvalidJson("invalid UTF-8 in string".into())
                    })?;
                out.push_str(slice);
            }
            match self.next_byte()? {
                b'"' => break,
                b'\\' => match self.next_byte()? {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{08}'),
                    b'f' => out.push('\u{0C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.next_byte()? != b'\\' || self.next_byte()? != b'u' {
                                return Err(CustomThemeImportError::InvalidJson(
                                    "unpaired high surrogate".into(),
                                ));
                            }
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(CustomThemeImportError::InvalidJson(
                                    "invalid low surrogate".into(),
                                ));
                            }
                            let combined = 0x10000
                                + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(combined).ok_or_else(|| {
                                CustomThemeImportError::InvalidJson("invalid unicode scalar".into())
                            })?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(u32::from(code)).ok_or_else(|| {
                                CustomThemeImportError::InvalidJson("invalid unicode scalar".into())
                            })?;
                            out.push(ch);
                        }
                    }
                    _ => {
                        return Err(CustomThemeImportError::InvalidJson(
                            "invalid escape sequence".into(),
                        ))
                    }
                },
                _ => {
                    return Err(CustomThemeImportError::InvalidJson(
                        "unescaped control character in string".into(),
                    ))
                }
            }
        }
        Ok(out)
    }

    fn parse_hex4(&mut self) -> Result<u16, CustomThemeImportError> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .and_then(|s| std::str::from_utf8(s).ok())
            .ok_or_else(|| CustomThemeImportError::InvalidJson("incomplete \\u escape".into()))?;
        self.pos += 4;
        u16::from_str_radix(slice, 16)
            .map_err(|_| CustomThemeImportError::InvalidJson("invalid hex in \\u escape".into()))
    }

    fn parse_number(&mut self) -> Result<JsonValue, CustomThemeImportError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(CustomThemeImportError::InvalidJson("invalid number".into()));
            }
        }
        let mut is_uint = !matches!(self.bytes.get(start), Some(b'-'));
        if self.peek() == Some(b'.') {
            is_uint = false;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(CustomThemeImportError::InvalidJson(
                    "invalid number fraction".into(),
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_uint = false;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(CustomThemeImportError::InvalidJson(
                    "invalid number exponent".into(),
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if is_uint {
            if let Some(slice) = self
                .bytes
                .get(start..self.pos)
                .and_then(|s| std::str::from_utf8(s).ok())
            {
                if let Ok(val) = slice.parse::<u64>() {
                    return Ok(JsonValue::Uint(val));
                }
            }
        }
        Ok(JsonValue::OtherNumber)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // Persisted user preference flags map 1:1 to JSON configuration keys.
pub struct UserPreferences {
    pub language: Language,
    pub theme: ThemeMode,
    pub viewing_mode: ViewingMode,
    pub reading_direction: ReadingDirection,
    pub zoom_mode: ZoomMode,
    #[serde(deserialize_with = "deserialize_max_recent_files")]
    pub max_recent_files: usize,
    #[serde(deserialize_with = "deserialize_recent_files")]
    pub recent_files: Vec<String>,
    pub last_window_x: Option<i32>,
    pub last_window_y: Option<i32>,
    pub last_window_width: u32,
    pub last_window_height: u32,
    pub sidebar_visible: bool,
    pub update_checks_enabled: Option<bool>,
    pub last_update_check_unix: Option<u64>,
    pub active_tab_index: usize,
    #[serde(deserialize_with = "deserialize_open_tabs")]
    pub open_tabs: Vec<DocumentSession>,
    pub paper_tint: u8,
    pub invert_colors: bool,
    pub welcome_manifesto_seen: bool,
    pub onboarding_tour_seen: bool,
    pub window_maximized: bool,
    #[serde(deserialize_with = "deserialize_custom_themes")]
    pub custom_themes: Vec<CustomThemeProfile>,
    pub active_custom_theme_id: Option<String>,
}

pub type AppPreferences = UserPreferences;

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            language: Language::System,
            theme: ThemeMode::System,
            viewing_mode: ViewingMode::ContinuousVertical,
            reading_direction: ReadingDirection::LeftToRight,
            zoom_mode: ZoomMode::FitWidth,
            max_recent_files: MAX_RECENT_FILES,
            recent_files: Vec::new(),
            last_window_x: None,
            last_window_y: None,
            last_window_width: 1100,
            last_window_height: 800,
            sidebar_visible: true,
            update_checks_enabled: None,
            last_update_check_unix: None,
            active_tab_index: 0,
            open_tabs: Vec::new(),
            paper_tint: 0,
            invert_colors: false,
            welcome_manifesto_seen: false,
            onboarding_tour_seen: false,
            window_maximized: true,
            custom_themes: Vec::new(),
            active_custom_theme_id: None,
        }
    }
}

impl UserPreferences {
    #[must_use]
    pub fn active_custom_theme(&self) -> Option<&CustomThemeProfile> {
        let active_id = self.active_custom_theme_id.as_deref()?;
        self.custom_themes.iter().find(|t| t.id == active_id)
    }

    pub fn active_custom_theme_mut(&mut self) -> Option<&mut CustomThemeProfile> {
        let active_id = self.active_custom_theme_id.as_deref()?;
        self.custom_themes.iter_mut().find(|t| t.id == active_id)
    }

    pub fn add_recent_file(&mut self, file_path: String) {
        self.max_recent_files = self.max_recent_files.min(MAX_RECENT_FILES);
        self.recent_files.retain(|p| p != &file_path);
        self.recent_files.insert(0, file_path);
        if self.recent_files.len() > self.max_recent_files {
            self.recent_files.truncate(self.max_recent_files);
        }
    }

    /// Clamps persisted collections (`recent_files`, `open_tabs`, `custom_themes`) and indices
    /// (`max_recent_files`, `active_tab_index`, `paper_tint`) to product resource limits.
    pub fn sanitize_bounds(&mut self) {
        self.max_recent_files = self.max_recent_files.min(MAX_RECENT_FILES);
        self.recent_files.truncate(self.max_recent_files);
        self.open_tabs.truncate(MAX_OPEN_TABS);
        if self.open_tabs.is_empty() {
            self.active_tab_index = 0;
        } else if self.active_tab_index >= self.open_tabs.len() {
            self.active_tab_index = self.open_tabs.len() - 1;
        }
        if self.paper_tint > 3 {
            self.paper_tint = 0;
        }
        self.custom_themes.truncate(MAX_CUSTOM_THEMES);
        let mut seen_ids = HashSet::new();
        for idx in 0..self.custom_themes.len() {
            self.custom_themes[idx].sanitize();
            let current_id = self.custom_themes[idx].id.clone();
            if !seen_ids.insert(current_id.clone()) {
                let unique = make_unique_custom_theme_id(&self.custom_themes[..idx], &current_id);
                seen_ids.insert(unique.clone());
                self.custom_themes[idx].id = unique;
            }
        }
        if let Some(ref active_id) = self.active_custom_theme_id {
            if !self.custom_themes.iter().any(|t| t.id == *active_id) {
                self.active_custom_theme_id = None;
            }
        }
    }
}

fn deserialize_custom_themes<'de, D>(deserializer: D) -> Result<Vec<CustomThemeProfile>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut themes = Vec::<CustomThemeProfile>::deserialize(deserializer)?;
    themes.truncate(MAX_CUSTOM_THEMES);
    Ok(themes)
}

fn deserialize_max_recent_files<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(usize::deserialize(deserializer)?.min(MAX_RECENT_FILES))
}

fn deserialize_recent_files<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut recent_files = Vec::<String>::deserialize(deserializer)?;
    recent_files.truncate(MAX_RECENT_FILES);
    Ok(recent_files)
}

fn deserialize_open_tabs<'de, D>(deserializer: D) -> Result<Vec<DocumentSession>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut open_tabs = Vec::<DocumentSession>::deserialize(deserializer)?;
    open_tabs.truncate(MAX_OPEN_TABS);
    Ok(open_tabs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_files_are_unique_and_bounded() {
        let mut preferences = UserPreferences {
            max_recent_files: 2,
            ..UserPreferences::default()
        };
        preferences.add_recent_file("one.pdf".into());
        preferences.add_recent_file("two.pdf".into());
        preferences.add_recent_file("one.pdf".into());
        preferences.add_recent_file("three.pdf".into());
        assert_eq!(preferences.recent_files, vec!["three.pdf", "one.pdf"]);
    }

    #[test]
    fn sanitize_bounds_truncates_collections_and_clamps_active_tab_index() {
        let session = DocumentSession {
            path: PathBuf::from("doc.pdf"),
            page_index: PageIndex::zero(),
            scroll_y: 0.0,
            zoom_mode: ZoomMode::FitWidth,
            bookmarks: Vec::new(),
        };
        let mut preferences = UserPreferences {
            max_recent_files: MAX_RECENT_FILES + 50,
            recent_files: (0..(MAX_RECENT_FILES + 5))
                .map(|i| format!("file_{i}.pdf"))
                .collect(),
            open_tabs: vec![session; MAX_OPEN_TABS + 5],
            active_tab_index: MAX_OPEN_TABS + 10,
            ..UserPreferences::default()
        };

        preferences.sanitize_bounds();

        assert_eq!(preferences.max_recent_files, MAX_RECENT_FILES);
        assert_eq!(preferences.recent_files.len(), MAX_RECENT_FILES);
        assert_eq!(preferences.open_tabs.len(), MAX_OPEN_TABS);
        assert_eq!(preferences.active_tab_index, MAX_OPEN_TABS - 1);

        preferences.open_tabs.clear();
        preferences.active_tab_index = 5;
        preferences.sanitize_bounds();
        assert_eq!(preferences.active_tab_index, 0);
    }

    #[test]
    fn legacy_preferences_default_to_efficient_ui() {
        let preferences = UserPreferences::default();
        let legacy_preferences: UserPreferences = serde_json::from_str("{}").unwrap();

        assert_eq!(preferences.paper_tint, 0);
        assert_eq!(preferences.open_tabs, []);
        assert!(!preferences.welcome_manifesto_seen);
        assert!(!legacy_preferences.welcome_manifesto_seen);
    }

    #[test]
    fn legacy_enhanced_ui_key_is_ignored() {
        let json = r#"{"enhanced_ui": true, "sidebar_visible": false}"#;
        let preferences: UserPreferences = serde_json::from_str(json).expect("legacy prefs load");
        assert!(!preferences.sidebar_visible);
    }

    #[test]
    fn invert_colors_defaults_to_false_and_serializes() {
        let preferences = UserPreferences::default();
        assert!(!preferences.invert_colors);

        // Deserializing empty JSON object should default invert_colors to false
        let deserialized: UserPreferences = serde_json::from_str("{}").unwrap();
        assert!(!deserialized.invert_colors);

        // Deserializing with invert_colors: true
        let deserialized_true: UserPreferences =
            serde_json::from_str(r#"{"invert_colors":true}"#).unwrap();
        assert!(deserialized_true.invert_colors);

        // Serializing with invert_colors: true
        let prefs = UserPreferences {
            invert_colors: true,
            ..UserPreferences::default()
        };
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""invert_colors":true"#));
    }

    #[test]
    fn window_maximized_defaults_to_true_and_persists() {
        let preferences = UserPreferences::default();
        assert!(preferences.window_maximized);

        // Deserializing empty JSON object should default window_maximized to true
        let deserialized: UserPreferences = serde_json::from_str("{}").unwrap();
        assert!(deserialized.window_maximized);

        // Deserializing with window_maximized: false
        let deserialized_false: UserPreferences =
            serde_json::from_str(r#"{"window_maximized":false}"#).unwrap();
        assert!(!deserialized_false.window_maximized);

        // Serializing with window_maximized: false
        let prefs = UserPreferences {
            window_maximized: false,
            ..UserPreferences::default()
        };
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(json.contains(r#""window_maximized":false"#));
    }

    #[test]
    fn window_position_and_onboarding_tour_default_and_round_trip() {
        let defaults = UserPreferences::default();
        assert_eq!(defaults.last_window_x, None);
        assert_eq!(defaults.last_window_y, None);
        assert!(!defaults.onboarding_tour_seen);

        // Legacy JSON missing new fields deserializes cleanly via #[serde(default)].
        let legacy_json = r#"{
            "last_window_width": 1280,
            "last_window_height": 720,
            "window_maximized": false,
            "welcome_manifesto_seen": true
        }"#;
        let legacy: UserPreferences = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.last_window_x, None);
        assert_eq!(legacy.last_window_y, None);
        assert_eq!(legacy.last_window_width, 1280);
        assert_eq!(legacy.last_window_height, 720);
        assert!(!legacy.window_maximized);
        assert!(legacy.welcome_manifesto_seen);
        assert!(!legacy.onboarding_tour_seen);

        // Round-trip including negative multi-monitor coordinates and onboarding_tour_seen = true.
        let custom = UserPreferences {
            last_window_x: Some(-1440),
            last_window_y: Some(120),
            last_window_width: 1040,
            last_window_height: 720,
            window_maximized: false,
            onboarding_tour_seen: true,
            ..UserPreferences::default()
        };
        let serialized = serde_json::to_string(&custom).unwrap();
        let restored: UserPreferences = serde_json::from_str(&serialized).unwrap();
        assert_eq!(restored.last_window_x, Some(-1440));
        assert_eq!(restored.last_window_y, Some(120));
        assert_eq!(restored.last_window_width, 1040);
        assert_eq!(restored.last_window_height, 720);
        assert!(!restored.window_maximized);
        assert!(restored.onboarding_tour_seen);
    }

    #[test]
    fn document_session_and_bookmark_page_index_clamp_oversized_json_values() {
        let json = format!(
            r#"{{
                "open_tabs": [{{
                    "path": "test.pdf",
                    "page_index": {},
                    "scroll_y": 12.5,
                    "zoom_mode": "FitWidth",
                    "bookmarks": [{{
                        "page_index": {},
                        "title": "Far",
                        "created_unix": 100
                    }}]
                }}]
            }}"#,
            crate::MAX_DOCUMENT_PAGES + 10,
            u32::MAX
        );
        let prefs: UserPreferences = serde_json::from_str(&json).expect("deserializes with clamp");
        assert_eq!(prefs.open_tabs.len(), 1);
        let max_page = PageIndex::clamped_from_raw(crate::MAX_DOCUMENT_PAGES - 1);
        assert_eq!(prefs.open_tabs[0].page_index, max_page);
        assert_eq!(prefs.open_tabs[0].bookmarks[0].page_index, max_page);

        let serialized = serde_json::to_string(&prefs.open_tabs[0]).expect("serializes");
        assert!(serialized.contains(&format!(r#""page_index":{}"#, max_page.get())));
    }

    #[test]
    fn theme_mode_serde_roundtrip_and_legacy_compatibility() {
        let legacy_default: UserPreferences = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy_default.theme, ThemeMode::System);

        let cases = [
            (r#"{"theme":"System"}"#, ThemeMode::System),
            (r#"{"theme":"Light"}"#, ThemeMode::Light),
            (r#"{"theme":"Dark"}"#, ThemeMode::Dark),
            (r#"{"theme":"Sepia"}"#, ThemeMode::Sepia),
            (r#"{"theme":"Midnight"}"#, ThemeMode::Midnight),
        ];

        for (json, expected) in cases {
            let loaded: UserPreferences = serde_json::from_str(json).expect("deserializes theme");
            assert_eq!(loaded.theme, expected);

            let serialized = serde_json::to_string(&loaded).expect("serializes theme");
            let restored: UserPreferences =
                serde_json::from_str(&serialized).expect("roundtrips theme");
            assert_eq!(restored.theme, expected);
        }
    }

    #[test]
    fn hex_and_hsv_color_utilities_roundtrip_and_validate() {
        assert_eq!(normalize_hex_color(" #F69423 "), Some("#f69423".into()));
        assert_eq!(normalize_hex_color("abc"), Some("#aabbcc".into()));
        assert_eq!(normalize_hex_color("#12345"), None);
        assert_eq!(normalize_hex_color("zzzzzz"), None);

        assert_eq!(parse_hex_rgb("#f69423"), Some((246, 148, 35)));
        assert_eq!(format_hex_rgb((246, 148, 35)), "#f69423");

        for rgb in [
            (255, 0, 0),
            (0, 255, 0),
            (0, 0, 255),
            (246, 148, 35),
            (78, 184, 247),
            (255, 255, 255),
            (0, 0, 0),
            (128, 128, 128),
        ] {
            let (h, s, v) = rgb_to_hsv(rgb.0, rgb.1, rgb.2);
            let back = hsv_to_rgb(h, s, v);
            assert!(
                (i16::from(rgb.0) - i16::from(back.0)).abs() <= 1
                    && (i16::from(rgb.1) - i16::from(back.1)).abs() <= 1
                    && (i16::from(rgb.2) - i16::from(back.2)).abs() <= 1,
                "HSV roundtrip mismatch for {rgb:?} -> ({h}, {s}, {v}) -> {back:?}"
            );
        }
        assert_eq!(hsv_to_rgb(f32::NAN, f32::INFINITY, -1.0), (0, 0, 0));

        let bw = contrast_ratio((255, 255, 255), (0, 0, 0));
        assert!((bw - 21.0).abs() < 0.05);
        assert_eq!(optimal_contrast_fg((246, 148, 35)), (17, 17, 17));
        assert_eq!(optimal_contrast_fg((18, 24, 38)), (255, 255, 255));
    }

    #[test]
    fn custom_theme_profile_presets_slots_and_overrides_behave_cleanly() {
        let mut dark = CustomThemeProfile::from_preset(ThemeMode::Dark, "my-dark", "My Dark");
        assert!(dark.is_dark);
        assert_eq!(dark.canvas, "#141414");
        assert_eq!(dark.accent, "#f69423");
        assert!(!dark.is_slot_override(8));

        // Advanced slot resolves deterministically when Auto (None)
        let auto_window = dark.resolved_slot_hex(8);
        assert!(parse_hex_rgb(&auto_window).is_some());

        // Overriding an advanced slot marks it overridden and resets cleanly back to Auto
        assert!(dark.set_slot_hex(8, "#102030"));
        assert!(dark.is_slot_override(8));
        assert_eq!(dark.resolved_slot_hex(8), "#102030");
        assert!(dark.reset_slot(8));
        assert!(!dark.is_slot_override(8));
        assert_eq!(dark.resolved_slot_hex(8), auto_window);

        // Invalid hex or out-of-range slot returns false
        assert!(!dark.set_slot_hex(0, "invalid"));
        assert!(!dark.set_slot_hex(16, "#ffffff"));
        assert!(!dark.reset_slot(16));

        // Core modification + reset_to_preset restores preset core and clears overrides
        assert!(dark.set_slot_hex(4, "#112233"));
        assert!(dark.set_slot_hex(15, "#ff0000"));
        dark.reset_to_preset();
        assert_eq!(dark.accent, "#f69423");
        assert!(!dark.is_slot_override(15));
    }

    #[test]
    fn custom_theme_json_export_import_roundtrips_and_validates() {
        #[derive(Deserialize)]
        struct EnvelopeCheck {
            schema_version: u32,
            theme: CustomThemeProfile,
        }
        let mut profile =
            CustomThemeProfile::from_preset(ThemeMode::Midnight, "nord-1", "Nord \"Blue\"\nPro");
        assert!(profile.set_slot_hex(8, "#0b111c"));
        let json = export_custom_theme_json(&profile);

        // Must also deserialize identically with serde_json
        let serde_parsed: EnvelopeCheck = serde_json::from_str(&json).unwrap();
        assert_eq!(
            serde_parsed.schema_version,
            CUSTOM_THEME_JSON_SCHEMA_VERSION
        );
        assert_eq!(serde_parsed.theme, profile);

        let imported = import_custom_theme_json(&json).unwrap();
        assert_eq!(imported, profile);

        // Rejects oversized payload
        let oversized = " ".repeat(MAX_CUSTOM_THEME_JSON_BYTES + 1);
        assert_eq!(
            import_custom_theme_json(&oversized),
            Err(CustomThemeImportError::PayloadTooLarge)
        );

        // Rejects unsupported schema version
        let bad_ver = json.replace("\"schema_version\": 1", "\"schema_version\": 99");
        assert_eq!(
            import_custom_theme_json(&bad_ver),
            Err(CustomThemeImportError::UnsupportedVersion(99))
        );

        // Rejects invalid color
        let bad_color = json.replace("#4eb8f7", "not-a-hex");
        assert_eq!(
            import_custom_theme_json(&bad_color),
            Err(CustomThemeImportError::InvalidColor { field: "accent" })
        );
    }

    #[test]
    fn custom_theme_json_rejects_excessive_entries_array_items_and_nodes() {
        let too_many_keys = format!(
            "{{{}}}",
            (0..65)
                .map(|i| format!("\"k{i}\":0"))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(matches!(
            import_custom_theme_json(&too_many_keys),
            Err(CustomThemeImportError::InvalidJson(_))
        ));

        let too_many_items = format!(
            "{{\"schema_version\":1,\"a\":[{}]}}",
            std::iter::repeat_n("0", 65).collect::<Vec<_>>().join(",")
        );
        assert!(matches!(
            import_custom_theme_json(&too_many_items),
            Err(CustomThemeImportError::InvalidJson(_))
        ));

        // 10 objects each containing 30 entries -> 300+ total nodes, each object <= 64 entries.
        let inner = (0..30)
            .map(|i| format!("\"f{i}\":0"))
            .collect::<Vec<_>>()
            .join(",");
        let too_many_nodes = format!(
            "{{{}}}",
            (0..10)
                .map(|i| format!("\"o{i}\":{{{inner}}}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(matches!(
            import_custom_theme_json(&too_many_nodes),
            Err(CustomThemeImportError::InvalidJson(_))
        ));
    }

    #[test]
    fn user_preferences_sanitize_bounds_caps_custom_themes_and_clears_dangling_active_id() {
        let mut prefs = UserPreferences {
            paper_tint: 99,
            active_custom_theme_id: Some("missing-id".into()),
            custom_themes: (0..(MAX_CUSTOM_THEMES + 5))
                .map(|_| CustomThemeProfile::from_preset(ThemeMode::Sepia, "dup", "Dup"))
                .collect(),
            ..UserPreferences::default()
        };
        prefs.custom_themes[0].canvas = "bad-hex".into();

        prefs.sanitize_bounds();

        assert_eq!(prefs.paper_tint, 0);
        assert_eq!(prefs.custom_themes.len(), MAX_CUSTOM_THEMES);
        assert_eq!(prefs.active_custom_theme_id, None);
        assert_eq!(prefs.custom_themes[0].canvas, "#e2d4ba");
        let unique_ids: HashSet<&str> = prefs.custom_themes.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(unique_ids.len(), MAX_CUSTOM_THEMES);

        // Legacy config without custom_themes still loads cleanly
        let legacy: UserPreferences =
            serde_json::from_str(r#"{"theme":"Midnight","paper_tint":2}"#).unwrap();
        assert_eq!(legacy.custom_themes, []);
        assert_eq!(legacy.active_custom_theme_id, None);
        assert_eq!(legacy.paper_tint, 2);
    }
}
