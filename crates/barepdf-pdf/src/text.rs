use std::fmt::Write as _;

use barepdf_core::PageIndex;

pub(crate) fn plain_text(pages: &[(PageIndex, String)]) -> String {
    let separator_len = pages.len().saturating_sub(1).saturating_mul(2);
    let text_len = pages
        .iter()
        .map(|(_, text)| text.trim().len())
        .sum::<usize>();
    let mut output =
        String::with_capacity(text_len.saturating_add(separator_len).saturating_add(1));
    for (position, (_, text)) in pages.iter().enumerate() {
        if position != 0 {
            output.push_str("\n\n");
        }
        output.push_str(text.trim());
    }
    output.push('\n');
    output
}

pub(crate) fn markdown(pages: &[(PageIndex, String)]) -> String {
    const COMMENT_PREFIX: &str = "<!-- Page ";
    const COMMENT_SUFFIX: &str = " -->\n\n";
    const SEPARATOR: &str = "\n\n---\n\n";

    let separator_len = pages
        .len()
        .saturating_sub(1)
        .saturating_mul(SEPARATOR.len());
    let pages_len = pages
        .iter()
        .map(|(page_index, text)| {
            let digits = page_index
                .get()
                .checked_add(1)
                .unwrap_or_else(|| page_index.get())
                .checked_ilog10()
                .map_or(1, |d| d as usize + 1);
            COMMENT_PREFIX
                .len()
                .saturating_add(digits)
                .saturating_add(COMMENT_SUFFIX.len())
                .saturating_add(text.trim().len())
        })
        .sum::<usize>();
    let mut output =
        String::with_capacity(pages_len.saturating_add(separator_len).saturating_add(1));
    for (position, (page_index, text)) in pages.iter().enumerate() {
        if position != 0 {
            output.push_str(SEPARATOR);
        }
        let _ = write!(output, "{COMMENT_PREFIX}{page_index}{COMMENT_SUFFIX}");
        output.push_str(text.trim());
    }
    output.push('\n');
    output
}

#[cfg(test)]
mod tests {
    use super::{markdown, plain_text};
    use barepdf_core::PageIndex;

    #[test]
    fn plain_text_formats_without_intermediate_vec() {
        assert_eq!(plain_text(&[]), "\n");

        let pages = [
            (PageIndex::zero(), "  First page  \n".to_string()),
            (
                PageIndex::try_from_raw(9).unwrap(),
                "\tTenth page ".to_string(),
            ),
        ];
        let out = plain_text(&pages);
        assert_eq!(out, "First page\n\nTenth page\n");
        assert_eq!(out.capacity(), out.len());
    }

    #[test]
    fn markdown_preallocates_exact_output_size() {
        assert_eq!(markdown(&[]), "\n");

        let pages = [
            (PageIndex::zero(), "  Alpha  ".to_string()),
            (PageIndex::try_from_raw(9).unwrap(), "  Beta\n".to_string()),
        ];
        let out = markdown(&pages);
        assert_eq!(
            out,
            "<!-- Page 1 -->\n\nAlpha\n\n---\n\n<!-- Page 10 -->\n\nBeta\n"
        );
        assert_eq!(out.capacity(), out.len());
    }
}
