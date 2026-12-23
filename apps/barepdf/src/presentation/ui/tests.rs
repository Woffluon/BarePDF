#![allow(deprecated)]

use super::document_open::{flatten_outline, should_open_welcome_document, snapshot_sessions};
use super::render_dispatch::{
    apply_fetched_page_dimensions, evict_thumbnails_outside_active_windows, invert_rgba_pixels,
    presentation_render_size, run_generation_refreshes, thumbnail_render_window,
    trim_caches_to_window, user_is_scrolling,
};
use super::theme_i18n::{
    apply_theme, opened_document_status, theme_index, update_smartboard_scale,
};
use super::viewport_layout::{update_viewport_from_sample, ViewportSample};
use super::*;
use crate::application::DocumentController;
use crate::infrastructure::pdf_runtime::{OutlineNode, PdfBackend, PdfDocument, TextSpan};
use crate::presentation::models::{
    refresh_bookmark_model, refresh_thumbnail_model, sync_current_page_bookmarked,
};
use crate::presentation::state::{fit_bitmap_to_budget, AppState, CROP_PREVIEW_REQUEST_MASK};
use barepdf_core::{
    ContinuousLayout, DocumentId, DocumentSession, PageCount, PageIndex, PageTextGeometry,
    PdfError, RawBitmap, Rotation, SecretPassword, ThemeMode, UserPreferences, ViewingMode,
    ZoomFactor, ZoomMode, MAX_DOCUMENT_PAGES, MAX_OUTLINE_ITEMS,
};
use barepdf_i18n::ResolvedLanguage;
use barepdf_render::{RenderError, RenderEvent, RenderKind, RenderScheduler};
use barepdf_ui::{AppWindow, ThemeTokens};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn startup_opens_welcome_when_no_document_was_requested() {
    assert!(should_open_welcome_document(false, false, false));
    assert!(!should_open_welcome_document(false, false, true));
}

#[test]
fn startup_preserves_explicit_and_saved_documents() {
    assert!(!should_open_welcome_document(true, false, false));
    assert!(!should_open_welcome_document(false, true, false));
}

#[test]
fn generation_refresh_requeues_each_visible_surface_once() {
    let mut calls = [0_u8; 3];

    run_generation_refreshes(
        &mut calls,
        |calls| calls[0] += 1,
        |calls| calls[1] += 1,
        |calls| calls[2] += 1,
    );

    assert_eq!(calls, [1, 1, 1]);
}

#[test]
fn initial_thumbnail_window_includes_the_first_page_without_scroll() {
    let pages = thumbnail_render_window(12, 0.0, THUMB_ROW_HEIGHT);

    assert_eq!(pages.start, 0);
    assert!(pages.contains(&0));
}

#[test]
fn page_input_is_one_based_and_bounded() {
    assert_eq!(validated_page_input("1", 12), Some(0));
    assert_eq!(validated_page_input("12", 12), Some(11));
    assert_eq!(validated_page_input("0", 12), None);
    assert_eq!(validated_page_input("13", 12), None);
    assert_eq!(validated_page_input("abc", 12), None);
}

#[test]
fn opened_document_status_uses_the_selected_language_template() {
    assert_eq!(
        opened_document_status(ResolvedLanguage::Turkish, "örnek.pdf", 2),
        "örnek.pdf (2 sayfa)"
    );
    assert_eq!(
        opened_document_status(ResolvedLanguage::Spanish, "ejemplo.pdf", 2),
        "ejemplo.pdf (2 páginas)"
    );
}

#[test]
fn supported_view_modes_preserve_book_mode() {
    assert_eq!(
        normalize_viewing_mode(ViewingMode::BookMode),
        ViewingMode::BookMode
    );
    assert_eq!(
        normalize_viewing_mode(ViewingMode::TwoPageSpread),
        ViewingMode::TwoPageSpread
    );
    assert_eq!(
        normalize_viewing_mode(ViewingMode::SinglePage),
        ViewingMode::SinglePage
    );
    assert_eq!(view_mode_index(ViewingMode::BookMode), 3);
    assert_eq!(
        view_mode_label(ViewingMode::BookMode, ResolvedLanguage::English),
        "Book View"
    );
}

#[test]
fn dropped_file_must_be_one_pdf() {
    assert!(matches!(parse_drop_paths("C:/book.pdf"), Some(Ok(_))));
    assert!(matches!(
        parse_drop_paths("C:/one.pdf\nC:/two.pdf"),
        Some(Err(_))
    ));
    assert!(matches!(parse_drop_paths("C:/note.txt"), Some(Err(_))));
}

#[test]
fn theme_indices_map_to_all_supported_modes() {
    let cases = [
        (0, ThemeMode::System),
        (1, ThemeMode::Light),
        (2, ThemeMode::Dark),
        (3, ThemeMode::Sepia),
        (4, ThemeMode::Midnight),
    ];
    for (idx, mode) in cases {
        assert_eq!(theme_from_index(idx), mode);
        assert_eq!(theme_index(mode), idx);
    }
    assert_eq!(theme_from_index(-1), ThemeMode::System);
    assert_eq!(theme_from_index(5), ThemeMode::System);
}

#[test]
fn apply_theme_updates_window_and_theme_tokens_for_all_five_modes() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        let window = AppWindow::new().expect("slint app window");
        for (idx, mode) in [
            (0, ThemeMode::System),
            (1, ThemeMode::Light),
            (2, ThemeMode::Dark),
            (3, ThemeMode::Sepia),
            (4, ThemeMode::Midnight),
        ] {
            apply_theme(&window, mode);
            assert_eq!(window.get_current_theme(), idx);
            assert_eq!(window.global::<ThemeTokens>().get_theme_mode(), idx);
        }
    });
}

