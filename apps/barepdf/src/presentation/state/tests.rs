use super::caches::PageOverlayCache;
use super::sessions::{CropPreviewState, CROP_PREVIEW_REQUEST_MASK, PRINT_PREVIEW_REQUEST_MASK};
use super::*;
use crate::application::ActiveToolJob;
use crate::infrastructure::{CancellationToken, ToolJobKey};
use barepdf_core::{PageIndex, PageTextGeometry};
use barepdf_render::RenderGeneration;
use slint::Image;
use std::path::PathBuf;

fn doc_id(raw: u64) -> DocumentId {
    DocumentId::new(raw).expect("non-zero test document id")
}

fn page(raw: u32) -> PageIndex {
    PageIndex::checked_new(raw).expect("valid test page index")
}

#[test]
fn application_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Application>();
}

#[test]
fn active_stroke_stamp_is_32_bytes() {
    assert_eq!(std::mem::size_of::<ActiveStrokeStamp>(), 32);
}

#[test]
fn update_resize_and_scroll_keep_pump_active() {
    let now = Instant::now();
    let mut app = AppState::new(UserPreferences::default());

    assert!(app.update.begin_check());
    assert!(app.pump_requires_active(now));
    app.update.mark_current();
    app.resize_changed_at = Some(now);
    assert!(app.pump_requires_active(now));
    app.resize_changed_at = None;
    app.last_user_scroll_at = Some(now);
    assert!(app.pump_requires_active(now));
}

#[test]
fn render_command_wake_has_bounded_active_window() {
    let mut app = AppState::new(UserPreferences::default());
    app.wake_pump();

    assert!(app.pump_requires_active(Instant::now()));
    assert!(!app.pump_requires_active(Instant::now() + Duration::from_secs(1)));
}

#[test]
fn missing_visible_render_keeps_pump_active() {
    let mut app = AppState::new(UserPreferences::default());
    let document_id = doc_id(1);
    app.application
        .begin_open(document_id, PathBuf::from("fixture.pdf"), Instant::now());
    assert!(matches!(
        app.application.opened(document_id, 1, 10_000),
        crate::application::OpenTransition::Ready(_)
    ));
    app.visible_page_indices.push(page(0));

    assert!(app.pump_requires_active(Instant::now()));
}

#[test]
fn kinetic_scroll_keeps_pump_active_and_decays_correctly() {
    let mut app = AppState::new(UserPreferences::default());
    let now = Instant::now();
    assert!(!app.pump_requires_active(now));

    app.kinetic_scroll.start(20.0);
    assert!(app.kinetic_scroll.active);
    assert_eq!(app.kinetic_scroll.velocity_y, 20.0);
    assert!(app.pump_requires_active(now));

    app.kinetic_scroll.cancel();
    assert!(!app.kinetic_scroll.active);
    assert_eq!(app.kinetic_scroll.velocity_y, 0.0);
    assert!(!app.pump_requires_active(now));
}

#[test]
fn active_tool_job_and_background_io_keep_unified_pump_active_without_250ms_lag() {
    let mut app = AppState::new(UserPreferences::default());
    let now = Instant::now();
    assert!(!app.pump_requires_active(now));

    app.tool_controller.set_active_for_test(Some(ActiveToolJob {
        key: ToolJobKey::new(1, 1, 1),
        cancellation: CancellationToken::new(),
    }));
    assert!(app.pump_requires_active(now));
    app.tool_controller.clear_active();
    assert!(!app.pump_requires_active(now));
}

#[test]
fn failed_visible_page_does_not_cause_infinite_60hz_pump_polling() {
    let mut app = AppState::new(UserPreferences::default());
    let document_id = doc_id(1);
    app.application
        .begin_open(document_id, PathBuf::from("fixture.pdf"), Instant::now());
    assert!(matches!(
        app.application.opened(document_id, 1, 10_000),
        crate::application::OpenTransition::Ready(_)
    ));
    app.visible_page_indices.push(page(0));
    assert!(app.pump_requires_active(Instant::now()));

    // When page render fails, marking the page in failed_pages stops infinite 60Hz polling
    app.failed_pages.insert((document_id, page(0)));
    assert!(!app.pump_requires_active(Instant::now()));
}

#[test]
fn budget_evicted_visible_page_does_not_cause_infinite_60hz_pump_polling() {
    let mut app = AppState::new(UserPreferences::default());
    let document_id = doc_id(1);
    app.application
        .begin_open(document_id, PathBuf::from("fixture.pdf"), Instant::now());
    assert!(matches!(
        app.application.opened(document_id, 5, 10_000),
        crate::application::OpenTransition::Ready(_)
    ));
    app.visible_page_indices = vec![page(0), page(1), page(2), page(3), page(4)];
    assert!(app.pump_requires_active(Instant::now()));

    for p in 1..=4 {
        app.page_images
            .insert(document_id, p, RenderKind::Page, Image::default(), 1024);
    }
    // Page 0 was evicted due to tight cache budget
    app.budget_evicted_pages.insert((document_id, page(0)));
    assert!(!app.pump_requires_active(Instant::now()));
}

#[test]
fn text_geometry_is_isolated_by_document() {
    let mut cache = TextGeometryCache::new();
    let first = doc_id(1);
    let second = doc_id(2);
    cache.insert(
        first,
        0,
        PageTextGeometry {
            page_index: PageIndex::zero(),
            glyphs: Vec::new(),
            links: Vec::new(),
        },
    );

    assert!(cache.contains_key(first, 0));
    assert!(!cache.contains_key(second, 0));
    assert!(cache.get(second, 0).is_none());
}

