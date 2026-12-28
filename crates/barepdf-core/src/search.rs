use std::borrow::Cow;
use std::ops::Range;

use crate::types::{GlyphRect, PageIndex, PageTextGeometry};

pub type SearchCancellationToken = crate::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    text: String,
    folded_needle: String,
    match_case: bool,
    whole_word: bool,
}

/// Borrowed counterpart to [`SearchQuery`] that matches against page text geometry
/// without cloning or taking ownership of the caller's query `String`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQueryRef<'a> {
    text: &'a str,
    folded_needle: Cow<'a, str>,
    match_case: bool,
    whole_word: bool,
}

impl SearchQuery {
    #[must_use]
    pub fn new(text: impl Into<String>, match_case: bool, whole_word: bool) -> Option<Self> {
        let text = text.into();
        if text.is_empty() {
            None
        } else {
            let folded_needle = if match_case {
                String::new()
            } else {
                fold_query_text(&text)
            };
            Some(Self {
                text,
                folded_needle,
                match_case,
                whole_word,
            })
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub const fn match_case(&self) -> bool {
        self.match_case
    }

    #[must_use]
    pub const fn whole_word(&self) -> bool {
        self.whole_word
    }

    #[must_use]
    pub fn as_ref(&self) -> SearchQueryRef<'_> {
        SearchQueryRef {
            text: &self.text,
            folded_needle: Cow::Borrowed(&self.folded_needle),
            match_case: self.match_case,
            whole_word: self.whole_word,
        }
    }

    #[must_use]
    pub fn find_in_geometry(&self, geom: &PageTextGeometry) -> Vec<Range<u32>> {
        self.as_ref().find_in_geometry(geom)
    }
}

impl<'a> SearchQueryRef<'a> {
    #[must_use]
    pub fn new(text: &'a str, match_case: bool, whole_word: bool) -> Option<Self> {
        if text.is_empty() {
            None
        } else {
            let folded_needle = if match_case {
                Cow::Borrowed("")
            } else {
                Cow::Owned(fold_query_text(text))
            };
            Some(Self {
                text,
                folded_needle,
                match_case,
                whole_word,
            })
        }
    }

    #[must_use]
    pub const fn text(&self) -> &'a str {
        self.text
    }

    #[must_use]
    pub const fn match_case(&self) -> bool {
        self.match_case
    }

    #[must_use]
    pub const fn whole_word(&self) -> bool {
        self.whole_word
    }

    #[must_use]
    pub fn find_in_geometry(&self, geom: &PageTextGeometry) -> Vec<Range<u32>> {
        if geom.glyphs.is_empty() {
            return Vec::new();
        }

        let needle: &str = if self.match_case {
            self.text
        } else {
            self.folded_needle.as_ref()
        };
        if needle.is_empty() {
            return Vec::new();
        }

        let mut matches = Vec::new();
        let mut haystack = String::with_capacity(geom.glyphs.len());
        let mut byte_to_glyph = Vec::with_capacity(geom.glyphs.len() + 1);
        let mut encode_buf = [0u8; 4];

        for (i, glyph) in geom.glyphs.iter().enumerate() {
            let glyph_idx = u32::try_from(i).unwrap_or(u32::MAX);
            if self.match_case {
                let encoded = glyph.ch.encode_utf8(&mut encode_buf);
                byte_to_glyph.extend(std::iter::repeat_n(glyph_idx, encoded.len()));
                haystack.push_str(encoded);
            } else {
                let start_len = haystack.len();
                push_lower_char(&mut haystack, glyph.ch, &mut encode_buf);
                let added_bytes = haystack.len() - start_len;
                byte_to_glyph.extend(std::iter::repeat_n(glyph_idx, added_bytes));
            }
        }
        byte_to_glyph.push(u32::try_from(geom.glyphs.len()).unwrap_or(u32::MAX));

        let mut start_idx = 0;
        while let Some(tail) = haystack.get(start_idx..) {
            let Some(match_idx) = tail.find(needle) else {
                break;
            };
            let absolute_match_idx = start_idx + match_idx;
            let end_match_idx = absolute_match_idx + needle.len();

            if let (Some(&glyph_start), Some(&glyph_end)) = (
                byte_to_glyph.get(absolute_match_idx),
                byte_to_glyph.get(end_match_idx),
            ) {
                let mut is_whole_word = true;
                if self.whole_word {
                    let prev_char_alphanumeric = glyph_start
                        .checked_sub(1)
                        .and_then(|idx| usize::try_from(idx).ok())
                        .and_then(|idx| geom.glyphs.get(idx))
                        .is_some_and(|glyph| glyph.ch.is_alphanumeric());

                    let next_char_alphanumeric = usize::try_from(glyph_end)
                        .ok()
                        .and_then(|idx| geom.glyphs.get(idx))
                        .is_some_and(|glyph| glyph.ch.is_alphanumeric());

                    if prev_char_alphanumeric || next_char_alphanumeric {
                        is_whole_word = false;
                    }
                }

                if is_whole_word {
                    matches.push(glyph_start..glyph_end);
                }
            }

            let step = haystack
                .get(absolute_match_idx..)
                .and_then(|slice| slice.chars().next())
                .map_or(1, char::len_utf8);
            start_idx = absolute_match_idx + step;
        }

        matches
    }
}