#[test]
fn bookmark_sync_and_theme_i18n_strings_update_window_properties() {
    use barepdf_core::preferences::BookmarkEntry;
    use slint::Model;

    crate::presentation::test_support::run_on_ui_thread(|| {
        let window = AppWindow::new().expect("slint app window");

        update_ui_strings(&window, ResolvedLanguage::English);
        assert_eq!(window.get_text_theme_quick().as_str(), "Theme");
        assert_eq!(window.get_text_settings_sepia().as_str(), "Sepia");
        assert_eq!(window.get_text_settings_midnight().as_str(), "Midnight");
        assert_eq!(window.get_text_bookmark_add().as_str(), "Bookmark page");
        assert_eq!(
            window.get_text_bookmark_remove().as_str(),
            "Remove bookmark"
        );
        assert_eq!(
            window.get_text_bookmark_title_placeholder().as_str(),
            "Bookmark note (optional)…"
        );

        update_ui_strings(&window, ResolvedLanguage::Turkish);
        assert_eq!(window.get_text_theme_quick().as_str(), "Tema");
        assert_eq!(window.get_text_settings_sepia().as_str(), "Sepya");
        assert_eq!(window.get_text_settings_midnight().as_str(), "Gece Mavisi");
        assert_eq!(window.get_text_bookmark_add().as_str(), "Yer imi ekle");
        assert_eq!(
            window.get_text_bookmark_remove().as_str(),
            "Yer imini kaldır"
        );
        assert_eq!(
            window.get_text_bookmark_title_placeholder().as_str(),
            "Yer imi notu (isteğe bağlı)…"
        );

        update_ui_strings(&window, ResolvedLanguage::Spanish);
        assert_eq!(window.get_text_theme_quick().as_str(), "Tema");
        assert_eq!(window.get_text_settings_sepia().as_str(), "Sepia");
        assert_eq!(window.get_text_settings_midnight().as_str(), "Medianoche");
        assert_eq!(window.get_text_bookmark_add().as_str(), "Añadir marcador");
        assert_eq!(
            window.get_text_bookmark_remove().as_str(),
            "Quitar marcador"
        );
        assert_eq!(
            window.get_text_bookmark_title_placeholder().as_str(),
            "Nota del marcador (opcional)…"
        );

        let mut app = AppState::new(UserPreferences::default());
        let path = PathBuf::from("bookmarked.pdf");
        let _ = app.application.tabs.open(path.clone(), "bookmarked".into());
        app.preferences.open_tabs = vec![DocumentSession {
            path,
            page_index: PageIndex::from_raw(0),
            scroll_y: 0.0,
            zoom_mode: ZoomMode::FitWidth,
            bookmarks: vec![BookmarkEntry {
                page_index: PageIndex::from_raw(2),
                title: "Summary".into(),
                created_unix: 0,
            }],
        }];

        app.current_page = 0;
        refresh_bookmark_model(&app, &window);
        assert_eq!(window.get_bookmark_items().row_count(), 1);
        assert!(!window.get_current_page_bookmarked());

        app.current_page = 2;
        sync_current_page_bookmarked(&app, &window);
        assert!(window.get_current_page_bookmarked());
    });
}

#[test]
fn zoom_mode_indices_distinguish_fit_modes() {
    assert_eq!(zoom_mode_index(ZoomMode::Custom(ZoomFactor::default())), 0);
    assert_eq!(zoom_mode_index(ZoomMode::ActualSize), 0);
    assert_eq!(zoom_mode_index(ZoomMode::FitWidth), 1);
    assert_eq!(zoom_mode_index(ZoomMode::FitPage), 2);
}

#[test]
fn outline_flattens_nested_targets_and_respects_expansion() {
    let outline = vec![OutlineNode {
        title: "Chapter".into(),
        page_index: None,
        children: vec![OutlineNode {
            title: "Section".into(),
            page_index: Some(3),
            children: Vec::new(),
        }],
    }];
    let mut expanded = HashSet::new();
    expanded.insert(vec![0]);
    let mut items = Vec::new();
    let mut flat = Vec::new();
    flatten_outline(&outline, &expanded, &mut items, &mut flat);
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].depth, 1);
    assert_eq!(flat[1].page_index, Some(3));
}

#[test]
fn outline_flattening_has_a_fixed_item_limit() {
    let outline = (0..=MAX_OUTLINE_ITEMS)
        .map(|index| OutlineNode {
            title: index.to_string(),
            page_index: None,
            children: Vec::new(),
        })
        .collect::<Vec<_>>();
    let mut items = Vec::new();
    let mut flat = Vec::new();

    flatten_outline(&outline, &HashSet::new(), &mut items, &mut flat);

    assert_eq!(items.len(), MAX_OUTLINE_ITEMS);
    assert_eq!(flat.len(), MAX_OUTLINE_ITEMS);
}

#[test]
fn active_scroll_does_not_allow_anchor_restore() {
    let now = Instant::now();
    assert!(user_is_scrolling(
        Some(now - Duration::from_millis(50)),
        now
    ));
    assert!(!user_is_scrolling(
        Some(now - Duration::from_millis(250)),
        now
    ));
    assert!(!user_is_scrolling(None, now));
}