#[test]
fn page_overlay_cache_serves_matching_dimensions_and_tracks_hits_and_misses() {
    let doc = doc_id(1);
    let mut cache = PageOverlayCache::default();

    assert!(cache.get(doc, 0, 100, 50).is_none(), "empty cache misses");
    assert_eq!(cache.misses, 1);
    assert_eq!(cache.hits, 0);

    cache.insert(doc, 0, 100, 50, Image::default());
    assert!(
        cache.get(doc, 0, 100, 50).is_some(),
        "matching dims must hit"
    );
    assert_eq!(cache.hits, 1);

    assert!(
        cache.get(doc, 0, 101, 50).is_none(),
        "dimension mismatch must miss (stale entry)"
    );
    assert_eq!(cache.misses, 2);
    assert_eq!(cache.hits, 1);

    assert!(
        cache.get(doc_id(2), 0, 100, 50).is_none(),
        "other document must miss"
    );
    assert_eq!(cache.misses, 3);
}

#[test]
fn page_overlay_cache_invalidates_page_and_document_selectively() {
    let doc = doc_id(1);
    let other = doc_id(2);
    let mut cache = PageOverlayCache::default();
    cache.insert(doc, 0, 100, 50, Image::default());
    cache.insert(doc, 1, 100, 50, Image::default());
    cache.insert(other, 0, 100, 50, Image::default());

    cache.remove_page(doc, 0);
    assert!(cache.get(doc, 0, 100, 50).is_none());
    assert!(
        cache.get(doc, 1, 100, 50).is_some(),
        "sibling page must survive"
    );
    assert!(
        cache.get(other, 0, 100, 50).is_some(),
        "other document must survive"
    );

    cache.clear_document(doc);
    assert!(cache.get(doc, 1, 100, 50).is_none());
    assert_eq!(cache.total_bytes(), 100 * 50 * 4);
    assert!(
        cache.get(other, 0, 100, 50).is_some(),
        "other document must survive document clear"
    );
}

#[test]
fn page_overlay_cache_caps_entries_and_rejects_empty_images() {
    let doc = doc_id(1);
    let mut cache = PageOverlayCache::default();

    cache.insert(doc, 0, 0, 0, Image::default());
    assert!(cache.get(doc, 0, 0, 0).is_none(), "empty dims not cached");

    for page in 0..12u32 {
        cache.insert(doc, page, 10, 10, Image::default());
    }
    assert!(
        cache.entries_len() <= PageOverlayCache::MAX_ENTRIES,
        "cache must stay bounded"
    );
    assert!(
        cache.get(doc, 11, 10, 10).is_some(),
        "most recent page must remain cached"
    );
}

#[test]
fn page_overlay_cache_evicts_least_recently_used_entry_instead_of_clearing() {
    let doc = doc_id(1);
    let mut cache = PageOverlayCache::default();

    let max_entries = u32::try_from(PageOverlayCache::MAX_ENTRIES).expect("cache bound fits u32");
    for page in 0..max_entries {
        cache.insert(doc, page, 10, 10, Image::default());
    }
    assert!(
        cache.get(doc, 0, 10, 10).is_some(),
        "touching page 0 promotes it to most-recently-used"
    );

    cache.insert(doc, 8, 10, 10, Image::default());
    assert_eq!(cache.entries_len(), PageOverlayCache::MAX_ENTRIES);
    assert!(
        cache.get(doc, 1, 10, 10).is_none(),
        "least-recently-used page 1 must be evicted"
    );
    assert!(
        cache.get(doc, 0, 10, 10).is_some(),
        "recently accessed page 0 must survive"
    );
    for page in 2..=8u32 {
        assert!(
            cache.get(doc, page, 10, 10).is_some(),
            "surviving page {page} must stay cached"
        );
    }
}

#[test]
fn page_overlay_cache_enforces_byte_budget_with_lru_eviction() {
    let doc = doc_id(1);
    let mut cache = PageOverlayCache::default();

    // 1000 * 2500 * 4 = 10_000_000 bytes (~9.54 MB) per entry; 3 entries exceed 24 MB.
    cache.insert(doc, 0, 1000, 2500, Image::default());
    cache.insert(doc, 1, 1000, 2500, Image::default());
    assert_eq!(cache.entries_len(), 2);
    assert_eq!(cache.total_bytes(), 20_000_000);

    // Promote page 0 so page 1 is LRU.
    assert!(cache.get(doc, 0, 1000, 2500).is_some());

    cache.insert(doc, 2, 1000, 2500, Image::default());
    assert!(cache.total_bytes() <= PageOverlayCache::MAX_BYTES);
    assert_eq!(cache.entries_len(), 2);
    assert!(cache.get(doc, 1, 1000, 2500).is_none());
    assert!(cache.get(doc, 0, 1000, 2500).is_some());
    assert!(cache.get(doc, 2, 1000, 2500).is_some());

    // Oversized overlay (> MAX_BYTES) is rejected without modifying existing entries.
    cache.insert(doc, 3, 4096, 4096, Image::default());
    assert_eq!(cache.entries_len(), 2);
    assert_eq!(cache.total_bytes(), 20_000_000);
}

