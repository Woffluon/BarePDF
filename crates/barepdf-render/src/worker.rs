use crate::cache::{BitmapCache, CacheKey};
use crate::error::RenderError;
use crate::memory_budget::{calculate_adaptive_memory_budget, SystemHardwareProfile};
use crate::observability::RenderObservability;
use crate::protocol::{
    PageRange, RenderCommand, RenderErrorEvent, RenderEvent, RenderJob, RenderKind,
    RenderRequestKey, SearchResultsEvent, TextExtractedEvent, TextGeometryFetchedEvent,
};
use crate::queue::receive_command;
use barepdf_core::{DocumentId, MemoryBudget, PageIndex, PdfError, RequestId, MAX_OPEN_TABS};
use barepdf_pdf::{PdfBackend, PdfDocument, RawBitmap};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Maximum number of search matches collected across a document to bound memory usage.
pub const MAX_SEARCH_RESULTS: usize = 10_000;

const THUMBNAIL_EMIT_BACKOFF_STEPS: [Duration; 5] = [
    Duration::from_millis(2),
    Duration::from_millis(4),
    Duration::from_millis(8),
    Duration::from_millis(16),
    Duration::from_millis(20),
];

fn emit_lossy_event(
    shutdown_receiver: &Receiver<()>,
    event_sender: &Sender<RenderEvent>,
    observability: &RenderObservability,
    event: RenderEvent,
) -> bool {
    if !matches!(shutdown_receiver.try_recv(), Err(TryRecvError::Empty)) {
        return false;
    }
    match event_sender.try_send(event) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            observability.event_dropped();
            true
        }
        Err(TrySendError::Disconnected(_)) => false,
    }
}