#[test]
fn presentation_render_is_bounded_and_keeps_aspect_ratio() {
    let (width, height) = presentation_render_size((612.0, 792.0), (3840, 2160), 2.0);
    assert!(width <= PRESENTATION_MAX_RENDER_EDGE);
    assert!(height <= PRESENTATION_MAX_RENDER_EDGE);
    assert!((width as f32 / height as f32 - 612.0 / 792.0).abs() < 0.01);
}

#[test]
fn page_render_size_fits_image_cache_budget() {
    let (width, height) = fit_bitmap_to_budget(4096, 4096, PAGE_IMAGE_BUDGET);

    assert!(
        usize::try_from(width)
            .unwrap()
            .saturating_mul(usize::try_from(height).unwrap())
            .saturating_mul(std::mem::size_of::<Rgba8Pixel>())
            <= PAGE_IMAGE_BUDGET
    );
    const { assert!(PAGE_IMAGE_BUDGET <= UI_IMAGE_CACHE_BUDGET) };
}

#[test]
fn zoom_350_percent_standard_page_fits_within_page_budget() {
    // A4: 595 x 842 at 350% (3.5x) zoom = 2083 x 2947 pixels (~24.5 MB RGBA8)
    let (width, height) = fit_bitmap_to_budget(2083, 2947, PAGE_IMAGE_BUDGET);
    assert_eq!((width, height), (2083, 2947));

    // Letter: 612 x 792 at 350% (3.5x) zoom = 2142 x 2772 pixels (~23.8 MB RGBA8)
    let (width, height) = fit_bitmap_to_budget(2142, 2772, PAGE_IMAGE_BUDGET);
    assert_eq!((width, height), (2142, 2772));
}

#[test]
fn invert_rgba_pixels_inverts_rgb_and_preserves_alpha() {
    let mut pixels = [
        0, 10, 200, 255, // Pixel 1
        255, 245, 55, 128, // Pixel 2
        128, 128, 128, 0, // Pixel 3
    ];
    invert_rgba_pixels(&mut pixels);
    assert_eq!(
        pixels,
        [255, 245, 55, 255, 0, 10, 200, 128, 127, 127, 127, 0,]
    );
}

#[test]
fn invert_rgba_pixels_handles_arbitrary_pixel_counts() {
    for count in [0, 1, 2, 3, 4, 7, 8, 15, 16, 65] {
        let mut pixels = Vec::with_capacity(count * 4);
        let mut expected = Vec::with_capacity(count * 4);
        for i in 0..count {
            let r = (i * 7) as u8;
            let g = (i * 13) as u8;
            let b = (i * 17) as u8;
            let a = (i * 23) as u8;
            pixels.extend_from_slice(&[r, g, b, a]);
            expected.extend_from_slice(&[255 - r, 255 - g, 255 - b, a]);
        }
        invert_rgba_pixels(&mut pixels);
        assert_eq!(pixels, expected, "failed for count={count}");
    }
}

#[test]
fn snapshot_sessions_preserves_bookmarks_for_open_tabs() {
    use barepdf_core::preferences::BookmarkEntry;
    let mut app = AppState::new(UserPreferences::default());
    let path = std::path::PathBuf::from("test_doc.pdf");
    let _ = app.application.tabs.open(path.clone(), "test_doc".into());
    let bookmark = BookmarkEntry {
        page_index: PageIndex::from_raw(3),
        title: "Important Section".into(),
        created_unix: 12345678,
    };
    app.preferences.open_tabs = vec![DocumentSession {
        path: path.clone(),
        page_index: PageIndex::from_raw(2),
        scroll_y: 100.0,
        zoom_mode: ZoomMode::FitWidth,
        bookmarks: vec![bookmark.clone()],
    }];

    let (sessions, _active_index) = snapshot_sessions(&app);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].path, path);
    assert_eq!(sessions[0].bookmarks, vec![bookmark]);
}

#[test]
fn visible_page_indices_skips_prefetch_at_high_zoom() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        let mut app = AppState::new(UserPreferences::default());
        let doc_id = DocumentId::new(1);
        DocumentController::begin_open(
            &mut app.application,
            doc_id,
            PathBuf::from("test.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc_id, 10, 10_000);

        app.page_dimensions = Arc::new(vec![(600.0, 800.0); 10]);
        app.viewport_width = 800;
        app.viewport_height = 600;
        app.layout =
            ContinuousLayout::compute(&app.page_dimensions, 800, 600, ZoomMode::FitPage, 1.0, 10.0);
        app.current_page = 4;
        let window = AppWindow::new().unwrap();
        window.set_current_scroll_y(-app.layout.pages[4].y_offset);

        // At zoom < 3.0 (default 1.0), ±2 neighbors are included
        app.zoom_factor = ZoomFactor::new(1.0);
        let normal_indices = visible_page_indices(&app, &window);
        assert!(!normal_indices.contains(&1));
        assert!(normal_indices.contains(&2));
        assert!(normal_indices.contains(&3));
        assert!(normal_indices.contains(&4));
        assert!(normal_indices.contains(&5));
        assert!(normal_indices.contains(&6));
        assert!(!normal_indices.contains(&7));

        // At zoom >= 3.0, off-screen ±2 neighbors are skipped
        app.zoom_factor = ZoomFactor::new(3.0);
        let high_zoom_indices = visible_page_indices(&app, &window);
        // Page 4 is visible; neighbors 2, 3, 5, and 6 are not prefetched if not in viewport
        assert_eq!(high_zoom_indices, vec![4]);
    });
}