#[test]
fn thumbnail_cache_can_invalidate_one_page_without_evicting_siblings() {
    let mut cache = UiImageCache::new(32);
    let first = doc_id(1);
    cache.insert(first, 0, RenderKind::Thumbnail, Image::default(), 4);
    cache.insert(first, 1, RenderKind::Thumbnail, Image::default(), 4);

    cache.remove_page(first, 0);

    assert!(!cache.contains_key(first, 0, RenderKind::Thumbnail));
    assert!(cache.contains_key(first, 1, RenderKind::Thumbnail));
}

#[test]
fn ui_image_cache_ignores_zero_byte_entries() {
    let mut cache = UiImageCache::new(1024);
    let doc = doc_id(1);
    let evicted = cache.insert(doc, 0, RenderKind::Page, Image::default(), 0);
    assert!(evicted.is_empty());
    assert!(!cache.contains_key(doc, 0, RenderKind::Page));
    assert_eq!(cache.bytes(), 0);
}

#[test]
fn page_image_cache_holds_multiple_large_pages_without_thrashing() {
    let mut cache = UiImageCache::new(super::super::ui::UI_IMAGE_CACHE_BUDGET);
    let doc = doc_id(1);
    let page_bytes = 24 * 1024 * 1024; // ~24MB per 350% A4 page

    cache.insert(doc, 0, RenderKind::Page, Image::default(), page_bytes);
    cache.insert(doc, 1, RenderKind::Page, Image::default(), page_bytes);

    assert!(cache.contains_key(doc, 0, RenderKind::Page));
    assert!(cache.contains_key(doc, 1, RenderKind::Page));
}

#[test]
fn adaptive_budget_scales_correctly_with_zoom() {
    assert_eq!(
        adaptive_cache_budget(ZoomFactor::new(1.0)),
        24 * 1024 * 1024
    );
    assert_eq!(
        adaptive_cache_budget(ZoomFactor::new(1.25)),
        24 * 1024 * 1024
    );
    assert_eq!(
        adaptive_cache_budget(ZoomFactor::new(1.5)),
        48 * 1024 * 1024
    );
    assert_eq!(
        adaptive_cache_budget(ZoomFactor::new(2.0)),
        48 * 1024 * 1024
    );
    assert_eq!(
        adaptive_cache_budget(ZoomFactor::new(2.5)),
        64 * 1024 * 1024
    );
    assert_eq!(
        adaptive_cache_budget(ZoomFactor::new(3.5)),
        64 * 1024 * 1024
    );
}

#[test]
fn cache_evicts_lru_pages_when_zoom_decreases() {
    let mut app = AppState::new(UserPreferences::default());
    let doc = doc_id(1);
    let page_bytes = 20 * 1024 * 1024; // 20 MB

    // Set zoom to 350% -> 64 MB budget
    app.update_cache_budget_for_zoom(ZoomFactor::new(3.5));
    assert_eq!(app.page_images.budget(), 64 * 1024 * 1024);

    // Insert 3 pages (3 * 20 MB = 60 MB, fits in 64 MB)
    app.page_images
        .insert(doc, 0, RenderKind::Page, Image::default(), page_bytes);
    app.page_images
        .insert(doc, 1, RenderKind::Page, Image::default(), page_bytes);
    app.page_images
        .insert(doc, 2, RenderKind::Page, Image::default(), page_bytes);

    assert_eq!(app.page_images.bytes(), 60 * 1024 * 1024);
    assert!(app.page_images.contains_key(doc, 0, RenderKind::Page));
    assert!(app.page_images.contains_key(doc, 1, RenderKind::Page));
    assert!(app.page_images.contains_key(doc, 2, RenderKind::Page));

    // Decrease zoom to 100% -> 24 MB budget
    app.update_cache_budget_for_zoom(ZoomFactor::new(1.0));
    assert_eq!(app.page_images.budget(), 24 * 1024 * 1024);

    // Under 24 MB budget, only 1 page of 20MB can fit (oldest 2 evicted)
    assert!(app.page_images.bytes() <= 24 * 1024 * 1024);
    assert_eq!(app.page_images.bytes(), 20 * 1024 * 1024);
    assert!(!app.page_images.contains_key(doc, 0, RenderKind::Page));
    assert!(!app.page_images.contains_key(doc, 1, RenderKind::Page));
    assert!(app.page_images.contains_key(doc, 2, RenderKind::Page));
}

#[test]
fn tab_switch_evicts_cache_if_exceeding_new_tab_budget() {
    let mut app = AppState::new(UserPreferences::default());
    let doc1 = doc_id(1);
    let doc2 = doc_id(2);

    // Tab 1 at 350% zoom (64MB budget)
    app.update_cache_budget_for_zoom(ZoomFactor::new(3.5));
    let page_bytes = 20 * 1024 * 1024; // 20 MB each
    app.page_images
        .insert(doc1, 0, RenderKind::Page, Image::default(), page_bytes);
    app.page_images
        .insert(doc1, 1, RenderKind::Page, Image::default(), page_bytes);
    app.page_images
        .insert(doc1, 2, RenderKind::Page, Image::default(), page_bytes);
    assert_eq!(app.page_images.bytes(), 60 * 1024 * 1024);

    // Switching to Tab 2 which is at 100% zoom (24MB budget)
    let tab2_zoom = ZoomFactor::new(1.0);
    app.update_cache_budget_for_zoom(tab2_zoom);
    assert_eq!(app.page_images.budget(), 24 * 1024 * 1024);
    assert!(app.page_images.bytes() <= 24 * 1024 * 1024);
    assert_eq!(app.page_images.bytes(), 20 * 1024 * 1024);

    // Add page for doc2 (4 MB -> 20 + 4 = 24 MB)
    app.page_images
        .insert(doc2, 0, RenderKind::Page, Image::default(), 4 * 1024 * 1024);
    assert_eq!(app.page_images.bytes(), 24 * 1024 * 1024);
    assert!(app.page_images.contains_key(doc2, 0, RenderKind::Page));
}

