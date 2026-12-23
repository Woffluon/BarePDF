use barepdf_core::{PageCount, PageIndex};
use std::num::{NonZeroU16, NonZeroU64};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Copies(NonZeroU16);

impl Copies {
    pub const MAX: u16 = 99;

    /// # Errors
    ///
    /// Returns [`PrintError::InvalidCopies`] unless `copies` is in `1..=99`.
    pub fn new(copies: u16) -> Result<Self, PrintError> {
        NonZeroU16::new(copies)
            .filter(|copies| copies.get() <= Self::MAX)
            .map(Self)
            .ok_or(PrintError::InvalidCopies(copies))
    }

    #[must_use]
    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

impl Default for Copies {
    fn default() -> Self {
        Self(NonZeroU16::MIN)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPrinter {
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrintOrientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

impl PrintOrientation {
    #[must_use]
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Portrait,
            2 => Self::Landscape,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrintDuplex {
    #[default]
    OneSided,
    TwoSidedLongEdge,
    TwoSidedShortEdge,
}

impl PrintDuplex {
    #[must_use]
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::TwoSidedLongEdge,
            2 => Self::TwoSidedShortEdge,
            _ => Self::OneSided,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintRange {
    pages: Vec<PageIndex>,
}

impl PrintRange {
    /// Creates a sorted, deduplicated range from arbitrary pages belonging to `page_count`.
    ///
    /// # Errors
    ///
    /// Returns [`PrintError::InvalidRange`] if `pages` is empty or contains out-of-bounds indices.
    pub fn from_pages(
        mut pages: Vec<PageIndex>,
        page_count: PageCount,
    ) -> Result<Self, PrintError> {
        if pages.is_empty() {
            return Err(PrintError::InvalidRange);
        }
        pages.sort_unstable();
        pages.dedup();
        if pages.iter().any(|p| p.get() >= page_count.get()) {
            return Err(PrintError::InvalidRange);
        }
        Ok(Self { pages })
    }

    /// Creates an inclusive contiguous range whose indices belong to `page_count`.
    ///
    /// # Errors
    ///
    /// Returns [`PrintError::InvalidRange`] for reversed or out-of-bounds ranges.
    pub fn new(
        first: PageIndex,
        last: PageIndex,
        page_count: PageCount,
    ) -> Result<Self, PrintError> {
        if first <= last && last.get() < page_count.get() {
            let pages = (first.get()..=last.get())
                .map(PageIndex::try_from_raw)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| PrintError::InvalidRange)?;
            Ok(Self { pages })
        } else {
            Err(PrintError::InvalidRange)
        }
    }

    #[must_use]
    pub fn all(page_count: PageCount) -> Self {
        let pages = (0..page_count.get())
            .filter_map(PageIndex::checked_new)
            .collect();
        Self { pages }
    }

    #[must_use]
    pub fn first(&self) -> Option<PageIndex> {
        self.pages.first().copied()
    }

    #[must_use]
    pub fn last(&self) -> Option<PageIndex> {
        self.pages.last().copied()
    }

    pub fn pages(&self) -> impl Iterator<Item = PageIndex> + '_ {
        self.pages.iter().copied()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.pages.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PrintJobId(NonZeroU64);

impl PrintJobId {
    #[must_use]
    pub const fn new(id: u64) -> Option<Self> {
        match NonZeroU64::new(id) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrintPage<'a> {
    width: u32,
    height: u32,
    bgra: &'a [u8],
}

impl<'a> PrintPage<'a> {
    /// Validates a tightly packed, 32-bit BGRA raster page.
    ///
    /// # Errors
    ///
    /// Returns [`PrintError::InvalidPage`] for zero dimensions, arithmetic overflow, or a byte
    /// length other than `width * height * 4`.
    pub fn new(width: u32, height: u32, bgra: &'a [u8]) -> Result<Self, PrintError> {
        let expected = usize::try_from(width)
            .ok()
            .and_then(|width| {
                usize::try_from(height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4));
        if width == 0 || height == 0 || expected != Some(bgra.len()) {
            return Err(PrintError::InvalidPage);
        }
        Ok(Self {
            width,
            height,
            bgra,
        })
    }

    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn bgra(self) -> &'a [u8] {
        self.bgra
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrintError {
    #[error("invalid print copy count: {0}")]
    InvalidCopies(u16),
    #[error("invalid print page range")]
    InvalidRange,
    #[error("invalid print page bitmap")]
    InvalidPage,
    #[error("invalid print DPI: {0}")]
    InvalidDpi(u16),
    #[error("print dialog failed with code {0}")]
    Dialog(u32),
    #[error("print operation {operation} failed with code {code}")]
    Platform { operation: &'static str, code: u32 },
    #[error("invalid printer sink state")]
    InvalidState,
    #[error("printing is unavailable on this system")]
    Unavailable,
}

pub trait PrinterSink: Send {
    fn job_id(&self) -> PrintJobId;
    fn target_dpi(&self) -> u16;

    /// # Errors
    ///
    /// Returns an error when the platform cannot start the spool document.
    fn begin(&mut self, title: &str) -> Result<(), PrintError>;

    /// # Errors
    ///
    /// Returns an error when the platform cannot spool the page.
    fn write_page(&mut self, page: PrintPage<'_>) -> Result<(), PrintError>;

    /// # Errors
    ///
    /// Returns an error when the platform cannot finish the spool document.
    fn finish(self: Box<Self>) -> Result<(), PrintError>;
}

pub struct PrintSelection<S> {
    pub sink: S,
    pub range: PrintRange,
    pub copies: Copies,
}

pub trait PrinterDialog {
    type Sink: PrinterSink;

    /// Shows the platform printer chooser. User cancellation returns `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns an error when the native dialog fails or returns invalid settings.
    fn select(
        &mut self,
        job_id: PrintJobId,
        page_count: PageCount,
    ) -> Result<Option<PrintSelection<Self::Sink>>, PrintError>;
}

#[cfg(test)]
mod tests {
    use super::{Copies, PrintError, PrintJobId, PrintPage, PrintRange, PrinterSink};
    use barepdf_core::{PageCount, PageIndex};

    #[test]
    fn copies_accepts_only_one_through_ninety_nine() {
        assert_eq!(Copies::new(1).map(Copies::get), Ok(1));
        assert_eq!(Copies::new(99).map(Copies::get), Ok(99));
        assert_eq!(Copies::new(0), Err(PrintError::InvalidCopies(0)));
        assert_eq!(Copies::new(100), Err(PrintError::InvalidCopies(100)));
    }

    #[test]
    fn range_rejects_reverse_and_out_of_document_indices() {
        let page_count = PageCount::new(3).unwrap();
        let one = PageIndex::checked_new(1).unwrap();
        let three = PageIndex::checked_new(3).unwrap();
        assert!(PrintRange::new(one, PageIndex::zero(), page_count).is_err());
        assert!(PrintRange::new(PageIndex::zero(), three, page_count).is_err());
        assert_eq!(
            PrintRange::all(page_count)
                .pages()
                .map(PageIndex::get)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn print_range_from_pages_validates_sorts_deduplicates_and_iterates() {
        let page_count = PageCount::new(5).unwrap();
        let p1 = PageIndex::checked_new(1).unwrap();
        let p3 = PageIndex::checked_new(3).unwrap();
        let p5 = PageIndex::checked_new(5).unwrap();
        let p99 = PageIndex::checked_new(99).unwrap();

        // Empty pages (error)
        assert_eq!(
            PrintRange::from_pages(vec![], page_count),
            Err(PrintError::InvalidRange)
        );

        // Out-of-bounds pages (error)
        assert_eq!(
            PrintRange::from_pages(vec![p5], page_count),
            Err(PrintError::InvalidRange)
        );
        assert_eq!(
            PrintRange::from_pages(vec![PageIndex::zero(), p99], page_count),
            Err(PrintError::InvalidRange)
        );

        // Out-of-order and duplicates: sorted, deduplicated
        let range = PrintRange::from_pages(vec![p3, p1, p3, PageIndex::zero(), p1], page_count)
            .expect("valid arbitrary page list");

        assert_eq!(range.len(), 3);
        assert!(!range.is_empty());
        assert_eq!(range.first(), Some(PageIndex::zero()));
        assert_eq!(range.last(), Some(p3));
        assert_eq!(
            range.pages().map(PageIndex::get).collect::<Vec<_>>(),
            vec![0, 1, 3]
        );

        // Contiguous range compatibility
        let contiguous = PrintRange::new(p1, p3, page_count).expect("valid contiguous range");
        assert_eq!(contiguous.len(), 3);
        assert!(!contiguous.is_empty());
        assert_eq!(contiguous.first(), Some(p1));
        assert_eq!(contiguous.last(), Some(p3));
        assert_eq!(
            contiguous.pages().map(PageIndex::get).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn page_requires_exact_bgra_storage() {
        let bytes = [0_u8; 16];
        assert!(PrintPage::new(2, 2, &bytes).is_ok());
        assert_eq!(
            PrintPage::new(2, 2, &bytes[..15]),
            Err(PrintError::InvalidPage)
        );
        assert_eq!(PrintPage::new(0, 2, &[]), Err(PrintError::InvalidPage));
    }

    struct FakePrinterSink {
        job_id: PrintJobId,
        started: bool,
    }

    impl PrinterSink for FakePrinterSink {
        fn job_id(&self) -> PrintJobId {
            self.job_id
        }

        fn target_dpi(&self) -> u16 {
            300
        }

        fn begin(&mut self, _title: &str) -> Result<(), PrintError> {
            self.started = true;
            Ok(())
        }

        fn write_page(&mut self, _page: PrintPage<'_>) -> Result<(), PrintError> {
            self.started.then_some(()).ok_or(PrintError::InvalidState)
        }

        fn finish(self: Box<Self>) -> Result<(), PrintError> {
            self.started.then_some(()).ok_or(PrintError::InvalidState)
        }
    }

    #[test]
    fn safe_sink_contract_supports_one_page_flow() {
        let Some(job_id) = PrintJobId::new(1) else {
            panic!("one is a valid non-zero print job ID");
        };
        let mut sink: Box<dyn PrinterSink> = Box::new(FakePrinterSink {
            job_id,
            started: false,
        });
        let pixels = [255_u8; 4];
        let page = PrintPage::new(1, 1, &pixels).unwrap();

        assert_eq!(sink.job_id(), job_id);
        assert!(sink.begin("test").is_ok());
        assert!(sink.write_page(page).is_ok());
        assert!(sink.finish().is_ok());
        assert!(PrintJobId::new(0).is_none());
    }

    #[test]
    fn print_orientation_from_index_maps_correctly() {
        use super::PrintOrientation;
        assert_eq!(PrintOrientation::from_index(1), PrintOrientation::Portrait);
        assert_eq!(PrintOrientation::from_index(2), PrintOrientation::Landscape);
        assert_eq!(PrintOrientation::from_index(0), PrintOrientation::Auto);
        assert_eq!(PrintOrientation::from_index(99), PrintOrientation::Auto);
        assert_eq!(PrintOrientation::default(), PrintOrientation::Auto);
    }

    #[test]
    fn print_duplex_from_index_maps_correctly() {
        use super::PrintDuplex;
        assert_eq!(PrintDuplex::from_index(0), PrintDuplex::OneSided);
        assert_eq!(PrintDuplex::from_index(1), PrintDuplex::TwoSidedLongEdge);
        assert_eq!(PrintDuplex::from_index(2), PrintDuplex::TwoSidedShortEdge);
        assert_eq!(PrintDuplex::from_index(-1), PrintDuplex::OneSided);
        assert_eq!(PrintDuplex::from_index(99), PrintDuplex::OneSided);
        assert_eq!(PrintDuplex::default(), PrintDuplex::OneSided);
    }

    #[test]
    fn installed_printer_struct_holds_expected_values() {
        use super::InstalledPrinter;
        let printer = InstalledPrinter {
            name: "Test Printer".to_string(),
            is_default: true,
        };
        assert_eq!(printer.name, "Test Printer");
        assert!(printer.is_default);
        let printer2 = printer.clone();
        assert_eq!(printer, printer2);
    }

    #[test]
    fn platform_print_error_display_is_os_neutral() {
        let err = PrintError::Platform {
            operation: "create page file",
            code: 28,
        };
        let message = err.to_string();
        assert_eq!(
            message,
            "print operation create page file failed with code 28"
        );
        assert!(!message.contains("Windows"));
    }
}