#[test]
fn update_smartboard_scale_applies_thresholds_and_manual_overrides() {
    crate::presentation::test_support::run_on_ui_thread(|| {
        let window = AppWindow::new().unwrap();
        update_smartboard_scale(&window, Some(1.5));
        assert!(window.global::<ThemeTokens>().get_smartboard_mode());
        assert!((window.global::<ThemeTokens>().get_scale_multiplier() - 1.5).abs() < 1e-4);

        update_smartboard_scale(&window, Some(1.0));
        assert!(!window.global::<ThemeTokens>().get_smartboard_mode());
        assert!((window.global::<ThemeTokens>().get_scale_multiplier() - 1.0).abs() < 1e-4);
    });
}

#[test]
fn kinetic_scroll_physics_decay_cutoff_and_boundary_clamping() {
    struct MockDoc;
    impl PdfDocument for MockDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::ONE)
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((600.0, 800.0))
        }
        fn render_page(
            &self,
            _page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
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
        ) -> Result<PageTextGeometry, PdfError> {
            Ok(PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }
        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct MockBackend;
    impl PdfBackend for MockBackend {
        fn open_path(
            &self,
            _path: &std::path::Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
    }

    crate::presentation::test_support::run_on_ui_thread(|| {
        let window = AppWindow::new().unwrap();
        let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));
        let scheduler = RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());

        // Configure document layout
        let total_height = 2000.0;
        let viewport_height = window.get_pdf_viewport_height().max(240.0).round();
        let max_scroll = (viewport_height - total_height).min(0.0);
        {
            let mut app = state.borrow_mut();
            app.viewport_height = viewport_height as u32;
            app.layout.total_height = total_height;
            window.set_current_scroll_y(-500.0);
        }

        // 1. Friction decay step
        state.borrow_mut().kinetic_scroll.start(100.0);
        process_view_changes(&window, &state, &scheduler);
        assert!(state.borrow().kinetic_scroll.active);
        let expected_vel = 100.0 * 0.94;
        assert!((state.borrow().kinetic_scroll.velocity_y - expected_vel).abs() < 1e-4);
        assert_eq!(window.get_current_scroll_y(), -500.0 + expected_vel);

        // 2. Velocity cutoff below 0.5 deactivates kinetic scroll
        state.borrow_mut().kinetic_scroll.velocity_y = 0.52; // 0.52 * 0.94 = 0.4888 < 0.5
        process_view_changes(&window, &state, &scheduler);
        assert!(!state.borrow().kinetic_scroll.active);

        // 3. Clamping and cutoff at upper boundary (0.0)
        window.set_current_scroll_y(-10.0);
        state.borrow_mut().kinetic_scroll.start(50.0);
        process_view_changes(&window, &state, &scheduler);
        assert_eq!(window.get_current_scroll_y(), 0.0);
        assert!(!state.borrow().kinetic_scroll.active);

        // 4. Clamping and cutoff at lower boundary (max_scroll)
        window.set_current_scroll_y(max_scroll + 20.0);
        state.borrow_mut().kinetic_scroll.start(-50.0);
        process_view_changes(&window, &state, &scheduler);
        assert_eq!(window.get_current_scroll_y(), max_scroll);
        assert!(!state.borrow().kinetic_scroll.active);

        let _ = scheduler.shutdown();
    });
}

#[test]
fn trim_caches_to_window_evicts_distant_pages_and_coalesces_worker_commands() {
    struct MockDoc;
    impl PdfDocument for MockDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(10).expect("non-zero"))
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((600.0, 800.0))
        }
        fn render_page(
            &self,
            _page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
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
        ) -> Result<PageTextGeometry, PdfError> {
            Ok(PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }
        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct MockBackend;
    impl PdfBackend for MockBackend {
        fn open_path(
            &self,
            _path: &std::path::Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
    }

    let mut app = AppState::new(UserPreferences::default());
    let doc1 = DocumentId::new(1);
    let doc2 = DocumentId::new(2);
    DocumentController::begin_open(
        &mut app.application,
        doc1,
        PathBuf::from("doc1.pdf"),
        Instant::now(),
    );
    let _ = DocumentController::opened(&mut app.application, doc1, 10, 10_000);

    for page in 0..10 {
        app.page_images
            .insert(doc1, page, RenderKind::Page, Image::default(), 1024);
    }
    app.page_images
        .insert(doc2, 0, RenderKind::Page, Image::default(), 1024);
    app.thumbnail_images
        .insert(doc2, 0, RenderKind::Thumbnail, Image::default(), 512);

    let scheduler = RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());
    trim_caches_to_window(&mut app, &scheduler, &[2, 3, 4, 5, 6], false);

    for page in 0..10 {
        assert_eq!(
            app.page_images.contains_key(doc1, page, RenderKind::Page),
            (2..=6).contains(&page)
        );
    }
    assert!(app.page_images.contains_key(doc2, 0, RenderKind::Page));
    assert_eq!(app.last_trimmed_cache, Some((doc1, 2, 6, false)));

    // Idle trim evicts inactive document UI caches too
    trim_caches_to_window(&mut app, &scheduler, &[2, 3, 4, 5, 6], true);
    assert!(!app.page_images.contains_key(doc2, 0, RenderKind::Page));
    assert!(!app
        .thumbnail_images
        .contains_key(doc2, 0, RenderKind::Thumbnail));
    assert_eq!(app.last_trimmed_cache, Some((doc1, 2, 6, true)));
    let _ = scheduler.shutdown();
}