#[test]
fn ui_image_cache_evict_outside_window_and_other_documents() {
    let mut cache = UiImageCache::new(1024);
    let doc1 = doc_id(1);
    let doc2 = doc_id(2);

    for p in 0..8 {
        cache.insert(doc1, p, RenderKind::Page, Image::default(), 100);
    }
    cache.insert(doc2, 0, RenderKind::Page, Image::default(), 100);
    assert_eq!(cache.bytes(), 900);

    // Keep window 2..=6 (±2 around page 4) for doc1
    let freed = cache.evict_outside_window(doc1, 2, 6);
    assert_eq!(freed, 300);
    assert_eq!(cache.bytes(), 600);
    assert!(!cache.contains_key(doc1, 0, RenderKind::Page));
    assert!(!cache.contains_key(doc1, 1, RenderKind::Page));
    assert!(!cache.contains_key(doc1, 7, RenderKind::Page));
    for p in 2..=6 {
        assert!(cache.contains_key(doc1, p, RenderKind::Page));
    }
    assert!(cache.contains_key(doc2, 0, RenderKind::Page));

    let freed_other = cache.evict_other_documents(doc1);
    assert_eq!(freed_other, 100);
    assert_eq!(cache.bytes(), 500);
    assert!(!cache.contains_key(doc2, 0, RenderKind::Page));
}

#[test]
fn multi_tab_switch_preserves_dimensions_and_layout() {
    let mut app = AppState::new(UserPreferences::default());
    let doc1 = doc_id(1);
    app.application
        .begin_open(doc1, PathBuf::from("large.pdf"), Instant::now());
    let _ = app.application.opened(doc1, 50, 10_000);
    app.set_page_dimensions(Arc::new(vec![(595.0, 842.0); 50]));
    app.set_first_page_dimensions((595.0, 842.0));
    app.bump_dimensions_revision();
    app.set_next_dimensions_start(51);
    app.set_outline(Arc::new(vec![OutlineNode {
        title: "Intro".into(),
        page_index: Some(0),
        children: Vec::new(),
    }]));

    let tab1_id = app.application.tabs.active_id().unwrap();

    let doc2 = doc_id(2);
    let _ = app
        .application
        .tabs
        .open(PathBuf::from("small.pdf"), "small".into());
    let tab2_id = app.application.tabs.active_id().unwrap();
    assert_ne!(tab1_id, tab2_id);
    app.application
        .begin_open(doc2, PathBuf::from("small.pdf"), Instant::now());
    let _ = app.application.opened(doc2, 10, 10_000);
    app.set_page_dimensions(Arc::new(vec![(612.0, 792.0); 10]));
    app.set_first_page_dimensions((612.0, 792.0));
    app.bump_dimensions_revision();
    app.set_next_dimensions_start(11);
    app.set_outline(Arc::new(Vec::new()));

    assert_eq!(app.page_count(), 10);
    assert_eq!(app.page_dimensions().len(), 10);

    assert!(app.application.tabs.activate(tab1_id));

    assert_eq!(app.page_count(), 50);
    assert_eq!(app.page_dimensions().len(), 50);
    assert_eq!(app.first_page_dimensions(), (595.0, 842.0));
    assert_eq!(app.dimensions_revision(), 1);
    assert_eq!(app.next_dimensions_start(), 51);
    assert_eq!(app.outline().len(), 1);
    assert_eq!(app.outline()[0].title, "Intro");

    app.layout = ContinuousLayout::compute(
        app.page_dimensions(),
        800,
        600,
        ZoomMode::FitPage,
        1.0,
        10.0,
    );
    assert_eq!(app.layout.pages.len(), 50);
}

#[test]
fn window_mode_state_transitions_follow_contract() {
    let mut app = AppState::new(UserPreferences::default());
    assert_eq!(app.window_mode, WindowMode::Normal);

    // WindowMode::Normal -> request_presentation_mode -> WindowMode::Presentation
    assert!(app.request_presentation_mode());
    assert_eq!(app.window_mode, WindowMode::Presentation);
    // Redundant call is a no-op returning false
    assert!(!app.request_presentation_mode());

    // WindowMode::Presentation -> request_exit_special_mode -> WindowMode::Normal
    assert!(app.request_exit_special_mode());
    assert_eq!(app.window_mode, WindowMode::Normal);
    // Redundant call is a no-op returning false
    assert!(!app.request_exit_special_mode());

    // WindowMode::Presentation -> request_toggle_fullscreen -> WindowMode::Normal
    // (F11 in presentation mode returns directly to normal mode)
    assert!(app.request_presentation_mode());
    assert_eq!(app.window_mode, WindowMode::Presentation);
    assert_eq!(app.request_toggle_fullscreen(), WindowMode::Normal);
    assert_eq!(app.window_mode, WindowMode::Normal);

    // WindowMode::Normal -> request_toggle_fullscreen -> WindowMode::FullScreen -> request_toggle_fullscreen -> WindowMode::Normal
    assert_eq!(app.request_toggle_fullscreen(), WindowMode::FullScreen);
    assert_eq!(app.window_mode, WindowMode::FullScreen);
    assert_eq!(app.request_toggle_fullscreen(), WindowMode::Normal);
    assert_eq!(app.window_mode, WindowMode::Normal);

    // ESC from FullScreen returns to Normal
    assert_eq!(app.request_toggle_fullscreen(), WindowMode::FullScreen);
    assert!(app.request_exit_special_mode());
    assert_eq!(app.window_mode, WindowMode::Normal);
}

