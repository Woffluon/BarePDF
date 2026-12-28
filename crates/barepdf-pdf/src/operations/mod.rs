mod annotations;
mod compress;
mod helpers;
mod images;
mod merge;
mod page_edit;
mod split_extract;
#[cfg(test)]
mod tests;

use std::path::Path;

pub(crate) use annotations::write_annotations_to_pdfium_doc;
pub use images::ImagePageSizing;

pub struct PdfOperationInput<'a> {
    pub(super) path: &'a Path,
    pub(super) password: Option<&'a str>,
}

impl<'a> PdfOperationInput<'a> {
    #[must_use]
    pub const fn new(path: &'a Path, password: Option<&'a str>) -> Self {
        Self { path, password }
    }
}

pub struct PdfOperations;