#[test]
fn begin_open_and_render_events_manage_secret_password_lifecycle() {
    struct MockDoc;
    impl PdfDocument for MockDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::ONE)
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((600.0, 800.0))
        }
        fn render_page(
            &self,
            _page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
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
        ) -> Result<PageTextGeometry, PdfError> {
            Ok(PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }
        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct MockBackend;
    impl PdfBackend for MockBackend {
        fn open_path(
            &self,
            _path: &std::path::Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
    }

    crate::presentation::test_support::run_on_ui_thread(|| {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let enc_path = temp_dir.path().join("encrypted.pdf");
        let corrupt_path = temp_dir.path().join("corrupt.pdf");
        let invalid_pages_path = temp_dir.path().join("invalid_pages.pdf");
        let queue_down_path = temp_dir.path().join("queue_down.pdf");
        for path in [
            &enc_path,
            &corrupt_path,
            &invalid_pages_path,
            &queue_down_path,
        ] {
            std::fs::write(path, b"%PDF-1.4\n").expect("stub pdf");
        }
        let prefs_path = temp_dir.path().join("prefs.json");

        let window = AppWindow::new().expect("window");
        let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));
        let scheduler = RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());

        // 1. Incorrect password immediately clears pending password.
        begin_open(
            enc_path.clone(),
            Some(SecretPassword::new("wrong-pass".into())),
            &state,
            &scheduler,
            &window,
        );
        let doc1 = DocumentId::new(
            state
                .borrow()
                .application
                .tabs
                .active_id()
                .expect("tab1")
                .get(),
        );
        assert_eq!(
            state
                .borrow()
                .pending_document_password(doc1)
                .map(SecretPassword::expose),
            Some("wrong-pass")
        );
        assert!(state.borrow().document_password(doc1).is_none());

        handle_render_event(
            RenderEvent::Error {
                request_id: None,
                document_id: doc1,
                generation: None,
                error: RenderError::Pdf(PdfError::IncorrectPassword),
            },
            &window,
            &state,
            &scheduler,
            &prefs_path,
        );
        assert!(state.borrow().pending_document_password(doc1).is_none());
        assert!(state.borrow().document_password(doc1).is_none());

        // 2. Correct password promotes pending -> active on DocumentOpened.
        begin_open(
            enc_path,
            Some(SecretPassword::new("right-password".into())),
            &state,
            &scheduler,
            &window,
        );
        handle_render_event(
            RenderEvent::DocumentOpened {
                document_id: doc1,
                page_count: 1,
                first_page_dimensions: (600.0, 800.0),
            },
            &window,
            &state,
            &scheduler,
            &prefs_path,
        );
        assert!(state.borrow().pending_document_password(doc1).is_none());
        assert_eq!(
            state
                .borrow()
                .document_password(doc1)
                .map(SecretPassword::expose),
            Some("right-password")
        );

        // 3. Generic open failure clears second document's pending/active password without harming doc1.
        begin_open(
            corrupt_path,
            Some(SecretPassword::new("corrupt-secret".into())),
            &state,
            &scheduler,
            &window,
        );
        let doc2 = DocumentId::new(
            state
                .borrow()
                .application
                .tabs
                .active_id()
                .expect("tab2")
                .get(),
        );
        assert_ne!(doc1, doc2);
        handle_render_event(
            RenderEvent::Error {
                request_id: None,
                document_id: doc2,
                generation: None,
                error: RenderError::Pdf(PdfError::InvalidPdfReason("corrupt".into())),
            },
            &window,
            &state,
            &scheduler,
            &prefs_path,
        );
        assert!(state.borrow().pending_document_password(doc2).is_none());
        assert!(state.borrow().document_password(doc2).is_none());
        assert_eq!(
            state
                .borrow()
                .document_password(doc1)
                .map(SecretPassword::expose),
            Some("right-password")
        );

        // 4. InvalidPageCount clears pending password.
        begin_open(
            invalid_pages_path,
            Some(SecretPassword::new("too-many-pages".into())),
            &state,
            &scheduler,
            &window,
        );
        let doc3 = DocumentId::new(
            state
                .borrow()
                .application
                .tabs
                .active_id()
                .expect("tab3")
                .get(),
        );
        handle_render_event(
            RenderEvent::DocumentOpened {
                document_id: doc3,
                page_count: MAX_DOCUMENT_PAGES + 1,
                first_page_dimensions: (600.0, 800.0),
            },
            &window,
            &state,
            &scheduler,
            &prefs_path,
        );
        assert!(state.borrow().pending_document_password(doc3).is_none());
        assert!(state.borrow().document_password(doc3).is_none());

        // 5. Queue send failure cancels open and clears pending password.
        let _ = scheduler.shutdown();
        begin_open(
            queue_down_path,
            Some(SecretPassword::new("unsent-secret".into())),
            &state,
            &scheduler,
            &window,
        );
        let doc4 = DocumentId::new(
            state
                .borrow()
                .application
                .tabs
                .active_id()
                .expect("tab4")
                .get(),
        );
        assert!(state.borrow().pending_document_password(doc4).is_none());
        assert!(state.borrow().document_password(doc4).is_none());
    });
}