#[test]
fn multi_tab_document_layout_isolation_across_multiple_switches() {
    let mut app = AppState::new(UserPreferences::default());

    // Setup Tab 1: 50 pages A4
    let doc1 = doc_id(101);
    app.application
        .begin_open(doc1, PathBuf::from("doc1.pdf"), Instant::now());
    let _ = app.application.opened(doc1, 50, 10_000);
    let tab1_id = app.application.tabs.active_id().unwrap();

    app.set_page_dimensions(Arc::new(vec![(595.0, 842.0); 50]));
    app.set_first_page_dimensions((595.0, 842.0));
    app.bump_dimensions_revision();
    app.bump_dimensions_revision();
    app.bump_dimensions_revision();
    app.set_next_dimensions_start(51);
    app.set_outline(Arc::new(vec![OutlineNode {
        title: "Doc 1 Intro".into(),
        page_index: Some(0),
        children: Vec::new(),
    }]));

    // Setup Tab 2: 10 pages Letter
    let doc2 = doc_id(202);
    let _ = app
        .application
        .tabs
        .open(PathBuf::from("doc2.pdf"), "doc2".into());
    let tab2_id = app.application.tabs.active_id().unwrap();
    assert_ne!(tab1_id, tab2_id);

    app.application
        .begin_open(doc2, PathBuf::from("doc2.pdf"), Instant::now());
    let _ = app.application.opened(doc2, 10, 10_000);

    app.set_page_dimensions(Arc::new(vec![(612.0, 792.0); 10]));
    app.set_first_page_dimensions((612.0, 792.0));
    app.bump_dimensions_revision();
    app.set_next_dimensions_start(11);
    app.set_outline(Arc::new(vec![
        OutlineNode {
            title: "Chapter 1".into(),
            page_index: Some(0),
            children: Vec::new(),
        },
        OutlineNode {
            title: "Chapter 2".into(),
            page_index: Some(4),
            children: Vec::new(),
        },
    ]));

    // Switch to Tab 1
    assert!(app.application.tabs.activate(tab1_id));
    app.restore_active_tab_layout();

    assert_eq!(app.page_count(), 50);
    assert_eq!(app.page_dimensions().len(), 50);
    assert_eq!(app.first_page_dimensions(), (595.0, 842.0));
    assert_eq!(app.dimensions_revision(), 3);
    assert_eq!(app.next_dimensions_start(), 51);
    assert_eq!(app.outline().len(), 1);
    assert_eq!(app.outline()[0].title, "Doc 1 Intro");
    app.layout = ContinuousLayout::compute(
        app.page_dimensions(),
        800,
        600,
        ZoomMode::FitPage,
        1.0,
        10.0,
    );
    assert_eq!(app.layout.pages.len(), 50);

    // Switch to Tab 2
    assert!(app.application.tabs.activate(tab2_id));
    app.restore_active_tab_layout();

    assert_eq!(app.page_count(), 10);
    assert_eq!(app.page_dimensions().len(), 10);
    assert_eq!(app.first_page_dimensions(), (612.0, 792.0));
    assert_eq!(app.dimensions_revision(), 1);
    assert_eq!(app.next_dimensions_start(), 11);
    assert_eq!(app.outline().len(), 2);
    assert_eq!(app.outline()[0].title, "Chapter 1");
    assert_eq!(app.outline()[1].title, "Chapter 2");
    app.layout = ContinuousLayout::compute(
        app.page_dimensions(),
        800,
        600,
        ZoomMode::FitPage,
        1.0,
        10.0,
    );
    assert_eq!(app.layout.pages.len(), 10);

    // Switch back to Tab 1 once more to prove idempotency
    assert!(app.application.tabs.activate(tab1_id));
    app.restore_active_tab_layout();
    assert_eq!(app.page_count(), 50);
    assert_eq!(app.page_dimensions().len(), 50);
    assert_eq!(app.outline().len(), 1);
}

#[test]
fn adaptive_image_cache_eviction_and_oversized_rejection() {
    let budget = 100;
    let mut cache = UiImageCache::new(budget);
    let doc = doc_id(1);

    // 1. Oversized image (> budget) must be rejected without increasing bytes
    cache.insert(doc, 0, RenderKind::Page, Image::default(), 150);
    assert!(!cache.contains_key(doc, 0, RenderKind::Page));
    assert_eq!(cache.bytes(), 0);

    // 2. Insert two items within budget: 40 + 40 = 80 <= 100
    cache.insert(doc, 1, RenderKind::Page, Image::default(), 40);
    cache.insert(doc, 2, RenderKind::Page, Image::default(), 40);
    assert_eq!(cache.bytes(), 80);
    assert!(cache.contains_key(doc, 1, RenderKind::Page));
    assert!(cache.contains_key(doc, 2, RenderKind::Page));

    // 3. Access page 1 to make it most-recently used
    let _ = cache.get(doc, 1, RenderKind::Page);

    // 4. Insert another item of 40 bytes: total becomes 80 + 40 = 120 > 100
    // LRU entry (page 2, since page 1 was accessed) must be evicted!
    cache.insert(doc, 3, RenderKind::Page, Image::default(), 40);
    assert_eq!(cache.bytes(), 80);
    assert!(cache.contains_key(doc, 1, RenderKind::Page));
    assert!(!cache.contains_key(doc, 2, RenderKind::Page));
    assert!(cache.contains_key(doc, 3, RenderKind::Page));

    // 5. Remove document purges all remaining entries and resets byte count
    cache.remove_document(doc);
    assert_eq!(cache.bytes(), 0);
    assert!(!cache.contains_key(doc, 1, RenderKind::Page));
    assert!(!cache.contains_key(doc, 3, RenderKind::Page));
}

