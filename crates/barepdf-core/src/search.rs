use std::ops::Range;

use crate::types::{GlyphRect, PageIndex, PageTextGeometry};

pub type SearchCancellationToken = crate::CancellationToken;

pub struct SearchQuery {
    pub text: String,
    folded_needle: String,
    pub match_case: bool,
    pub whole_word: bool,
}

impl SearchQuery {
    #[must_use]
    pub fn new(text: String, match_case: bool, whole_word: bool) -> Option<Self> {
        if text.is_empty() {
            None
        } else {
            let folded_needle = if match_case {
                String::new()
            } else {
                let mut buf = String::with_capacity(text.len());
                let mut encode_buf = [0u8; 4];
                for ch in text.chars() {
                    push_lower_char(&mut buf, ch, &mut encode_buf);
                }
                buf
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
    pub fn find_in_geometry(&self, geom: &PageTextGeometry) -> Vec<Range<u32>> {
        let mut matches = Vec::new();

        if geom.glyphs.is_empty() {
            return matches;
        }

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

        let needle: &str = if self.match_case {
            &self.text
        } else {
            &self.folded_needle
        };
        if needle.is_empty() {
            return matches;
        }

        let mut start_idx = 0;
        while let Some(match_idx) = haystack[start_idx..].find(needle) {
            let absolute_match_idx = start_idx + match_idx;
            let end_match_idx = absolute_match_idx + needle.len();

            let glyph_start = byte_to_glyph[absolute_match_idx];
            let glyph_end = byte_to_glyph[end_match_idx];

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

            start_idx = absolute_match_idx
                + haystack[absolute_match_idx..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
        }

        matches
    }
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
}