#[test]
fn viewport_sample_skips_minimized_and_zero_sized_frames() {
    let mut app = AppState::new(UserPreferences::default());
    app.viewport_width = 1280;
    app.viewport_height = 860;
    let now = Instant::now();

    let minimized = ViewportSample {
        minimized: true,
        raw_window_width: 1280,
        raw_window_height: 860,
        raw_viewport_width: 1020.0,
        raw_viewport_height: 780.0,
        scale_factor: 1.0,
    };
    assert!(!update_viewport_from_sample(&mut app, minimized, now));
    assert_eq!(app.viewport_width, 1280);
    assert_eq!(app.viewport_height, 860);
    assert_eq!(app.resize_changed_at, None);

    let zero_window = ViewportSample {
        minimized: false,
        raw_window_width: 0,
        raw_window_height: 0,
        raw_viewport_width: 240.0,
        raw_viewport_height: 240.0,
        scale_factor: 1.0,
    };
    assert!(!update_viewport_from_sample(&mut app, zero_window, now));
    assert_eq!(app.viewport_width, 1280);
    assert_eq!(app.viewport_height, 860);
    assert_eq!(app.resize_changed_at, None);

    let zero_viewport = ViewportSample {
        minimized: false,
        raw_window_width: 800,
        raw_window_height: 80,
        raw_viewport_width: 540.0,
        raw_viewport_height: 0.0,
        scale_factor: 1.0,
    };
    assert!(!update_viewport_from_sample(&mut app, zero_viewport, now));
    assert_eq!(app.viewport_height, 860);
    assert_eq!(app.resize_changed_at, None);

    let restored = ViewportSample {
        minimized: false,
        raw_window_width: 1100,
        raw_window_height: 760,
        raw_viewport_width: 1100.0,
        raw_viewport_height: 680.0,
        scale_factor: 1.0,
    };
    assert!(update_viewport_from_sample(&mut app, restored, now));
    assert_eq!(app.viewport_width, 1100);
    assert_eq!(app.viewport_height, 680);
    assert_eq!(app.resize_changed_at, Some(now));
}