#[test]
fn wave2_task4_state_fields_and_constants_defaults() {
    assert_eq!(ERASER_RADII, [0.015, 0.028, 0.048, 0.075]);
    let app = AppState::new(UserPreferences::default());
    assert!(app.drawing.is_pan());
    assert_eq!(app.drawing.drawing_eraser_size_index, 1);
    assert!(!app.drawing.drawing_toolbar_at_bottom);
    assert_eq!(app.drawing.sign_pen_thickness, 2.0);
    assert_eq!(app.drawing.last_eraser_point, None);
    assert!(app.drawing.annotation_history.is_empty());
    assert_eq!(app.drawing.committed_overlay_cache, None);
}

#[test]
fn modular_sessions_defaults() {
    let mut app = AppState::new(UserPreferences::default());
    assert_eq!(app.search.search_matches, []);
    assert!(app.search.search_query.is_none());
    assert_eq!(app.search.active_search_match, 0);

    assert_eq!(app.print.cached_printers, []);
    assert!(!app.print.print_preview.open);

    assert_eq!(app.tools.tools_merge_files, Vec::<PathBuf>::new());
    assert_eq!(app.tools.next_tool_job_id, 1);
    assert_eq!(app.tools.tool_source_token, 1);
    assert!(!app.tool_controller.is_busy());

    assert!(app.drawing.is_pan());
    assert_eq!(app.drawing.drawing_width_pts, 4.0);
    app.activate_drawing_tool(DrawingTool::Eraser);
    assert!(app.drawing.is_eraser());
    assert!(!app.drawing.is_pan());
}

#[test]
fn capture_and_apply_active_tab_view_isolates_full_view_state_across_tabs() {
    let mut app = AppState::new(UserPreferences::default());

    let doc1 = doc_id(1);
    app.application
        .begin_open(doc1, PathBuf::from("tab1.pdf"), Instant::now());
    let _ = app.application.opened(doc1, 20, 10_000);
    let tab1_id = app.application.tabs.active_id().expect("tab 1 active");

    app.set_current_page(page(7));
    app.set_zoom_mode(ZoomMode::Custom(ZoomFactor::new(2.5)));
    app.set_zoom_factor(ZoomFactor::new(2.5));
    app.set_rotation(Rotation::Degrees90);
    app.set_page_dimensions(Arc::new(vec![(595.0, 842.0); 20]));
    app.set_first_page_dimensions((595.0, 842.0));
    app.bump_dimensions_revision();
    app.set_next_dimensions_start(21);
    app.capture_active_tab_view(-420.0, false, barepdf_core::SidebarTab::Outline);

    let doc2 = doc_id(2);
    let _ = app
        .application
        .tabs
        .open(PathBuf::from("tab2.pdf"), "tab2".into());
    let tab2_id = app.application.tabs.active_id().expect("tab 2 active");
    assert_ne!(tab1_id, tab2_id);
    app.application
        .begin_open(doc2, PathBuf::from("tab2.pdf"), Instant::now());
    let _ = app.application.opened(doc2, 8, 10_000);

    app.set_current_page(page(2));
    app.set_zoom_mode(ZoomMode::FitWidth);
    app.set_zoom_factor(ZoomFactor::new(1.0));
    app.set_rotation(Rotation::Degrees270);
    app.set_page_dimensions(Arc::new(vec![(612.0, 792.0); 8]));
    app.set_first_page_dimensions((612.0, 792.0));
    app.bump_dimensions_revision();
    app.set_next_dimensions_start(9);
    app.capture_active_tab_view(-128.0, true, barepdf_core::SidebarTab::Bookmarks);

    // Switch back to Tab 1 and verify no leakage from Tab 2
    assert!(app.application.tabs.activate(tab1_id));
    let view1 = app.apply_active_tab_view().expect("restored tab 1 view");
    assert_eq!(app.current_page(), page(7));
    assert_eq!(app.zoom_mode(), ZoomMode::Custom(ZoomFactor::new(2.5)));
    assert_eq!(app.zoom_factor(), ZoomFactor::new(2.5));
    assert_eq!(app.rotation(), Rotation::Degrees90);
    assert!((app.last_scroll_y - (-420.0)).abs() < f32::EPSILON);
    assert!((view1.scroll_y - (-420.0)).abs() < f32::EPSILON);
    assert!(!view1.sidebar_visible);
    assert_eq!(view1.sidebar_tab, barepdf_core::SidebarTab::Outline);
    assert_eq!(app.page_dimensions().len(), 20);
    assert_eq!(app.page_images.budget(), 64 * 1024 * 1024);

    // Switch back to Tab 2 and verify no leakage from Tab 1
    assert!(app.application.tabs.activate(tab2_id));
    let view2 = app.apply_active_tab_view().expect("restored tab 2 view");
    assert_eq!(app.current_page(), page(2));
    assert_eq!(app.zoom_mode(), ZoomMode::FitWidth);
    assert_eq!(app.zoom_factor(), ZoomFactor::new(1.0));
    assert_eq!(app.rotation(), Rotation::Degrees270);
    assert!((app.last_scroll_y - (-128.0)).abs() < f32::EPSILON);
    assert!((view2.scroll_y - (-128.0)).abs() < f32::EPSILON);
    assert!(view2.sidebar_visible);
    assert_eq!(view2.sidebar_tab, barepdf_core::SidebarTab::Bookmarks);
    assert_eq!(app.page_dimensions().len(), 8);
    assert_eq!(app.page_images.budget(), 24 * 1024 * 1024);
}