fn emit_thumbnail_event(
    shutdown_receiver: &Receiver<()>,
    event_sender: &Sender<RenderEvent>,
    current_generation: &AtomicU64,
    job_generation: u64,
    observability: &RenderObservability,
    mut event: RenderEvent,
) -> bool {
    if !matches!(shutdown_receiver.try_recv(), Err(TryRecvError::Empty)) {
        return false;
    }
    for delay in THUMBNAIL_EMIT_BACKOFF_STEPS {
        if job_generation != current_generation.load(Ordering::Acquire) {
            observability.stale_work("generation");
            return true;
        }
        match event_sender.try_send(event) {
            Ok(()) => return true,
            Err(TrySendError::Full(returned)) => {
                event = returned;
                match shutdown_receiver.recv_timeout(delay) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => return false,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
    if job_generation != current_generation.load(Ordering::Acquire) {
        observability.stale_work("generation");
        return true;
    }
    match event_sender.try_send(event) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            observability.event_dropped();
            true
        }
        Err(TrySendError::Disconnected(_)) => false,
    }
}

pub(crate) fn emit_critical(
    shutdown_receiver: &Receiver<()>,
    event_sender: &Sender<RenderEvent>,
    event: RenderEvent,
) -> bool {
    if !matches!(shutdown_receiver.try_recv(), Err(TryRecvError::Empty)) {
        return false;
    }
    crossbeam_channel::select! {
        send(event_sender, event) -> result => result.is_ok(),
        recv(shutdown_receiver) -> _ => false,
    }
}

pub(crate) struct RenderWorker<B> {
    backend: B,
    active_docs: lru::LruCache<DocumentId, Box<dyn PdfDocument>>,
    cache: BitmapCache,
    current_generation: Arc<AtomicU64>,
    pending_renders: Arc<Mutex<HashSet<RenderRequestKey>>>,
    invert_colors: Arc<AtomicBool>,
    shutdown_receiver: Receiver<()>,
    shutdown_flag: Arc<AtomicBool>,
    last_document_id: Arc<AtomicU64>,
    critical_event_sender: Sender<RenderEvent>,
    event_sender: Sender<RenderEvent>,
    observability: RenderObservability,
}

impl<B: PdfBackend> RenderWorker<B> {
    pub(crate) fn new(
        backend: B,
        budget: MemoryBudget,
        current_generation: Arc<AtomicU64>,
        pending_renders: Arc<Mutex<HashSet<RenderRequestKey>>>,
        shutdown_receiver: Receiver<()>,
        critical_event_sender: Sender<RenderEvent>,
        event_sender: Sender<RenderEvent>,
    ) -> Self {
        Self {
            backend,
            active_docs: lru::LruCache::new(
                std::num::NonZeroUsize::new(MAX_OPEN_TABS).unwrap_or(std::num::NonZeroUsize::MIN),
            ),
            cache: BitmapCache::new(budget),
            current_generation,
            pending_renders,
            invert_colors: Arc::new(AtomicBool::new(false)),
            shutdown_receiver,
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            last_document_id: Arc::new(AtomicU64::new(0)),
            critical_event_sender,
            event_sender,
            observability: RenderObservability::default(),
        }
    }

    #[must_use]
    pub(crate) fn with_invert_colors(mut self, invert_colors: Arc<AtomicBool>) -> Self {
        self.invert_colors = invert_colors;
        self
    }

    #[must_use]
    pub(crate) fn with_shutdown_flag(mut self, shutdown_flag: Arc<AtomicBool>) -> Self {
        self.shutdown_flag = shutdown_flag;
        self
    }

    #[must_use]
    pub(crate) fn with_last_document_id(mut self, last_document_id: Arc<AtomicU64>) -> Self {
        self.last_document_id = last_document_id;
        self
    }

    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn with_hardware_profile(
        backend: B,
        profile: &SystemHardwareProfile,
        current_generation: Arc<AtomicU64>,
        pending_renders: Arc<Mutex<HashSet<RenderRequestKey>>>,
        shutdown_receiver: Receiver<()>,
        critical_event_sender: Sender<RenderEvent>,
        event_sender: Sender<RenderEvent>,
    ) -> Self {
        let budget = calculate_adaptive_memory_budget(profile);
        Self::new(
            backend,
            budget,
            current_generation,
            pending_renders,
            shutdown_receiver,
            critical_event_sender,
            event_sender,
        )
    }

    #[allow(dead_code)]
    pub(crate) fn set_hardware_profile(&mut self, profile: &SystemHardwareProfile) {
        let budget = calculate_adaptive_memory_budget(profile);
        self.set_budget(budget);
    }

    #[allow(dead_code)]
    pub(crate) fn set_budget(&mut self, budget: MemoryBudget) {
        self.cache.set_budget(budget);
    }

    #[allow(dead_code)]
    #[must_use]
    pub(crate) const fn budget(&self) -> MemoryBudget {
        self.cache.budget()
    }

    pub(crate) fn run(
        mut self,
        control_receiver: &Receiver<RenderCommand>,
        visible_receiver: &Receiver<RenderCommand>,
        low_receiver: &Receiver<RenderCommand>,
    ) {
        let mut visible_budget = 0;
        while let Some(command) = receive_command(
            &self.shutdown_receiver,
            control_receiver,
            visible_receiver,
            low_receiver,
            &mut visible_budget,
        ) {
            if self.shutdown_requested() {
                break;
            }
            if !self.handle_command(command) {
                break;
            }
        }
    }

    fn handle_command(&mut self, command: RenderCommand) -> bool {
        if let Some(document_id) = command_document_id(&command) {
            self.last_document_id
                .store(document_id.get(), Ordering::Release);
        }
        match command {
            RenderCommand::OpenDocument(cmd) => self.open_document(
                cmd.document_id,
                &cmd.path,
                cmd.password
                    .as_ref()
                    .map(barepdf_core::SecretPassword::expose),
            ),
            RenderCommand::RenderPage(job) => self.render_page(&job),
            RenderCommand::ExtractText {
                document_id,
                generation,
                page_index,
            } => self.extract_text(document_id, generation, page_index),
            RenderCommand::FetchTextGeometry {
                document_id,
                generation,
                page_index,
            } => self.fetch_text_geometry(document_id, generation, page_index),
            RenderCommand::FetchOutline { document_id } => self.fetch_outline(document_id),
            RenderCommand::FetchPageDimensions {
                document_id,
                start,
                count,
            } => self.fetch_page_dimensions(document_id, start, count),
            RenderCommand::SearchDocument(cmd) => {
                self.search_document(cmd.document_id, cmd.query, cmd.range)
            }
            RenderCommand::TrimCache {
                document_id,
                keep_start,
                keep_end,
                evict_inactive_documents,
            } => self.trim_cache(document_id, keep_start, keep_end, evict_inactive_documents),
            RenderCommand::CloseDocument(document_id) => self.close_document(document_id),
            RenderCommand::Shutdown => false,
        }
    }

    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(document_id = document_id.get())
    )]
    fn open_document(
        &mut self,
        document_id: DocumentId,
        path: &Path,
        password: Option<&str>,
    ) -> bool {
        let result = self.backend.open_path(path, password).and_then(|document| {
            let document_info = document.page_count().and_then(|count| {
                document
                    .page_dimensions(PageIndex::zero())
                    .map(|dimensions| (count, dimensions))
            })?;
            Ok((document, document_info))
        });
        match result {
            Ok((document, (count, first_page_dimensions))) => {
                if self.shutdown_requested() {
                    return false;
                }
                self.cache.evict_document(document_id);
                self.active_docs.put(document_id, document);
                emit_critical(
                    &self.shutdown_receiver,
                    &self.critical_event_sender,
                    RenderEvent::DocumentOpened {
                        document_id,
                        page_count: count.get(),
                        first_page_dimensions,
                    },
                )
            }
            Err(error) => self.emit_error(None, document_id, None, error),
        }
    }

    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(
            document_id = job.document_id.get(),
            page = job.page_index.get(),
            generation = job.generation
        )
    )]
    fn render_page(&mut self, job: &RenderJob) -> bool {
        let pending_key = RenderRequestKey::from(job);
        let emitted = self.render_page_inner(job);
        self.pending_renders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&pending_key);
        emitted
    }

    fn render_page_inner(&mut self, job: &RenderJob) -> bool {
        if job.generation != self.current_generation.load(Ordering::Acquire) {
            self.observability.stale_work("generation");
            return true;
        }
        let invert_colors = self.invert_colors.load(Ordering::Acquire);
        let cache_key = CacheKey {
            document_id: job.document_id,
            page_index: job.page_index,
            target_width: job.target_width,
            target_height: job.target_height,
            rotation: job.rotation,
            invert_colors,
        };
        if let Some(bitmap) = self.cache.get(&cache_key) {
            self.observability.cache_hit();
            return self.emit_rendered(job, bitmap);
        }
        if matches!(job.kind, RenderKind::Page) {
            if let Some(bitmap) = self.cache.get_larger_compatible(
                job.document_id,
                job.page_index.get(),
                job.rotation,
                invert_colors,
                job.target_width,
                job.target_height,
            ) {
                tracing::debug!(
                    target: "barepdf_render::worker",
                    document_id = job.document_id.get(),
                    page = job.page_index.get(),
                    cached_w = bitmap.width(),
                    cached_h = bitmap.height(),
                    target_w = job.target_width,
                    target_h = job.target_height,
                    "reusing larger compatible cached bitmap for downscale-serve"
                );
                self.observability.cache_hit();
                return self.emit_rendered(job, bitmap);
            }
        }
        self.observability.cache_miss();
        let Some(document) = self.active_docs.get(&job.document_id) else {
            self.observability.stale_work("document_replaced");
            return true;
        };
        let render_started = std::time::Instant::now();
        let render_result = document.render_page(
            job.page_index,
            job.target_width,
            job.target_height,
            job.rotation,
        );
        let render_elapsed = render_started.elapsed();
        if render_elapsed >= std::time::Duration::from_millis(50)
            && matches!(job.kind, RenderKind::Page)
        {
            tracing::warn!(
                target: "barepdf_render::worker",
                document_id = job.document_id.get(),
                page = job.page_index.get(),
                duration_ms = render_elapsed.as_millis(),
                "visible page render exceeded 50 ms budget (including FFI gate wait)"
            );
        } else {
            tracing::debug!(
                target: "barepdf_render::worker",
                document_id = job.document_id.get(),
                page = job.page_index.get(),
                duration_us = render_elapsed.as_micros(),
                "completed page render via PDF backend"
            );
        }
        match render_result {
            Ok(mut bitmap) => {
                if self.shutdown_requested() {
                    return false;
                }
                if invert_colors {
                    bitmap.invert_rgb();
                }
                let bitmap = self.cache.insert(cache_key, bitmap);
                self.emit_rendered(job, bitmap)
            }
            Err(error) => self.emit_error(
                Some(job.request_id),
                job.document_id,
                Some(job.generation),
                error,
            ),
        }
    }

    fn emit_rendered(&self, job: &RenderJob, bitmap: Arc<RawBitmap>) -> bool {
        let event = RenderEvent::PageRendered {
            request_id: job.request_id,
            generation: job.generation,
            document_id: job.document_id,
            page_index: job.page_index,
            kind: job.kind,
            bitmap,
        };
        match job.kind {
            RenderKind::Page => {
                if !matches!(self.shutdown_receiver.try_recv(), Err(TryRecvError::Empty)) {
                    return false;
                }
                match self.event_sender.try_send(event) {
                    Ok(()) => true,
                    Err(TrySendError::Full(event)) => {
                        emit_critical(&self.shutdown_receiver, &self.critical_event_sender, event)
                    }
                    Err(TrySendError::Disconnected(_)) => false,
                }
            }
            RenderKind::Thumbnail => emit_thumbnail_event(
                &self.shutdown_receiver,
                &self.event_sender,
                &self.current_generation,
                job.generation,
                &self.observability,
                event,
            ),
        }
    }

    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(
            document_id = document_id.get(),
            page = page_index.get(),
            generation
        )
    )]
    fn extract_text(
        &mut self,
        document_id: DocumentId,
        generation: u64,
        page_index: PageIndex,
    ) -> bool {
        if generation != self.current_generation.load(Ordering::Acquire) {
            self.observability.stale_work("generation");
            return true;
        }
        let Some(document) = self.active_docs.get(&document_id) else {
            self.observability.stale_work("document_replaced");
            return true;
        };
        match document.extract_text(page_index).and_then(|text| {
            document
                .extract_text_spans(page_index)
                .map(|spans| (text, spans))
        }) {
            Ok((text, spans)) => emit_lossy_event(
                &self.shutdown_receiver,
                &self.event_sender,
                &self.observability,
                RenderEvent::TextExtracted(Box::new(TextExtractedEvent {
                    document_id,
                    generation,
                    page_index,
                    text,
                    spans,
                })),
            ),
            Err(error) => self.emit_error(None, document_id, Some(generation), error),
        }
    }

    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(
            document_id = document_id.get(),
            page = page_index.get(),
            generation
        )
    )]
    fn fetch_text_geometry(
        &mut self,
        document_id: DocumentId,
        generation: u64,
        page_index: PageIndex,
    ) -> bool {
        if generation != self.current_generation.load(Ordering::Acquire) {
            self.observability.stale_work("generation");
            return true;
        }
        let Some(document) = self.active_docs.get(&document_id) else {
            self.observability.stale_work("document_replaced");
            return true;
        };
        match document.get_page_text_geometry(page_index) {
            Ok(geometry) => emit_lossy_event(
                &self.shutdown_receiver,
                &self.event_sender,
                &self.observability,
                RenderEvent::TextGeometryFetched(Box::new(TextGeometryFetchedEvent {
                    document_id,
                    generation,
                    page_index,
                    geometry,
                })),
            ),
            Err(error) => self.emit_error(None, document_id, Some(generation), error),
        }
    }

    fn fetch_outline(&mut self, document_id: DocumentId) -> bool {
        let Some(document) = self.active_docs.get(&document_id) else {
            self.observability.stale_work("document_replaced");
            return true;
        };
        match document.get_outline() {
            Ok(outline) => emit_critical(
                &self.shutdown_receiver,
                &self.critical_event_sender,
                RenderEvent::OutlineFetched {
                    document_id,
                    outline,
                },
            ),
            Err(error) => self.emit_error(None, document_id, None, error),
        }
    }

    fn fetch_page_dimensions(&mut self, document_id: DocumentId, start: u32, count: u32) -> bool {
        let Some(document) = self.active_docs.get(&document_id) else {
            self.observability.stale_work("document_replaced");
            return true;
        };
        let page_count = match document.page_count() {
            Ok(page_count) => page_count,
            Err(error) => return self.emit_error(None, document_id, None, error),
        };
        let end = start.saturating_add(count).min(page_count.get());
        let mut dimensions = Vec::with_capacity(end.saturating_sub(start) as usize);
        for index in start..end {
            if !matches!(self.shutdown_receiver.try_recv(), Err(TryRecvError::Empty)) {
                return false;
            }
            let Some(page_index) = PageIndex::checked_new(index) else {
                return self.emit_error(
                    None,
                    document_id,
                    None,
                    barepdf_core::PdfError::InvalidPdfReason(format!(
                        "Page index {index} exceeds maximum supported document pages"
                    )),
                );
            };
            match document.page_dimensions(page_index) {
                Ok(dim) => dimensions.push(dim),
                Err(error) => return self.emit_error(None, document_id, None, error),
            }
        }
        emit_critical(
            &self.shutdown_receiver,
            &self.critical_event_sender,
            RenderEvent::PageDimensionsFetched {
                document_id,
                start,
                dimensions,
            },
        )
    }

    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(
            document_id = document_id.get(),
            query = %query
        )
    )]
    fn search_document(
        &mut self,
        document_id: DocumentId,
        query: String,
        range: Option<PageRange>,
    ) -> bool {
        let Some(document) = self.active_docs.get(&document_id) else {
            self.observability.stale_work("document_replaced");
            return true;
        };

        let Some(search_query) =
            barepdf_core::search::SearchQuery::new(query.clone(), false, false)
        else {
            return emit_critical(
                &self.shutdown_receiver,
                &self.critical_event_sender,
                RenderEvent::SearchResults(Box::new(SearchResultsEvent {
                    document_id,
                    query,
                    matches: Vec::new(),
                })),
            );
        };

        let page_count = match document.page_count() {
            Ok(count) => count.get(),
            Err(error) => return self.emit_error(None, document_id, None, error),
        };

        let (start, end) = match range {
            Some(range) => (range.start.min(page_count), range.end.min(page_count)),
            None => (0, page_count),
        };

        let initial_generation = self.current_generation.load(Ordering::Acquire);
        let mut matches = Vec::new();
        let mut global_match_index = 0;

        for page_raw in start..end {
            if self.shutdown_requested() {
                return false;
            }
            if self.current_generation.load(Ordering::Acquire) != initial_generation {
                self.observability.stale_work("generation");
                return true;
            }
            let Some(document) = self.active_docs.get(&document_id) else {
                self.observability.stale_work("document_replaced");
                return true;
            };

            let Some(page_index) = PageIndex::checked_new(page_raw) else {
                continue;
            };
            if let Ok(geometry) = document.get_page_text_geometry_background(page_index) {
                let ranges = search_query.find_in_geometry(&geometry);
                for char_range in ranges {
                    let mut glyph_boxes = Vec::new();
                    let start_char = usize::try_from(char_range.start).unwrap_or(usize::MAX);
                    let end_char = usize::try_from(char_range.end).unwrap_or(usize::MAX);

                    if start_char <= geometry.glyphs.len() && end_char <= geometry.glyphs.len() {
                        glyph_boxes.extend_from_slice(&geometry.glyphs[start_char..end_char]);
                    }

                    matches.push(barepdf_core::search::SearchMatch {
                        page_index,
                        match_index_in_doc: global_match_index,
                        char_range,
                        glyph_boxes,
                    });
                    global_match_index += 1;

                    if matches.len() >= MAX_SEARCH_RESULTS {
                        break;
                    }
                }
            }

            if matches.len() >= MAX_SEARCH_RESULTS {
                break;
            }
        }

        emit_critical(
            &self.shutdown_receiver,
            &self.critical_event_sender,
            RenderEvent::SearchResults(Box::new(SearchResultsEvent {
                document_id,
                query,
                matches,
            })),
        )
    }

    fn trim_cache(
        &mut self,
        document_id: DocumentId,
        keep_start: u32,
        keep_end: u32,
        evict_inactive_documents: bool,
    ) -> bool {
        self.cache
            .evict_outside_window(document_id, keep_start, keep_end);
        if evict_inactive_documents {
            self.cache.evict_other_documents(document_id);
        }
        true
    }

    fn close_document(&mut self, document_id: DocumentId) -> bool {
        self.active_docs.pop(&document_id);
        self.cache.evict_document(document_id);
        true
    }

    fn shutdown_requested(&self) -> bool {
        if self.shutdown_flag.load(Ordering::Acquire) {
            return true;
        }
        if !matches!(self.shutdown_receiver.try_recv(), Err(TryRecvError::Empty)) {
            self.shutdown_flag.store(true, Ordering::Release);
            return true;
        }
        false
    }

    fn emit_error(
        &self,
        request_id: Option<RequestId>,
        document_id: DocumentId,
        generation: Option<u64>,
        error: PdfError,
    ) -> bool {
        emit_critical(
            &self.shutdown_receiver,
            &self.critical_event_sender,
            RenderEvent::Error(Box::new(RenderErrorEvent {
                request_id,
                document_id,
                generation,
                error: RenderError::from(error),
            })),
        )
    }
}

