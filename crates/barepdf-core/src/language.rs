use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Language {
    #[default]
    System,
    English,
    Turkish,
    Spanish,
}

impl Language {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::English => "en",
            Self::Turkish => "tr",
            Self::Spanish => "es",
        }
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::System => "System Default",
            Self::English => "English",
            Self::Turkish => "Türkçe",
            Self::Spanish => "Español",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolvedLanguage {
    English,
    Turkish,
    Spanish,
}

impl ResolvedLanguage {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Turkish => "tr",
            Self::Spanish => "es",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_codes_and_display_names_match_expected_values() {
        assert_eq!(Language::default(), Language::System);
        assert_eq!(Language::System.code(), "system");
        assert_eq!(Language::English.code(), "en");
        assert_eq!(Language::Turkish.code(), "tr");
        assert_eq!(Language::Spanish.code(), "es");
        assert_eq!(Language::System.display_name(), "System Default");
        assert_eq!(Language::English.display_name(), "English");
        assert_eq!(Language::Turkish.display_name(), "Türkçe");
        assert_eq!(Language::Spanish.display_name(), "Español");
        assert_eq!(ResolvedLanguage::English.code(), "en");
        assert_eq!(ResolvedLanguage::Turkish.code(), "tr");
        assert_eq!(ResolvedLanguage::Spanish.code(), "es");
    }

    #[test]
    fn language_serde_round_trips() {
        for lang in [
            Language::System,
            Language::English,
            Language::Turkish,
            Language::Spanish,
        ] {
            let json = serde_json::to_string(&lang).expect("serialize language");
            let parsed: Language = serde_json::from_str(&json).expect("deserialize language");
            assert_eq!(parsed, lang);
        }
    }
}