#[test]
fn document_password_lifecycle_stores_promotes_and_clears() {
    let mut app = AppState::new(UserPreferences::default());
    let doc1 = doc_id(1);
    let doc2 = doc_id(2);
    let doc3 = doc_id(3);

    app.set_pending_document_password(doc1, Some(SecretPassword::new("first-pass".into())));
    app.set_pending_document_password(doc1, Some(SecretPassword::new("second-pass".into())));
    assert_eq!(
        app.pending_document_password(doc1)
            .map(SecretPassword::expose),
        Some("second-pass")
    );
    assert!(app.document_password(doc1).is_none());

    app.finalize_opened_document_password(doc1);
    assert!(app.pending_document_password(doc1).is_none());
    assert_eq!(
        app.document_password(doc1).map(SecretPassword::expose),
        Some("second-pass")
    );
    let redacted = format!("{:?}", app.document_password(doc1));
    assert!(redacted.contains("[REDACTED]"));
    assert!(!redacted.contains("second-pass"));

    app.set_pending_document_password(doc2, Some(SecretPassword::new("doc2-secret".into())));
    app.finalize_opened_document_password(doc2);
    assert_eq!(
        app.document_password(doc2).map(SecretPassword::expose),
        Some("doc2-secret")
    );

    // Re-opening doc1 without password clears prior active password without touching doc2.
    app.set_pending_document_password(doc1, None);
    app.finalize_opened_document_password(doc1);
    assert!(app.document_password(doc1).is_none());
    assert_eq!(
        app.document_password(doc2).map(SecretPassword::expose),
        Some("doc2-secret")
    );

    // Clearing pending vs active vs all.
    app.set_pending_document_password(doc3, Some(SecretPassword::new("pending-only".into())));
    app.clear_pending_document_password(doc3);
    assert!(app.pending_document_password(doc3).is_none());

    app.clear_document_passwords(doc2);
    assert!(app.document_password(doc2).is_none());

    app.set_pending_document_password(doc1, Some(SecretPassword::new("p1".into())));
    app.set_pending_document_password(doc2, Some(SecretPassword::new("p2".into())));
    app.finalize_opened_document_password(doc2);
    app.clear_all_document_passwords();
    assert!(app.pending_document_password(doc1).is_none());
    assert!(app.document_password(doc2).is_none());
}

#[test]
fn ui_image_cache_evict_outside_windows_keeps_disjoint_ranges_and_ignores_empty() {
    let mut cache = UiImageCache::new(4096);
    let doc1 = doc_id(1);
    let doc2 = doc_id(2);

    for p in 0..20 {
        cache.insert(doc1, p, RenderKind::Thumbnail, Image::default(), 100);
    }
    cache.insert(doc2, 0, RenderKind::Thumbnail, Image::default(), 100);
    assert_eq!(cache.bytes(), 2100);

    // Empty keep_ranges deletes nothing.
    assert_eq!(cache.evict_outside_windows(doc1, &[]), 0);
    assert_eq!(cache.bytes(), 2100);

    // Keep both sidebar window (0..=4) and PDF Tools window (14..=17) simultaneously.
    let freed = cache.evict_outside_windows(doc1, &[(0, 4), (14, 17)]);
    assert_eq!(freed, 1100);
    assert_eq!(cache.bytes(), 1000);
    for p in 0..20 {
        let expected = (0..=4).contains(&p) || (14..=17).contains(&p);
        assert_eq!(
            cache.contains_key(doc1, p, RenderKind::Thumbnail),
            expected,
            "page {p}"
        );
    }
    assert!(cache.contains_key(doc2, 0, RenderKind::Thumbnail));
}

#[test]
fn app_state_initializes_layout_viewport_height_and_thumbnail_windows() {
    let app = AppState::new(UserPreferences::default());
    assert_eq!(app.layout_viewport_height, 800);
    assert_eq!(app.tools.sidebar_thumbnail_window, None);
    assert_eq!(app.tools.tool_thumbnail_window, None);
    assert_eq!(app.pre_fullscreen_maximized, None);
    assert_eq!(app.previous_page, None);
}