fn command_document_id(command: &RenderCommand) -> Option<DocumentId> {
    match command {
        RenderCommand::OpenDocument(cmd) => Some(cmd.document_id),
        RenderCommand::SearchDocument(cmd) => Some(cmd.document_id),
        RenderCommand::ExtractText { document_id, .. }
        | RenderCommand::FetchTextGeometry { document_id, .. }
        | RenderCommand::FetchOutline { document_id }
        | RenderCommand::FetchPageDimensions { document_id, .. }
        | RenderCommand::TrimCache { document_id, .. }
        | RenderCommand::CloseDocument(document_id) => Some(*document_id),
        RenderCommand::RenderPage(job) => Some(job.document_id),
        RenderCommand::Shutdown => None,
    }
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use crate::protocol::{Priority, RenderKind};
    use barepdf_core::{DocumentId, PageCount, PageIndex, Rotation, MAX_OPEN_TABS};
    use barepdf_pdf::{OutlineNode, PdfBackend, PdfDocument, RawBitmap, TextSpan};
    use crossbeam_channel::unbounded;
    use std::sync::atomic::AtomicU64;

    struct TestBackend;
    struct TestDocument;

    impl PdfBackend for TestBackend {
        fn open_path(
            &self,
            _path: &Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(TestDocument))
        }

        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(TestDocument))
        }
    }

    impl PdfDocument for TestDocument {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(10).expect("non-zero"))
        }

        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((100.0, 100.0))
        }

        fn render_page(
            &self,
            page_index: PageIndex,
            target_width: u32,
            target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            let bytes = usize::try_from(target_width)
                .unwrap_or(0)
                .checked_mul(usize::try_from(target_height).unwrap_or(0))
                .and_then(|pixels| pixels.checked_mul(4))
                .unwrap_or(0);
            RawBitmap::new(target_width, target_height, vec![0; bytes]).map_err(|_| {
                PdfError::RenderingFailed {
                    page_index,
                    reason: "invalid bitmap".into(),
                }
            })
        }

        fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
            Ok(String::new())
        }

        fn extract_text_spans(&self, _page_index: PageIndex) -> Result<Vec<TextSpan>, PdfError> {
            Ok(Vec::new())
        }

        fn get_page_text_geometry(
            &self,
            _page_index: PageIndex,
        ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
            Err(PdfError::PlatformError("not supported".into()))
        }

        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }

        fn annotations(
            &self,
            _page: PageIndex,
        ) -> Result<Vec<barepdf_pdf::AnnotationRecord>, PdfError> {
            Ok(Vec::new())
        }
    }

    fn create_test_worker(budget: MemoryBudget) -> RenderWorker<TestBackend> {
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, _critical_rx) = unbounded();
        let (event_tx, _event_rx) = unbounded();
        RenderWorker::new(
            TestBackend,
            budget,
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        )
    }

    fn create_adaptive_worker(profile: &SystemHardwareProfile) -> RenderWorker<TestBackend> {
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, _critical_rx) = unbounded();
        let (event_tx, _event_rx) = unbounded();
        RenderWorker::with_hardware_profile(
            TestBackend,
            profile,
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        )
    }

    #[test]
    fn worker_uses_adaptive_budget_from_hardware_profile() {
        let low_ram = SystemHardwareProfile {
            total_ram_mb: 2048,
            primary_screen_dpi: 96.0,
        };
        let worker_low = create_adaptive_worker(&low_ram);
        assert_eq!(worker_low.budget().get(), 48 * 1024 * 1024);

        let mid_ram = SystemHardwareProfile {
            total_ram_mb: 8192,
            primary_screen_dpi: 96.0,
        };
        let worker_mid = create_adaptive_worker(&mid_ram);
        assert_eq!(worker_mid.budget().get(), 96 * 1024 * 1024);

        let high_ram = SystemHardwareProfile {
            total_ram_mb: 32768,
            primary_screen_dpi: 144.0,
        };
        let worker_high = create_adaptive_worker(&high_ram);
        assert_eq!(worker_high.budget().get(), 128 * 1024 * 1024);
    }

    #[test]
    fn worker_set_hardware_profile_dynamically_adjusts_budget() {
        let mut worker = create_test_worker(MemoryBudget::new(32 * 1024 * 1024));
        assert_eq!(worker.budget().get(), 32 * 1024 * 1024);

        worker.set_hardware_profile(&SystemHardwareProfile {
            total_ram_mb: 16384,
            primary_screen_dpi: 96.0,
        });
        assert_eq!(worker.budget().get(), 128 * 1024 * 1024);
    }

    #[test]
    fn worker_evicts_least_recently_used_bitmap_when_budget_exceeded() {
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, _critical_rx) = unbounded();
        let (event_tx, _event_rx) = unbounded();
        let mut worker = RenderWorker::new(
            TestBackend,
            MemoryBudget::new(8),
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        );
        let doc_id = DocumentId::new(1);
        assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));

        // Render page 1 (4 bytes: 1x1 RGBA)
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(1),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::from_raw(1),
            target_width: 1,
            target_height: 1,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));

        // Render page 2 (4 bytes: 1x1 RGBA) -> total 8 bytes
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(2),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::from_raw(2),
            target_width: 1,
            target_height: 1,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));

        // Render page 3 (4 bytes: 1x1 RGBA) -> evicts page 1 (budget is 8 bytes)
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(3),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::from_raw(3),
            target_width: 1,
            target_height: 1,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));

        assert_eq!(worker.cache.current_bytes(), 8);
        assert!(worker
            .cache
            .get(&CacheKey {
                document_id: doc_id,
                page_index: PageIndex::from_raw(1),
                target_width: 1,
                target_height: 1,
                rotation: Rotation::Degrees0,
                invert_colors: false,
            })
            .is_none());
        assert!(worker
            .cache
            .get(&CacheKey {
                document_id: doc_id,
                page_index: PageIndex::from_raw(2),
                target_width: 1,
                target_height: 1,
                rotation: Rotation::Degrees0,
                invert_colors: false,
            })
            .is_some());
        assert!(worker
            .cache
            .get(&CacheKey {
                document_id: doc_id,
                page_index: PageIndex::from_raw(3),
                target_width: 1,
                target_height: 1,
                rotation: Rotation::Degrees0,
                invert_colors: false,
            })
            .is_some());
    }

    #[test]
    fn page_rendered_event_is_delivered_losslessly_when_event_channel_is_full() {
        let (_shutdown_tx, shutdown_rx) = crossbeam_channel::bounded(1);
        let (critical_tx, critical_rx) = crossbeam_channel::bounded(4);
        let (event_tx, event_rx) = crossbeam_channel::bounded(1);
        let mut worker = RenderWorker::new(
            TestBackend,
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx.clone(),
        );
        let doc_id = DocumentId::new(1);
        worker.open_document(doc_id, Path::new("dummy.pdf"), None);
        // Drain DocumentOpened from critical channel
        assert!(matches!(
            critical_rx.try_recv(),
            Ok(RenderEvent::DocumentOpened { .. })
        ));

        // Saturate the lossy event channel
        event_tx
            .try_send(RenderEvent::TextExtracted(Box::new(TextExtractedEvent {
                document_id: doc_id,
                generation: 1,
                page_index: PageIndex::zero(),
                text: "saturated".into(),
                spans: Vec::new(),
            })))
            .expect("saturate event_tx");

        // Render a visible page while event_tx is full
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(42),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::zero(),
            target_width: 2,
            target_height: 2,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));

        // Drain the pre-existing event from event_rx
        let _ = event_rx.try_recv();

        // The PageRendered event must not be lost; it must arrive via critical_rx or event_rx
        let delivered = critical_rx.try_recv().or_else(|_| event_rx.try_recv());
        assert!(
            matches!(
                delivered,
                Ok(RenderEvent::PageRendered {
                    request_id,
                    document_id: id,
                    kind: RenderKind::Page,
                    ..
                }) if request_id == RequestId::new(42) && id == doc_id
            ),
            "expected PageRendered to be delivered losslessly"
        );
    }

    #[test]
    fn worker_inverts_pixels_in_background_when_invert_colors_is_enabled() {
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, _critical_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let invert_flag = Arc::new(AtomicBool::new(false));
        let mut worker = RenderWorker::new(
            TestBackend,
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        )
        .with_invert_colors(Arc::clone(&invert_flag));

        let doc_id = DocumentId::new(1);
        assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));

        // 1. Render with invert_colors = false -> pixels are [0, 0, 0, 0]
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(1),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::zero(),
            target_width: 1,
            target_height: 1,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));
        match event_rx.try_recv() {
            Ok(RenderEvent::PageRendered { bitmap, .. }) => {
                assert_eq!(bitmap.pixels(), &[0, 0, 0, 0]);
            }
            other => panic!("expected normal PageRendered event, got {other:?}"),
        }

        // 2. Enable invert_colors = true -> RGB channels become 255, alpha stays 0
        invert_flag.store(true, Ordering::Release);
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(2),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::zero(),
            target_width: 1,
            target_height: 1,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));
        match event_rx.try_recv() {
            Ok(RenderEvent::PageRendered { bitmap, .. }) => {
                assert_eq!(bitmap.pixels(), &[255, 255, 255, 0]);
            }
            other => panic!("expected inverted PageRendered event, got {other:?}"),
        }
    }

    #[test]
    fn worker_keeps_max_open_tabs_documents_active_without_eviction() {
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, _critical_rx) = unbounded();
        let (event_tx, _event_rx) = unbounded();
        let mut worker = RenderWorker::new(
            TestBackend,
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        );

        for id in 1..=MAX_OPEN_TABS {
            let doc_id = DocumentId::new(id as u64);
            assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));
        }

        assert_eq!(worker.active_docs.len(), MAX_OPEN_TABS);

        // Verify all 16 documents are still active and can be rendered without eviction
        for id in 1..=MAX_OPEN_TABS {
            let doc_id = DocumentId::new(id as u64);
            assert!(worker.render_page(&RenderJob {
                request_id: RequestId::new(id as u64),
                generation: 1,
                document_id: doc_id,
                page_index: PageIndex::zero(),
                target_width: 1,
                target_height: 1,
                rotation: Rotation::Degrees0,
                priority: Priority::Visible,
                kind: RenderKind::Page,
            }));
        }

        // Opening a 17th document should evict the LRU document
        let doc_17 = DocumentId::new((MAX_OPEN_TABS + 1) as u64);
        assert!(worker.open_document(doc_17, Path::new("dummy.pdf"), None));
        assert_eq!(worker.active_docs.len(), MAX_OPEN_TABS);
    }

    #[test]
    fn worker_reuses_larger_compatible_cached_bitmap_for_downscale_serve() {
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, _critical_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let mut worker = RenderWorker::new(
            TestBackend,
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        );
        let doc_id = DocumentId::new(1);
        assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));

        // 1. Initial render at high resolution (10x10)
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(1),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::from_raw(0),
            target_width: 10,
            target_height: 10,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));
        let first_event = event_rx.try_recv().expect("first render event received");
        match first_event {
            RenderEvent::PageRendered { bitmap, .. } => {
                assert_eq!(bitmap.width(), 10);
                assert_eq!(bitmap.height(), 10);
            }
            other => panic!("expected PageRendered, got {other:?}"),
        }

        // 2. Request at lower resolution (5x5): should reuse cached 10x10 bitmap
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(2),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::from_raw(0),
            target_width: 5,
            target_height: 5,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));
        let second_event = event_rx.try_recv().expect("second render event received");
        match second_event {
            RenderEvent::PageRendered { bitmap, .. } => {
                // Downscale-serve returns the larger compatible bitmap (10x10) instead of re-rendering at 5x5
                assert_eq!(bitmap.width(), 10);
                assert_eq!(bitmap.height(), 10);
            }
            other => panic!("expected PageRendered, got {other:?}"),
        }
    }

    #[test]
    fn worker_does_not_reuse_larger_page_bitmap_for_thumbnail_request() {
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, _critical_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let mut worker = RenderWorker::new(
            TestBackend,
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        );
        let doc_id = DocumentId::new(1);
        assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));

        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(1),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::zero(),
            target_width: 10,
            target_height: 10,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));
        let _ = event_rx.try_recv().expect("page render event received");

        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(2),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::zero(),
            target_width: 5,
            target_height: 5,
            rotation: Rotation::Degrees0,
            priority: Priority::Thumbnail,
            kind: RenderKind::Thumbnail,
        }));
        let thumb_event = event_rx
            .try_recv()
            .expect("thumbnail render event received");
        match thumb_event {
            RenderEvent::PageRendered { bitmap, kind, .. } => {
                assert_eq!(kind, RenderKind::Thumbnail);
                assert_eq!(bitmap.width(), 5);
                assert_eq!(bitmap.height(), 5);
            }
            other => panic!("expected thumbnail PageRendered, got {other:?}"),
        }
    }

    #[test]
    fn worker_trim_cache_evicts_outside_window_and_inactive_documents() {
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, _critical_rx) = unbounded();
        let (event_tx, _event_rx) = unbounded();
        let mut worker = RenderWorker::new(
            TestBackend,
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        );
        let doc1 = DocumentId::new(1);
        let doc2 = DocumentId::new(2);
        assert!(worker.open_document(doc1, Path::new("doc1.pdf"), None));
        assert!(worker.open_document(doc2, Path::new("doc2.pdf"), None));

        for page in 0..7 {
            assert!(worker.render_page(&RenderJob {
                request_id: RequestId::new(u64::from(page) + 1),
                generation: 1,
                document_id: doc1,
                page_index: PageIndex::from_raw(page),
                target_width: 1,
                target_height: 1,
                rotation: Rotation::Degrees0,
                priority: Priority::Visible,
                kind: RenderKind::Page,
            }));
        }
        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(99),
            generation: 1,
            document_id: doc2,
            page_index: PageIndex::zero(),
            target_width: 1,
            target_height: 1,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));
        assert_eq!(worker.cache.current_bytes(), 32);

        // Trim doc1 to pages 2..=6 (±2 around page 4) without evicting doc2
        assert!(worker.handle_command(RenderCommand::TrimCache {
            document_id: doc1,
            keep_start: 2,
            keep_end: 6,
            evict_inactive_documents: false,
        }));
        assert_eq!(worker.cache.current_bytes(), 24);
        assert!(worker
            .cache
            .get(&CacheKey {
                document_id: doc1,
                page_index: PageIndex::from_raw(0),
                target_width: 1,
                target_height: 1,
                rotation: Rotation::Degrees0,
                invert_colors: false,
            })
            .is_none());
        assert!(worker
            .cache
            .get(&CacheKey {
                document_id: doc2,
                page_index: PageIndex::zero(),
                target_width: 1,
                target_height: 1,
                rotation: Rotation::Degrees0,
                invert_colors: false,
            })
            .is_some());

        // Idle trim with evict_inactive_documents: true clears doc2 too
        assert!(worker.handle_command(RenderCommand::TrimCache {
            document_id: doc1,
            keep_start: 2,
            keep_end: 6,
            evict_inactive_documents: true,
        }));
        assert_eq!(worker.cache.current_bytes(), 20);
        assert!(worker
            .cache
            .get(&CacheKey {
                document_id: doc2,
                page_index: PageIndex::zero(),
                target_width: 1,
                target_height: 1,
                rotation: Rotation::Degrees0,
                invert_colors: false,
            })
            .is_none());
    }

    struct SignalingBackend {
        render_called: Sender<()>,
    }

    struct SignalingDocument {
        render_called: Sender<()>,
    }

    impl PdfBackend for SignalingBackend {
        fn open_path(
            &self,
            _path: &Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(SignalingDocument {
                render_called: self.render_called.clone(),
            }))
        }

        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            self.open_path(Path::new("signaling.pdf"), None)
        }
    }

    impl PdfDocument for SignalingDocument {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(10).expect("non-zero"))
        }

        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((100.0, 100.0))
        }

        fn render_page(
            &self,
            page_index: PageIndex,
            target_width: u32,
            target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            let _ = self.render_called.try_send(());
            let bytes = usize::try_from(target_width)
                .unwrap_or(0)
                .checked_mul(usize::try_from(target_height).unwrap_or(0))
                .and_then(|pixels| pixels.checked_mul(4))
                .unwrap_or(0);
            RawBitmap::new(target_width, target_height, vec![0; bytes]).map_err(|_| {
                PdfError::RenderingFailed {
                    page_index,
                    reason: "invalid bitmap".into(),
                }
            })
        }

        fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
            Ok(String::new())
        }

        fn extract_text_spans(&self, _page_index: PageIndex) -> Result<Vec<TextSpan>, PdfError> {
            Ok(Vec::new())
        }

        fn get_page_text_geometry(
            &self,
            _page_index: PageIndex,
        ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
            Err(PdfError::PlatformError("not supported".into()))
        }

        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }

        fn annotations(
            &self,
            _page: PageIndex,
        ) -> Result<Vec<barepdf_pdf::AnnotationRecord>, PdfError> {
            Ok(Vec::new())
        }
    }

    fn saturate_event_channel(event_tx: &Sender<RenderEvent>, document_id: DocumentId) {
        event_tx
            .try_send(RenderEvent::TextExtracted(Box::new(TextExtractedEvent {
                document_id,
                generation: 1,
                page_index: PageIndex::zero(),
                text: "saturated".into(),
                spans: Vec::new(),
            })))
            .expect("saturate event_tx");
    }

    fn thumbnail_job(document_id: DocumentId, request_id: u64, generation: u64) -> RenderJob {
        RenderJob {
            request_id: RequestId::new(request_id),
            generation,
            document_id,
            page_index: PageIndex::from_raw(5),
            target_width: 2,
            target_height: 2,
            rotation: Rotation::Degrees0,
            priority: Priority::Thumbnail,
            kind: RenderKind::Thumbnail,
        }
    }

    #[test]
    fn thumbnail_rendered_event_recovers_and_delivers_when_event_channel_clears_during_backoff() {
        let (_shutdown_tx, shutdown_rx) = crossbeam_channel::bounded(1);
        let (critical_tx, critical_rx) = crossbeam_channel::bounded(4);
        let (event_tx, event_rx) = crossbeam_channel::bounded(1);
        let (called_tx, called_rx) = crossbeam_channel::bounded(1);
        let pending_renders = Arc::new(Mutex::new(HashSet::new()));
        let mut worker = RenderWorker::new(
            SignalingBackend {
                render_called: called_tx,
            },
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::clone(&pending_renders),
            shutdown_rx,
            critical_tx,
            event_tx.clone(),
        );
        let doc_id = DocumentId::new(1);
        assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));
        assert!(matches!(
            critical_rx.try_recv(),
            Ok(RenderEvent::DocumentOpened { .. })
        ));

        saturate_event_channel(&event_tx, doc_id);
        let job = thumbnail_job(doc_id, 77, 1);
        pending_renders
            .lock()
            .unwrap()
            .insert(RenderRequestKey::from(&job));

        let consumer = std::thread::spawn(move || {
            called_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker began thumbnail render");
            std::thread::sleep(Duration::from_millis(4));
            let drained = event_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("drain saturated pre-existing event");
            assert!(matches!(drained, RenderEvent::TextExtracted(_)));
            event_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("thumbnail event arrives after backoff retry")
        });

        assert!(worker.render_page(&job));
        assert!(pending_renders.lock().unwrap().is_empty());
        assert!(matches!(critical_rx.try_recv(), Err(TryRecvError::Empty)));

        let delivered = consumer.join().expect("consumer thread succeeds");
        assert!(matches!(
            delivered,
            RenderEvent::PageRendered {
                request_id,
                document_id: id,
                kind: RenderKind::Thumbnail,
                ..
            } if request_id == RequestId::new(77) && id == doc_id
        ));
    }

    #[test]
    fn thumbnail_rendered_event_does_not_block_visible_page_or_hang_when_event_channel_stays_full()
    {
        let (_shutdown_tx, shutdown_rx) = crossbeam_channel::bounded(1);
        let (critical_tx, critical_rx) = crossbeam_channel::bounded(4);
        let (event_tx, _event_rx) = crossbeam_channel::bounded(1);
        let pending_renders = Arc::new(Mutex::new(HashSet::new()));
        let mut worker = RenderWorker::new(
            TestBackend,
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::clone(&pending_renders),
            shutdown_rx,
            critical_tx,
            event_tx.clone(),
        );
        let doc_id = DocumentId::new(1);
        assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));
        assert!(matches!(
            critical_rx.try_recv(),
            Ok(RenderEvent::DocumentOpened { .. })
        ));

        saturate_event_channel(&event_tx, doc_id);

        let thumb = thumbnail_job(doc_id, 88, 1);
        pending_renders
            .lock()
            .unwrap()
            .insert(RenderRequestKey::from(&thumb));

        let start = std::time::Instant::now();
        assert!(worker.render_page(&thumb));
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(pending_renders.lock().unwrap().is_empty());
        assert!(matches!(critical_rx.try_recv(), Err(TryRecvError::Empty)));

        assert!(worker.render_page(&RenderJob {
            request_id: RequestId::new(89),
            generation: 1,
            document_id: doc_id,
            page_index: PageIndex::zero(),
            target_width: 2,
            target_height: 2,
            rotation: Rotation::Degrees0,
            priority: Priority::Visible,
            kind: RenderKind::Page,
        }));
        assert!(matches!(
            critical_rx.try_recv(),
            Ok(RenderEvent::PageRendered {
                request_id,
                kind: RenderKind::Page,
                ..
            }) if request_id == RequestId::new(89)
        ));
    }

    #[test]
    fn thumbnail_emit_backoff_aborts_immediately_on_shutdown() {
        let (shutdown_tx, shutdown_rx) = crossbeam_channel::bounded(1);
        let (critical_tx, critical_rx) = crossbeam_channel::bounded(4);
        let (event_tx, _event_rx) = crossbeam_channel::bounded(1);
        let (called_tx, called_rx) = crossbeam_channel::bounded(1);
        let pending_renders = Arc::new(Mutex::new(HashSet::new()));
        let mut worker = RenderWorker::new(
            SignalingBackend {
                render_called: called_tx,
            },
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::clone(&pending_renders),
            shutdown_rx,
            critical_tx,
            event_tx.clone(),
        );
        let doc_id = DocumentId::new(1);
        assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));
        let _ = critical_rx.try_recv();

        saturate_event_channel(&event_tx, doc_id);
        let job = thumbnail_job(doc_id, 90, 1);
        pending_renders
            .lock()
            .unwrap()
            .insert(RenderRequestKey::from(&job));

        let killer = std::thread::spawn(move || {
            called_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker began thumbnail render");
            std::thread::sleep(Duration::from_millis(2));
            let _ = shutdown_tx.try_send(());
        });

        let start = std::time::Instant::now();
        let emitted = worker.render_page(&job);
        assert!(
            !emitted,
            "shutdown must abort thumbnail backoff immediately"
        );
        assert!(start.elapsed() < Duration::from_millis(200));
        assert!(pending_renders.lock().unwrap().is_empty());
        killer.join().expect("shutdown thread succeeds");
    }

    #[test]
    fn stale_thumbnail_during_backoff_skips_emit_without_waiting() {
        let (_shutdown_tx, shutdown_rx) = crossbeam_channel::bounded(1);
        let (critical_tx, critical_rx) = crossbeam_channel::bounded(4);
        let (event_tx, event_rx) = crossbeam_channel::bounded(1);
        let (called_tx, called_rx) = crossbeam_channel::bounded(1);
        let generation = Arc::new(AtomicU64::new(1));
        let pending_renders = Arc::new(Mutex::new(HashSet::new()));
        let mut worker = RenderWorker::new(
            SignalingBackend {
                render_called: called_tx,
            },
            MemoryBudget::new(1024 * 1024),
            Arc::clone(&generation),
            Arc::clone(&pending_renders),
            shutdown_rx,
            critical_tx,
            event_tx.clone(),
        );
        let doc_id = DocumentId::new(1);
        assert!(worker.open_document(doc_id, Path::new("dummy.pdf"), None));
        let _ = critical_rx.try_recv();

        saturate_event_channel(&event_tx, doc_id);
        let job = thumbnail_job(doc_id, 91, 1);
        pending_renders
            .lock()
            .unwrap()
            .insert(RenderRequestKey::from(&job));

        let bumper = std::thread::spawn(move || {
            called_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("worker began thumbnail render");
            std::thread::sleep(Duration::from_millis(3));
            generation.store(2, Ordering::Release);
            let drained = event_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("drain saturated pre-existing event");
            assert!(matches!(drained, RenderEvent::TextExtracted(_)));
            event_rx
        });

        assert!(worker.render_page(&job));
        assert!(pending_renders.lock().unwrap().is_empty());
        let event_rx = bumper.join().expect("bumper thread succeeds");
        assert!(
            matches!(event_rx.try_recv(), Err(TryRecvError::Empty)),
            "stale generation thumbnail must not be emitted once generation advances"
        );
    }

    struct PriorityTrackingDocument {
        interactive_calls: Arc<AtomicU64>,
        background_calls: Arc<AtomicU64>,
    }

    struct PriorityTrackingBackend {
        interactive_calls: Arc<AtomicU64>,
        background_calls: Arc<AtomicU64>,
    }

    impl PdfBackend for PriorityTrackingBackend {
        fn open_path(
            &self,
            _path: &Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(PriorityTrackingDocument {
                interactive_calls: Arc::clone(&self.interactive_calls),
                background_calls: Arc::clone(&self.background_calls),
            }))
        }

        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            self.open_path(Path::new("priority.pdf"), None)
        }
    }

    impl PdfDocument for PriorityTrackingDocument {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(2).expect("non-zero"))
        }

        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((100.0, 100.0))
        }

        fn render_page(
            &self,
            page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            RawBitmap::new(1, 1, vec![0; 4]).map_err(|_| PdfError::RenderingFailed {
                page_index,
                reason: "invalid bitmap".into(),
            })
        }

        fn extract_text(&self, _page_index: PageIndex) -> Result<String, PdfError> {
            Ok(String::new())
        }

        fn extract_text_spans(&self, _page_index: PageIndex) -> Result<Vec<TextSpan>, PdfError> {
            Ok(Vec::new())
        }

        fn get_page_text_geometry(
            &self,
            page_index: PageIndex,
        ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
            self.interactive_calls.fetch_add(1, Ordering::SeqCst);
            Ok(barepdf_core::PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }

        fn get_page_text_geometry_background(
            &self,
            page_index: PageIndex,
        ) -> Result<barepdf_core::PageTextGeometry, PdfError> {
            self.background_calls.fetch_add(1, Ordering::SeqCst);
            Ok(barepdf_core::PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }

        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }

        fn annotations(
            &self,
            _page: PageIndex,
        ) -> Result<Vec<barepdf_pdf::AnnotationRecord>, PdfError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn search_document_uses_background_text_geometry_priority() {
        let interactive_calls = Arc::new(AtomicU64::new(0));
        let background_calls = Arc::new(AtomicU64::new(0));
        let (_shutdown_tx, shutdown_rx) = unbounded();
        let (critical_tx, critical_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let mut worker = RenderWorker::new(
            PriorityTrackingBackend {
                interactive_calls: Arc::clone(&interactive_calls),
                background_calls: Arc::clone(&background_calls),
            },
            MemoryBudget::new(1024 * 1024),
            Arc::new(AtomicU64::new(1)),
            Arc::new(Mutex::new(HashSet::new())),
            shutdown_rx,
            critical_tx,
            event_tx,
        );
        let doc_id = DocumentId::new(10);
        assert!(worker.open_document(doc_id, Path::new("priority.pdf"), None));
        assert!(matches!(
            critical_rx.try_recv(),
            Ok(RenderEvent::DocumentOpened { .. })
        ));

        assert!(worker.search_document(doc_id, "needle".to_string(), None));
        assert!(matches!(
            critical_rx.try_recv(),
            Ok(RenderEvent::SearchResults(_))
        ));
        assert_eq!(background_calls.load(Ordering::SeqCst), 2);
        assert_eq!(interactive_calls.load(Ordering::SeqCst), 0);

        // On-demand fetch for visible selection/links keeps interactive priority.
        assert!(worker.fetch_text_geometry(doc_id, 1, PageIndex::zero()));
        assert!(matches!(
            event_rx.try_recv(),
            Ok(RenderEvent::TextGeometryFetched(_))
        ));
        assert_eq!(interactive_calls.load(Ordering::SeqCst), 1);
        assert_eq!(background_calls.load(Ordering::SeqCst), 2);
    }
}