fn fold_query_text(text: &str) -> String {
    let mut buf = String::with_capacity(text.len());
    let mut encode_buf = [0u8; 4];
    for ch in text.chars() {
        push_lower_char(&mut buf, ch, &mut encode_buf);
    }
    buf
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchMatch {
    pub page_index: PageIndex,
    pub match_index_in_doc: usize,
    pub char_range: Range<u32>,
    pub glyph_boxes: Vec<GlyphRect>,
}

fn push_lower_char(out: &mut String, c: char, buf: &mut [u8; 4]) {
    match c {
        'I' => out.push('ı'),
        'İ' => out.push('i'),
        c => {
            for lower in c.to_lowercase() {
                out.push_str(lower.encode_utf8(buf));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_in_geometry_handles_turkish_and_unicode_without_glyph_string_allocations() {
        let text = "İstanbul Iğdır Straße";
        let glyphs = text
            .chars()
            .enumerate()
            .map(|(i, ch)| GlyphRect {
                x: f32::from(u16::try_from(i).unwrap_or(u16::MAX)),
                y: 0.0,
                width: 1.0,
                height: 1.0,
                ch,
            })
            .collect();
        let geom = PageTextGeometry {
            page_index: PageIndex::zero(),
            glyphs,
            links: Vec::new(),
        };

        let q_tr = SearchQuery::new("ığdır".to_string(), false, true).unwrap();
        assert_eq!(q_tr.find_in_geometry(&geom), vec![9..14]);

        let q_ist = SearchQuery::new("istanbul".to_string(), false, true).unwrap();
        assert_eq!(q_ist.find_in_geometry(&geom), vec![0..8]);
    }

    #[test]
    fn find_in_geometry_reuses_precomputed_needle_across_pages() {
        let make_geom = |page: u32, text: &str| PageTextGeometry {
            page_index: PageIndex::try_from_raw(page).unwrap(),
            glyphs: text
                .chars()
                .enumerate()
                .map(|(i, ch)| GlyphRect {
                    x: f32::from(u16::try_from(i).unwrap_or(u16::MAX)),
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                    ch,
                })
                .collect(),
            links: Vec::new(),
        };

        let pages = [
            make_geom(0, "İSTANBUL ve İzmir"),
            make_geom(1, "Ankara'dan istanbul'a"),
            make_geom(2, "Eşleşme yok"),
        ];

        let q_insensitive = SearchQuery::new("İstanbul".to_string(), false, false).unwrap();
        assert_eq!(q_insensitive.find_in_geometry(&pages[0]), vec![0..8]);
        assert_eq!(q_insensitive.find_in_geometry(&pages[1]), vec![11..19]);
        assert_eq!(
            q_insensitive.find_in_geometry(&pages[2]),
            Vec::<Range<u32>>::new()
        );

        let q_sensitive = SearchQuery::new("istanbul".to_string(), true, false).unwrap();
        assert_eq!(
            q_sensitive.find_in_geometry(&pages[0]),
            Vec::<Range<u32>>::new()
        );
        assert_eq!(q_sensitive.find_in_geometry(&pages[1]), vec![11..19]);
        assert_eq!(
            q_sensitive.find_in_geometry(&pages[2]),
            Vec::<Range<u32>>::new()
        );
    }

    #[test]
    fn search_query_ref_and_getters_match_owned_query_without_cloning() {
        assert!(SearchQueryRef::new("", false, false).is_none());
        let owned = SearchQuery::new("İstanbul", false, true).unwrap();
        assert_eq!(owned.text(), "İstanbul");
        assert!(!owned.match_case());
        assert!(owned.whole_word());

        let borrowed_text = String::from("İstanbul");
        let borrowed = SearchQueryRef::new(&borrowed_text, false, true).unwrap();
        assert_eq!(borrowed.text(), borrowed_text.as_str());
        assert!(!borrowed.match_case());
        assert!(borrowed.whole_word());

        let geom = PageTextGeometry {
            page_index: PageIndex::zero(),
            glyphs: "İstanbul ve istanbulca"
                .chars()
                .enumerate()
                .map(|(i, ch)| GlyphRect {
                    x: f32::from(u16::try_from(i).unwrap_or(u16::MAX)),
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                    ch,
                })
                .collect(),
            links: Vec::new(),
        };
        assert_eq!(
            borrowed.find_in_geometry(&geom),
            owned.find_in_geometry(&geom)
        );
        assert_eq!(borrowed.find_in_geometry(&geom), vec![0..8]);
    }
}