#[test]
fn delayed_resize_invalidate_layout_uses_prior_layout_viewport_height_for_anchor() {
    struct MockDoc;
    impl PdfDocument for MockDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(10).expect("10 pages"))
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((612.0, 792.0))
        }
        fn render_page(
            &self,
            _page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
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
        ) -> Result<PageTextGeometry, PdfError> {
            Ok(PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }
        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct MockBackend;
    impl PdfBackend for MockBackend {
        fn open_path(
            &self,
            _path: &std::path::Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
    }

    crate::presentation::test_support::run_on_ui_thread(|| {
        let mut app = AppState::new(UserPreferences::default());
        let doc_id = DocumentId::new(91);
        DocumentController::begin_open(
            &mut app.application,
            doc_id,
            PathBuf::from("anchor.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc_id, 10, 10_000);
        app.viewing_mode = ViewingMode::ContinuousVertical;
        app.zoom_mode = ZoomMode::FitPage;
        app.first_page_dimensions = (612.0, 792.0);
        app.page_dimensions = Arc::new(vec![(612.0, 792.0); 10]);
        app.viewport_width = 240;
        app.viewport_height = 240;
        ensure_layout(&mut app);
        assert_eq!(app.layout_viewport_height, 240);

        let window = AppWindow::new().expect("window");
        let scheduler = RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());

        // Delayed resize: viewport changes 100ms before invalidate_layout_and_render runs.
        // `app.layout` still corresponds to `layout_viewport_height == 240`.
        window.set_current_scroll_y(0.0);
        app.viewport_width = 1280;
        app.viewport_height = 900;
        assert_eq!(app.layout_viewport_height, 240);

        invalidate_layout_and_render(&mut app, &scheduler, &window, true);

        assert_eq!(app.layout_viewport_height, 900);
        let primary = app
            .layout
            .primary_page((-window.get_current_scroll_y()).max(0.0), 900.0);
        assert_eq!(
            primary,
            PageIndex::zero(),
            "delayed resize from compact layout must remain anchored on page 0"
        );

        // Mid-document page 4 also stays anchored when shrinking back and restoring.
        let page4_mid = app.layout.pages[4].y_offset + app.layout.pages[4].height as f32 * 0.4;
        window.set_current_scroll_y(-page4_mid);
        app.viewport_width = 240;
        app.viewport_height = 240;
        invalidate_layout_and_render(&mut app, &scheduler, &window, true);
        assert_eq!(app.layout_viewport_height, 240);
        assert_eq!(
            app.layout
                .primary_page((-window.get_current_scroll_y()).max(0.0), 240.0),
            PageIndex::from_raw(4)
        );

        app.viewport_width = 1280;
        app.viewport_height = 900;
        invalidate_layout_and_render(&mut app, &scheduler, &window, true);
        assert_eq!(app.layout_viewport_height, 900);
        assert_eq!(
            app.layout
                .primary_page((-window.get_current_scroll_y()).max(0.0), 900.0),
            PageIndex::from_raw(4)
        );

        let _ = scheduler.shutdown();
    });
}

#[test]
fn tool_and_sidebar_thumbnail_windows_do_not_evict_each_other() {
    struct MockDoc;
    impl PdfDocument for MockDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(200).expect("200 pages"))
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((600.0, 800.0))
        }
        fn render_page(
            &self,
            _page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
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
        ) -> Result<PageTextGeometry, PdfError> {
            Ok(PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }
        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct MockBackend;
    impl PdfBackend for MockBackend {
        fn open_path(
            &self,
            _path: &std::path::Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
    }

    let mut app = AppState::new(UserPreferences::default());
    let doc_id = DocumentId::new(55);
    DocumentController::begin_open(
        &mut app.application,
        doc_id,
        PathBuf::from("big.pdf"),
        Instant::now(),
    );
    let _ = DocumentController::opened(&mut app.application, doc_id, 200, 10_000);
    app.first_page_dimensions = (600.0, 800.0);
    app.page_dimensions = Arc::new(vec![(600.0, 800.0); 200]);
    app.tools.sidebar_thumbnail_window = Some((0, 5));
    for page in 0..=5 {
        app.thumbnail_images
            .insert(doc_id, page, RenderKind::Thumbnail, Image::default(), 64);
    }

    let scheduler = RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());

    // Grid scroll in PDF Tools at pages 146..154 preserves sidebar 0..=5.
    request_visible_tool_thumbnails(&mut app, &scheduler, 146, 8);
    assert_eq!(app.tools.tool_thumbnail_window, Some((142, 157)));
    for page in 0..=5 {
        assert!(
            app.thumbnail_images
                .contains_key(doc_id, page, RenderKind::Thumbnail),
            "sidebar thumbnail {page} should remain cached"
        );
    }

    // Single-page Crop preview request (visible_count == 1) updates window cleanly.
    request_visible_tool_thumbnails(&mut app, &scheduler, 100, 1);
    assert_eq!(app.tools.tool_thumbnail_window, Some((99, 101)));
    for page in 0..=5 {
        assert!(
            app.thumbnail_images
                .contains_key(doc_id, page, RenderKind::Thumbnail),
            "sidebar thumbnail {page} should remain cached during crop preview"
        );
    }

    let _ = scheduler.shutdown();
}

#[test]
fn evict_thumbnails_outside_active_windows_preserves_current_and_previous_page() {
    let mut app = AppState::new(UserPreferences::default());
    let doc_id = DocumentId::new(56);
    DocumentController::begin_open(
        &mut app.application,
        doc_id,
        PathBuf::from("keep-selected.pdf"),
        Instant::now(),
    );
    let _ = DocumentController::opened(&mut app.application, doc_id, 40, 10_000);
    app.current_page = 2;
    app.previous_page = Some(5);
    app.tools.sidebar_thumbnail_window = Some((20, 25));
    app.tools.tool_thumbnail_window = None;

    for page in 0..=30 {
        app.thumbnail_images
            .insert(doc_id, page, RenderKind::Thumbnail, Image::default(), 64);
    }

    evict_thumbnails_outside_active_windows(&mut app, doc_id);

    assert!(app
        .thumbnail_images
        .contains_key(doc_id, 2, RenderKind::Thumbnail));
    assert!(app
        .thumbnail_images
        .contains_key(doc_id, 5, RenderKind::Thumbnail));
    for page in 20..=25 {
        assert!(app
            .thumbnail_images
            .contains_key(doc_id, page, RenderKind::Thumbnail));
    }
    assert!(!app
        .thumbnail_images
        .contains_key(doc_id, 0, RenderKind::Thumbnail));
    assert!(!app
        .thumbnail_images
        .contains_key(doc_id, 10, RenderKind::Thumbnail));
}

#[test]
fn apply_fetched_page_dimensions_keeps_cache_on_subpixel_diff_and_row_bitmap_on_resize() {
    use slint::Model;
    crate::presentation::test_support::run_on_ui_thread(|| {
        let mut app = AppState::new(UserPreferences::default());
        let doc_id = DocumentId::new(57);
        DocumentController::begin_open(
            &mut app.application,
            doc_id,
            PathBuf::from("dims.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc_id, 2, 10_000);
        app.first_page_dimensions = (600.0, 800.0);
        app.page_dimensions = Arc::new(vec![(600.0, 800.0), (600.0, 800.0)]);

        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(2, 2);
        buf.make_mut_bytes().fill(220);
        app.thumbnail_images
            .insert(doc_id, 0, RenderKind::Thumbnail, Image::from_rgba8(buf), 16);

        let window = AppWindow::new().expect("slint app window");
        refresh_thumbnail_model(&mut app, &window);

        // Subpixel float difference that rounds to identical thumbnail pixels keeps cached entry.
        apply_fetched_page_dimensions(&mut app, &window, doc_id, 0, &[(600.01, 800.01)]);
        assert!(app
            .thumbnail_images
            .contains_key(doc_id, 0, RenderKind::Thumbnail));

        // Significant aspect-ratio change clears stale cache for re-render,
        // yet existing UI row keeps its bitmap until the new bitmap arrives.
        apply_fetched_page_dimensions(&mut app, &window, doc_id, 0, &[(1200.0, 600.0)]);
        assert!(!app
            .thumbnail_images
            .contains_key(doc_id, 0, RenderKind::Thumbnail));
        let row = window.get_thumbnail_items().row_data(0).unwrap();
        assert!(row.has_bitmap);
        assert_eq!(row.bitmap.size().width, 2);
    });
}

#[test]
fn process_view_changes_tracks_tool_scroll_and_crop_preview_avoids_page_cache() {
    struct MockDoc;
    impl PdfDocument for MockDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::new(20).expect("20 pages"))
        }
        fn page_dimensions(&self, _page_index: PageIndex) -> Result<(f32, f32), PdfError> {
            Ok((600.0, 800.0))
        }
        fn render_page(
            &self,
            _page_index: PageIndex,
            _target_width: u32,
            _target_height: u32,
            _rotation: Rotation,
        ) -> Result<RawBitmap, PdfError> {
            RawBitmap::new(1, 1, vec![0, 0, 0, 255])
                .map_err(|e| PdfError::InvalidPdfReason(e.to_string()))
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
        ) -> Result<PageTextGeometry, PdfError> {
            Ok(PageTextGeometry {
                page_index,
                glyphs: Vec::new(),
                links: Vec::new(),
            })
        }
        fn get_outline(&self) -> Result<Vec<OutlineNode>, PdfError> {
            Ok(Vec::new())
        }
    }

    struct MockBackend;
    impl PdfBackend for MockBackend {
        fn open_path(
            &self,
            _path: &std::path::Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockDoc))
        }
    }

    crate::presentation::test_support::run_on_ui_thread(|| {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let prefs_path = temp_dir.path().join("prefs.json");
        let mut app = AppState::new(UserPreferences::default());
        let doc_id = DocumentId::new(58);
        DocumentController::begin_open(
            &mut app.application,
            doc_id,
            PathBuf::from("crop-tools.pdf"),
            Instant::now(),
        );
        let _ = DocumentController::opened(&mut app.application, doc_id, 20, 10_000);
        app.first_page_dimensions = (600.0, 800.0);
        app.page_dimensions = Arc::new(vec![(600.0, 800.0); 20]);

        let window = AppWindow::new().expect("slint app window");
        window.set_tools_open(true);
        window.set_current_tool(5);
        window.set_tool_thumbnail_first_visible(8);
        window.set_tool_thumbnail_visible_count(6);
        window.set_tool_thumbnail_scroll_y(420.0);

        let scheduler = RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::default());
        let state = Rc::new(RefCell::new(app));

        process_view_changes(&window, &state, &scheduler);
        {
            let mut app_guard = state.borrow_mut();
            assert_eq!(app_guard.tools.last_tool_thumbnail_scroll_y, 420.0);
            assert_eq!(app_guard.tools.last_tool_thumbnail_visible, Some((8, 6)));
            assert_eq!(app_guard.tools.tool_thumbnail_window, Some((4, 17)));

            request_crop_preview_render(&mut app_guard, &scheduler, &window, 3);
            assert!(app_guard.tools.crop_preview.active);
        }

        let (req_id, generation) = {
            let app_guard = state.borrow();
            let pending = app_guard
                .tools
                .crop_preview
                .pending
                .expect("crop preview render should be pending");
            assert_ne!(pending.request_id.get() & CROP_PREVIEW_REQUEST_MASK, 0);
            (pending.request_id, app_guard.generation)
        };

        let bitmap = Arc::new(RawBitmap::new(2, 2, vec![255; 16]).expect("2x2 bitmap"));
        handle_render_event(
            RenderEvent::PageRendered {
                request_id: req_id,
                generation,
                document_id: doc_id,
                page_index: PageIndex::from_raw(3),
                kind: RenderKind::Page,
                bitmap,
            },
            &window,
            &state,
            &scheduler,
            &prefs_path,
        );

        assert!(window.get_crop_preview_has_image());
        assert_eq!(window.get_crop_preview_image().size().width, 2);
        assert!(
            !state
                .borrow()
                .page_images
                .contains_key(doc_id, 3, RenderKind::Page),
            "crop preview render must not pollute main page cache"
        );

        let _ = scheduler.shutdown();
    });
}