#[test]
fn crop_preview_state_uses_isolated_mask_validates_renders_and_resets() {
    let doc1 = doc_id(11);
    let doc2 = doc_id(12);
    let req1 = next_crop_preview_request_id();
    let req2 = next_crop_preview_request_id();
    assert_ne!(req1, req2);
    assert_ne!(req1.get() & CROP_PREVIEW_REQUEST_MASK, 0);
    assert_eq!(req1.get() & PRINT_PREVIEW_REQUEST_MASK, 0);

    let gen5 = RenderGeneration::new(5);
    let gen4 = RenderGeneration::new(4);
    let mut crop = CropPreviewState::default();
    crop.open(doc1, gen5, page(2));
    crop.expect_render(req1, page(2));
    assert!(crop.active);
    assert!(!crop.failed);

    // Reject mismatched request id, document id, generation, or page index.
    assert!(!crop.accept_render(req2, doc1, gen5, page(2)));
    assert!(!crop.accept_render(req1, doc2, gen5, page(2)));
    assert!(!crop.accept_render(req1, doc1, gen4, page(2)));
    assert!(!crop.accept_render(req1, doc1, gen5, page(1)));
    assert!(crop.pending.is_some());

    // Accept exact match.
    assert!(crop.accept_render(req1, doc1, gen5, page(2)));
    assert!(crop.pending.is_none());

    // Mark failure only for current pending request, then verify reset clears all fields.
    crop.expect_render(req2, page(3));
    assert!(!crop.mark_failed(Some(req1)));
    assert!(!crop.failed);
    assert!(crop.mark_failed(Some(req2)));
    assert!(crop.failed);
    assert!(crop.pending.is_none());

    crop.reset();
    assert!(!crop.active);
    assert_eq!(crop.document_id, None);
    assert_eq!(crop.generation, RenderGeneration::new(0));
    assert_eq!(crop.page_index, PageIndex::zero());
    assert!(crop.pending.is_none());
    assert!(!crop.failed);
}

#[test]
fn has_pending_thumbnail_work_and_pump_requires_active_ignore_failed_and_exhausted_pages() {
    let mut app = AppState::new(UserPreferences::default());
    let doc = doc_id(21);
    app.application
        .begin_open(doc, PathBuf::from("thumbs.pdf"), Instant::now());
    let _ = app.application.opened(doc, 4, 10_000);
    let now = Instant::now();
    app.status.first_page_ready = true;
    app.tools.sidebar_thumbnail_window = Some((0, 2));
    app.thumbnail_images
        .insert(doc, 0, RenderKind::Thumbnail, Image::default(), 64);
    app.thumbnail_attempts.insert(
        (doc, page(1)),
        ThumbnailAttempt {
            last_attempt: now,
            attempts: 1,
        },
    );
    app.thumbnail_attempts.insert(
        (doc, page(2)),
        ThumbnailAttempt {
            last_attempt: now,
            attempts: 1,
        },
    );

    // Pages 1 and 2 are queued/pending -> keeps pump active.
    assert!(app.has_pending_thumbnail_work());
    assert!(app.pump_requires_active(now));

    // Exhaust retries on page 1 and mark page 2 failed -> pump becomes idle.
    app.thumbnail_attempts.insert(
        (doc, page(1)),
        ThumbnailAttempt {
            last_attempt: now,
            attempts: MAX_THUMBNAIL_RETRY_ATTEMPTS,
        },
    );
    app.failed_thumbnails.insert((doc, page(2)));
    assert!(!app.has_pending_thumbnail_work());
    assert!(!app.pump_requires_active(now));
}

#[test]
fn background_io_pool_marks_panic_flag_and_exits_panicked_worker() {
    let mut app = AppState::new(UserPreferences::default());
    assert!(app.spawn_background_io(|| -> BackgroundUiEvent {
        panic!("intentional background I/O worker panic test");
    }));

    let deadline = Instant::now() + Duration::from_secs(2);
    while !app.background_io_panicked() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.background_io_panicked());
    assert!(app.shutdown_background_io_until(Instant::now() + Duration::from_secs(1)));
    assert_eq!(
        app.background_io_in_flight
            .load(std::sync::atomic::Ordering::Acquire),
        0
    );
}

#[test]
fn spawn_background_io_bounds_workers_queue_and_drains_on_drop() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let active = Arc::new(AtomicUsize::new(0));
    let peak_active = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(AtomicUsize::new(0));
    let gate_open = Arc::new(AtomicBool::new(false));
    let in_flight_ref;

    let mut accepted = 0usize;
    let mut rejected = 0usize;
    {
        let mut app = AppState::new(UserPreferences::default());
        in_flight_ref = app.background_io_in_flight.clone();

        // Submit more jobs than BACKGROUND_IO_WORKERS + BACKGROUND_IO_QUEUE_CAPACITY
        // while workers wait on the gate so queue saturation is tested deterministically.
        for _ in 0..100 {
            let active = Arc::clone(&active);
            let peak_active = Arc::clone(&peak_active);
            let completed = Arc::clone(&completed);
            let gate_open = Arc::clone(&gate_open);
            if app.spawn_background_io(move || {
                let current = active.fetch_add(1, Ordering::AcqRel) + 1;
                peak_active.fetch_max(current, Ordering::AcqRel);
                while !gate_open.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                active.fetch_sub(1, Ordering::AcqRel);
                completed.fetch_add(1, Ordering::AcqRel);
                BackgroundUiEvent::PrintersEnumerated(Vec::new())
            }) {
                accepted += 1;
            } else {
                rejected += 1;
            }
        }
        assert!(accepted >= BACKGROUND_IO_QUEUE_CAPACITY);
        assert!(
            rejected > 0,
            "expected bounded queue to reject overflow jobs"
        );
        gate_open.store(true, Ordering::Release);
        // Dropping `app` closes the queue and joins all worker threads.
    }

    assert_eq!(completed.load(Ordering::Acquire), accepted);
    assert!(peak_active.load(Ordering::Acquire) <= BACKGROUND_IO_WORKERS);
    assert_eq!(in_flight_ref.load(Ordering::Acquire), 0);
}