#[test]
fn apply_active_theme_and_custom_models_sync_tokens_and_studio_slots() {
    use barepdf_core::CustomThemeProfile;
    use slint::Model;

    crate::presentation::test_support::run_on_ui_thread(|| {
        let window = AppWindow::new().expect("slint app window");
        let mut custom =
            CustomThemeProfile::from_preset(ThemeMode::Midnight, "custom-nord", "Nord");
        assert!(custom.set_slot_hex(0, "#101820"));
        assert!(custom.set_slot_hex(8, "#0c1218"));

        let mut prefs = UserPreferences {
            theme: ThemeMode::Dark,
            custom_themes: vec![custom],
            active_custom_theme_id: Some("custom-nord".into()),
            ..UserPreferences::default()
        };

        apply_active_theme(&window, &prefs);
        let tokens = window.global::<ThemeTokens>();
        assert!(tokens.get_custom_active());
        assert!(tokens.get_custom_is_dark());
        assert_eq!(window.get_active_custom_theme_id().as_str(), "custom-nord");
        assert_eq!(
            tokens.get_custom_canvas(),
            slint::Color::from_argb_u8(255, 0x10, 0x18, 0x20)
        );
        assert_eq!(
            tokens.get_custom_window(),
            slint::Color::from_argb_u8(255, 0x0c, 0x12, 0x18)
        );

        let app = AppState::new(prefs.clone());
        crate::presentation::models::refresh_custom_theme_models(&app, &window, true);
        assert_eq!(window.get_custom_theme_items().row_count(), 1);
        assert!(
            window
                .get_custom_theme_items()
                .row_data(0)
                .unwrap()
                .is_active
        );
        assert_eq!(window.get_studio_theme_name().as_str(), "Nord");
        assert_eq!(window.get_studio_slot_hexes().row_count(), 16);
        assert_eq!(
            window.get_studio_slot_hexes().row_data(0).unwrap().as_str(),
            "#101820"
        );
        assert!(window.get_studio_slot_is_override().row_data(8).unwrap());
        assert!(!window.get_studio_slot_is_override().row_data(9).unwrap());

        update_ui_strings(&window, ResolvedLanguage::English);
        assert_eq!(window.get_text_studio_slot_labels().row_count(), 16);
        assert_eq!(window.get_text_paper_tint_label().as_str(), "Paper Tint");

        prefs.active_custom_theme_id = None;
        apply_active_theme(&window, &prefs);
        assert!(!window.global::<ThemeTokens>().get_custom_active());
        assert_eq!(window.get_active_custom_theme_id().as_str(), "");
        assert_eq!(window.get_current_theme(), 2);
    });
}
