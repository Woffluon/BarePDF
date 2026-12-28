use barepdf_i18n::{t, LanguageExt as _, ResolvedLanguage};
use barepdf_render::{RenderCommand, RenderScheduler};
use barepdf_ui::AppWindow;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use super::super::models::{refresh_bookmark_model, refresh_page_model};
use super::super::state::AppState;
use super::super::ui::{
    invalidate_layout_and_render, navigate_to_page, persist_preferences, refresh_outline_model,
    request_visible_thumbnails, send_render_command, show_banner,
};
use super::window_language;

const ONBOARDING_TOTAL_STEPS: i32 = 7;

fn onboarding_step_keys(step: i32) -> (&'static str, &'static str) {
    match step {
        0 => ("tour.step.1.title", "tour.step.1.desc"),
        1 => ("tour.step.2.title", "tour.step.2.desc"),
        2 => ("tour.step.3.title", "tour.step.3.desc"),
        3 => ("tour.step.4.title", "tour.step.4.desc"),
        4 => ("tour.step.5.title", "tour.step.5.desc"),
        5 => ("tour.step.6.title", "tour.step.6.desc"),
        _ => ("tour.step.7.title", "tour.step.7.desc"),
    }
}

fn apply_onboarding_step(window: &AppWindow, language: ResolvedLanguage, step: i32) {
    let clamped = step.clamp(0, ONBOARDING_TOTAL_STEPS - 1);
    let (title_key, desc_key) = onboarding_step_keys(clamped);
    window.set_onboarding_step(clamped);
    window.set_text_tour_title(SharedString::from(t(language, title_key)));
    window.set_text_tour_body(SharedString::from(t(language, desc_key)));
    window.set_text_tour_step_counter(SharedString::from(format!(
        "{} / {ONBOARDING_TOTAL_STEPS}",
        clamped + 1
    )));
}

pub(super) fn sync_onboarding_i18n(window: &AppWindow, language: ResolvedLanguage) {
    window.set_text_tour_prev(SharedString::from(t(language, "tour.btn.prev")));
    window.set_text_tour_next(SharedString::from(t(language, "tour.btn.next")));
    window.set_text_tour_skip(SharedString::from(t(language, "tour.btn.skip")));
    window.set_text_tour_done(SharedString::from(t(language, "tour.btn.done")));
    window.set_text_tour_replay(SharedString::from(t(language, "tour.btn.replay")));
    apply_onboarding_step(window, language, window.get_onboarding_step());
}

fn ensure_active_session_mut<'a>(
    app: &'a mut AppState,
    path: &Path,
    page_index: barepdf_core::types::PageIndex,
) -> &'a mut barepdf_core::DocumentSession {
    let zoom_mode = app.zoom_mode();
    let pos = if let Some(pos) = app
        .preferences
        .open_tabs
        .iter()
        .position(|s| s.path == path)
    {
        pos
    } else {
        app.preferences
            .open_tabs
            .push(barepdf_core::DocumentSession {
                path: path.to_path_buf(),
                page_index,
                scroll_y: 0.0,
                zoom_mode,
                bookmarks: Vec::new(),
            });
        app.preferences.open_tabs.len() - 1
    };
    &mut app.preferences.open_tabs[pos]
}

pub(super) fn connect_niche_feature_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    preferences_path: &Path,
) {
    connect_sidebar_and_outline_callbacks(window, state, scheduler);
    connect_bookmark_callbacks(window, state, scheduler, preferences_path);
    connect_search_callbacks(window, state, scheduler);
    connect_hud_and_display_callbacks(window, state, scheduler, preferences_path);
    connect_onboarding_callbacks(window, state, preferences_path);
}

fn connect_sidebar_and_outline_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_tab = state.clone();
    let scheduler_tab = scheduler.clone();
    window.on_request_sidebar_tab(move |tab| {
        if let Some(window) = weak.upgrade() {
            let mut app = state_tab.borrow_mut();
            match barepdf_core::SidebarTab::from_slint_index(tab) {
                Some(barepdf_core::SidebarTab::Outline) if !app.in_flight.outline_requested() => {
                    if let Some(document_id) = app.active_document() {
                        let sent = send_render_command(
                            &mut app,
                            &scheduler_tab,
                            RenderCommand::FetchOutline { document_id },
                        );
                        app.in_flight.set_outline_requested(sent);
                    }
                }
                Some(barepdf_core::SidebarTab::Thumbnails) => {
                    request_visible_thumbnails(&mut app, &scheduler_tab, &window);
                }
                _ => {}
            }
        }
    });

    let weak = window.as_weak();
    let state_outline = state.clone();
    let scheduler_outline = scheduler.clone();
    window.on_request_toggle_outline(move |index| {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let mut target = None;
        {
            let mut app = state_outline.borrow_mut();
            if let Some(entry) = app.flat_outline.get(index).cloned() {
                if entry.has_children {
                    if !app.expanded_outline.remove(&entry.path) {
                        app.expanded_outline.insert(entry.path.clone());
                    }
                    if let Some(window) = weak.upgrade() {
                        refresh_outline_model(&mut app, &window);
                    }
                }
                target = entry.page_index;
            }
        }
        if let (Some(page), Some(window)) = (target, weak.upgrade()) {
            navigate_to_page(page.get(), &state_outline, &scheduler_outline, &window);
        }
    });
}

fn connect_bookmark_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    preferences_path: &Path,
) {
    connect_bookmark_selection_and_toggle(window, state, scheduler, preferences_path);
    connect_bookmark_add_and_remove(window, state, preferences_path);
}

fn connect_bookmark_selection_and_toggle(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    preferences_path: &Path,
) {
    let weak = window.as_weak();
    let state_bookmark = state.clone();
    let scheduler_bookmark = scheduler.clone();
    window.on_bookmark_selected(move |index| {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let page = {
            let app = state_bookmark.borrow();
            let mut target_page = None;
            if let Some(active_tab) = app.application.tabs.active() {
                if let Some(path) = &active_tab.path {
                    if let Some(session) =
                        app.preferences.open_tabs.iter().find(|s| &s.path == path)
                    {
                        if let Some(bookmark) = session.bookmarks.get(index) {
                            target_page = Some(bookmark.page_index.get());
                        }
                    }
                }
            }
            target_page
        };
        if let (Some(page), Some(window)) = (page, weak.upgrade()) {
            navigate_to_page(page, &state_bookmark, &scheduler_bookmark, &window);
        }
    });

    let weak = window.as_weak();
    let state_toggle_bm = state.clone();
    let preferences_path_bm = preferences_path.to_path_buf();
    window.on_request_toggle_bookmark(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let msg = {
            let mut app = state_toggle_bm.borrow_mut();
            let bookmark_page = app.current_page();
            let active_path = app.application.tabs.active().and_then(|t| t.path.clone());
            let Some(path) = active_path else {
                return;
            };
            let language = app.preferences.language.resolve();
            let default_title = format!(
                "{} {}",
                barepdf_i18n::t(language, "page.thumbnail"),
                bookmark_page.get() + 1
            );
            let session = ensure_active_session_mut(&mut app, &path, bookmark_page);
            let added = crate::application::bookmark_controller::toggle_bookmark(
                &mut session.bookmarks,
                bookmark_page,
                Some(default_title),
            );
            refresh_bookmark_model(&app, &window);
            persist_preferences(&app.preferences, &preferences_path_bm, Some(&window));
            if added {
                barepdf_i18n::t(app.preferences.language.resolve(), "bookmark.added")
            } else {
                barepdf_i18n::t(app.preferences.language.resolve(), "bookmark.removed")
            }
        };
        show_banner(&window, msg, false);
    });
}

fn connect_bookmark_add_and_remove(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    preferences_path: &Path,
) {
    let weak = window.as_weak();
    let state_add_bm = state.clone();
    let preferences_path_add_bm = preferences_path.to_path_buf();
    window.on_request_add_bookmark(move |title_raw| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let msg = {
            let mut app = state_add_bm.borrow_mut();
            let bookmark_page = app.current_page();
            let Some(path) = app.application.tabs.active().and_then(|t| t.path.clone()) else {
                return;
            };

            let trimmed = title_raw.as_str().trim();
            let title = (!trimmed.is_empty()).then(|| trimmed.to_string());

            let session = ensure_active_session_mut(&mut app, &path, bookmark_page);
            let already_bookmarked = crate::application::bookmark_controller::is_bookmarked(
                &session.bookmarks,
                bookmark_page,
            );
            let mut changed = true;
            if already_bookmarked {
                if let Some(new_title) = title {
                    if !crate::application::bookmark_controller::rename_bookmark(
                        &mut session.bookmarks,
                        bookmark_page.get(),
                        new_title,
                    ) {
                        tracing::warn!(
                            page = bookmark_page.get(),
                            "failed to rename bookmark: page not found"
                        );
                        changed = false;
                    }
                }
            } else if !crate::application::bookmark_controller::toggle_bookmark(
                &mut session.bookmarks,
                bookmark_page,
                title,
            ) {
                tracing::warn!(
                    page = bookmark_page.get(),
                    "toggle_bookmark unexpectedly removed bookmark while adding"
                );
                changed = false;
            }

            refresh_bookmark_model(&app, &window);
            persist_preferences(&app.preferences, &preferences_path_add_bm, Some(&window));

            changed.then(|| barepdf_i18n::t(app.preferences.language.resolve(), "bookmark.added"))
        };
        if let Some(msg) = msg {
            show_banner(&window, msg, false);
        }
    });

    let weak = window.as_weak();
    let state_remove_bm = state.clone();
    let preferences_path_remove_bm = preferences_path.to_path_buf();
    window.on_request_remove_bookmark(move |page_index| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Ok(page_raw) = u32::try_from(page_index) else {
            return;
        };
        let msg = {
            let mut app = state_remove_bm.borrow_mut();
            let Some(path) = app.application.tabs.active().and_then(|t| t.path.clone()) else {
                return;
            };
            let Some(session) = app
                .preferences
                .open_tabs
                .iter_mut()
                .find(|s| s.path == path)
            else {
                return;
            };

            if crate::application::bookmark_controller::remove_bookmark(
                &mut session.bookmarks,
                page_raw,
            ) {
                refresh_bookmark_model(&app, &window);
                persist_preferences(&app.preferences, &preferences_path_remove_bm, Some(&window));
                Some(barepdf_i18n::t(
                    app.preferences.language.resolve(),
                    "bookmark.removed",
                ))
            } else {
                None
            }
        };
        if let Some(msg) = msg {
            show_banner(&window, msg, false);
        }
    });
}

fn step_search_match(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    forward: bool,
) {
    let target_page = {
        let mut app = state.borrow_mut();
        let total = app.search.search_matches.len();
        if total == 0 {
            return;
        }
        app.search.active_search_match = if forward {
            crate::application::search_controller::next_match(app.search.active_search_match, total)
        } else {
            crate::application::search_controller::prev_match(app.search.active_search_match, total)
        };
        let current = app.search.active_search_match;
        (
            crate::application::search_controller::match_summary(current, total),
            app.search
                .search_matches
                .get(current)
                .map(|m| m.page_index.get()),
        )
    };
    window.set_search_match_counter(SharedString::from(target_page.0));
    if let Some(target_page) = target_page.1 {
        navigate_to_page(target_page, state, scheduler, window);
    }
}

fn connect_search_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
) {
    let weak = window.as_weak();
    let state_search = state.clone();
    let scheduler_search = scheduler.clone();
    window.on_request_search_query(move |query_str| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let query_text = query_str.as_str().trim();
        let query = (!query_text.is_empty())
            .then(|| {
                barepdf_core::search::SearchQuery::new(
                    query_text.to_string(),
                    window.get_search_case_sensitive(),
                    window.get_search_whole_word(),
                )
            })
            .flatten();
        let (has_matches, summary, target_page) = {
            let mut app = state_search.borrow_mut();
            let Some(query) = query else {
                app.search.clear();
                refresh_page_model(&mut app, &window);
                drop(app);
                window.set_search_has_matches(false);
                window.set_search_match_counter(SharedString::from("0 / 0"));
                return;
            };

            let matches = app.active_document().map_or_else(Vec::new, |doc| {
                let geoms = app.text_geometries.in_page_order(doc);
                crate::application::search_controller::execute_search_in_geometries(&query, &geoms)
            });
            let total = matches.len();
            let has_matches = total > 0;
            app.search.search_query = Some(query);
            app.search.search_matches = matches;
            app.search.active_search_match = 0;
            let target_page = app
                .search
                .search_matches
                .first()
                .map(|m| m.page_index.get());
            refresh_page_model(&mut app, &window);
            (
                has_matches,
                crate::application::search_controller::match_summary(0, total),
                target_page,
            )
        };

        window.set_search_has_matches(has_matches);
        window.set_search_match_counter(SharedString::from(summary));

        if let Some(target_page) = target_page {
            navigate_to_page(target_page, &state_search, &scheduler_search, &window);
        }
    });

    let weak = window.as_weak();
    let state_search_next = state.clone();
    let scheduler_search_next = scheduler.clone();
    window.on_request_search_next(move || {
        if let Some(window) = weak.upgrade() {
            step_search_match(&window, &state_search_next, &scheduler_search_next, true);
        }
    });

    let weak = window.as_weak();
    let state_search_prev = state.clone();
    let scheduler_search_prev = scheduler.clone();
    window.on_request_search_prev(move || {
        if let Some(window) = weak.upgrade() {
            step_search_match(&window, &state_search_prev, &scheduler_search_prev, false);
        }
    });
}

fn connect_hud_and_display_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    scheduler: &Rc<RenderScheduler>,
    preferences_path: &Path,
) {
    let weak = window.as_weak();
    window.on_request_toggle_command_palette(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let open = !window.get_command_palette_open();
        window.set_command_palette_open(open);
        if open {
            window.set_command_palette_query(slint::SharedString::from(""));
        }
    });

    let weak = window.as_weak();
    let state_cmd = state.clone();
    let scheduler_cmd = scheduler.clone();
    window.on_request_execute_command(move |query| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let action = {
            let mut app = state_cmd.borrow_mut();
            super::super::hud_commands::execute_hud_command(
                &mut app,
                &scheduler_cmd,
                &window,
                &query,
            )
        };
        if action == super::super::hud_commands::HudAction::RequestPrint {
            window.invoke_request_print();
        }
    });

    let weak = window.as_weak();
    let state_sel = state.clone();
    let scheduler_sel = scheduler.clone();
    window.on_request_command_selected(move |idx| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Ok(idx) = usize::try_from(idx) else {
            window.set_command_palette_open(false);
            return;
        };
        let lang = state_sel.borrow().preferences.language.resolve();
        let matching = super::super::hud_commands::filter_hud_commands(
            lang,
            window.get_command_palette_query().as_str(),
        );
        let action = if let Some(item) = matching.get(idx) {
            let mut app = state_sel.borrow_mut();
            super::super::hud_commands::execute_hud_command(
                &mut app,
                &scheduler_sel,
                &window,
                item.id,
            )
        } else {
            super::super::hud_commands::HudAction::None
        };
        window.set_command_palette_open(false);
        if action == super::super::hud_commands::HudAction::RequestPrint {
            window.invoke_request_print();
        }
    });

    let weak = window.as_weak();
    let state_tint = state.clone();
    let scheduler_tint = scheduler.clone();
    let preferences_path_tint = preferences_path.to_path_buf();
    window.on_request_set_paper_tint(move |tint| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let clamped_tint = tint.clamp(0, 3);
        window.set_paper_tint(clamped_tint);
        let mut app = state_tint.borrow_mut();
        app.preferences.paper_tint = u8::try_from(clamped_tint).unwrap_or(0);
        persist_preferences(&app.preferences, &preferences_path_tint, Some(&window));
        invalidate_layout_and_render(&mut app, &scheduler_tint, &window, false);
    });

    let weak = window.as_weak();
    let state_invert = state.clone();
    let scheduler_invert = scheduler.clone();
    window.on_request_toggle_invert_colors(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let invert_colors = {
            let mut app = state_invert.borrow_mut();
            app.preferences.invert_colors = !app.preferences.invert_colors;
            let invert_colors = app.preferences.invert_colors;
            scheduler_invert.set_invert_colors(invert_colors);
            invalidate_layout_and_render(&mut app, &scheduler_invert, &window, true);
            invert_colors
        };
        window.set_invert_page_colors(invert_colors);
    });
}

fn connect_onboarding_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    preferences_path: &Path,
) {
    let (lang, show_onboarding) = {
        let app = state.borrow();
        (
            app.preferences.language.resolve(),
            !app.preferences.onboarding_tour_seen
                && !crate::smoke_test::has_smoke_test_flag(std::env::args_os().skip(1)),
        )
    };
    sync_onboarding_i18n(window, lang);
    if show_onboarding {
        apply_onboarding_step(window, lang, 0);
        window.set_onboarding_open(true);
    } else {
        window.set_onboarding_open(false);
    }

    let weak = window.as_weak();
    window.on_request_start_onboarding(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let lang = window_language(&window);
        sync_onboarding_i18n(&window, lang);
        apply_onboarding_step(&window, lang, 0);
        window.set_onboarding_open(true);
    });

    let weak = window.as_weak();
    window.on_request_onboarding_step(move |step| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if step >= ONBOARDING_TOTAL_STEPS {
            window.invoke_request_finish_onboarding();
            return;
        }
        let lang = window_language(&window);
        apply_onboarding_step(&window, lang, step);
    });

    let weak = window.as_weak();
    let state_tour_finish = state.clone();
    let preferences_path_tour = preferences_path.to_path_buf();
    window.on_request_finish_onboarding(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        window.set_onboarding_open(false);
        {
            let mut app = state_tour_finish.borrow_mut();
            if !app.preferences.onboarding_tour_seen {
                app.preferences.onboarding_tour_seen = true;
                persist_preferences(&app.preferences, &preferences_path_tour, Some(&window));
            }
        }
        window.invoke_focus_main();
    });
}

#[cfg(test)]
mod tests {
    use super::{connect_niche_feature_callbacks, ONBOARDING_TOTAL_STEPS};
    use crate::infrastructure::pdf_runtime::{OutlineNode, PdfBackend, PdfDocument, TextSpan};
    use crate::infrastructure::try_load_from_file;
    use crate::presentation::state::AppState;
    use barepdf_core::{
        PageCount, PageIndex, PageTextGeometry, PdfError, RawBitmap, Rotation, UserPreferences,
    };
    use barepdf_render::RenderScheduler;
    use barepdf_ui::AppWindow;
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    struct MockPdfDoc;
    impl PdfDocument for MockPdfDoc {
        fn page_count(&self) -> Result<PageCount, PdfError> {
            Ok(PageCount::ONE)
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
            _path: &Path,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockPdfDoc))
        }
        fn open_bytes(
            &self,
            _bytes: Vec<u8>,
            _password: Option<&str>,
        ) -> Result<Box<dyn PdfDocument>, PdfError> {
            Ok(Box::new(MockPdfDoc))
        }
    }

    #[test]
    fn onboarding_tour_auto_opens_steps_all_seven_and_persists_seen_flag() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let dir = tempfile::tempdir().expect("temp dir");
            let prefs_path = dir.path().join("prefs.json");
            let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));
            let window = AppWindow::new().expect("headless AppWindow constructs");
            let scheduler = Rc::new(
                RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::new(1024 * 1024))
                    .expect("scheduler spawns"),
            );

            connect_niche_feature_callbacks(&window, &state, &scheduler, &prefs_path);

            assert!(window.get_onboarding_open());
            assert_eq!(window.get_onboarding_step(), 0);
            assert_eq!(window.get_text_tour_step_counter().as_str(), "1 / 7");

            for step in 0..ONBOARDING_TOTAL_STEPS {
                window.invoke_request_onboarding_step(step);
                assert_eq!(window.get_onboarding_step(), step);
                assert!(!window.get_text_tour_title().is_empty());
                assert!(!window.get_text_tour_body().is_empty());
                assert_eq!(
                    window.get_text_tour_step_counter().as_str(),
                    format!("{} / 7", step + 1)
                );
            }

            window.invoke_request_onboarding_step(ONBOARDING_TOTAL_STEPS);
            assert!(!window.get_onboarding_open());
            assert!(state.borrow().preferences.onboarding_tour_seen);

            let mut loaded = None;
            for _ in 0..100 {
                if let Ok(prefs) = try_load_from_file(&prefs_path) {
                    loaded = Some(prefs);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let loaded = loaded.expect("async prefs save completed and reloads");
            assert!(loaded.onboarding_tour_seen);

            window.invoke_request_start_onboarding();
            assert!(window.get_onboarding_open());
            assert_eq!(window.get_onboarding_step(), 0);

            let _ = scheduler.shutdown();
        });
    }

    #[test]
    fn bookmark_add_toggle_and_remove_callbacks_update_model_and_current_page_state() {
        use slint::Model;
        crate::presentation::test_support::run_on_ui_thread(|| {
            let dir = tempfile::tempdir().expect("temp dir");
            let prefs_path = dir.path().join("prefs.json");
            let doc_path = dir.path().join("sample.pdf");
            let mut app = AppState::new(UserPreferences::default());
            app.application
                .tabs
                .open(doc_path.clone(), "sample.pdf".to_string());
            app.set_current_page(PageIndex::checked_new(2).expect("valid page"));

            let state = Rc::new(RefCell::new(app));
            let window = AppWindow::new().expect("headless AppWindow constructs");
            let scheduler = Rc::new(
                RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::new(1024 * 1024))
                    .expect("scheduler spawns"),
            );

            connect_niche_feature_callbacks(&window, &state, &scheduler, &prefs_path);

            assert!(!window.get_current_page_bookmarked());
            assert_eq!(window.get_bookmark_items().row_count(), 0);

            // Empty note adds default "Page N" title and marks current page bookmarked.
            window.invoke_request_add_bookmark(slint::SharedString::from("   "));
            assert!(window.get_current_page_bookmarked());
            assert_eq!(window.get_bookmark_items().row_count(), 1);
            let item = window.get_bookmark_items().row_data(0).unwrap();
            assert_eq!(item.title.as_str(), "Page 3");
            assert_eq!(item.page_index, 2);

            // Custom note on already-bookmarked page renames without removing.
            window.invoke_request_add_bookmark(slint::SharedString::from("Key Theorem"));
            assert!(window.get_current_page_bookmarked());
            assert_eq!(window.get_bookmark_items().row_count(), 1);
            assert_eq!(
                window
                    .get_bookmark_items()
                    .row_data(0)
                    .unwrap()
                    .title
                    .as_str(),
                "Key Theorem"
            );

            // Remove by page index clears the bookmark and updates current_page_bookmarked.
            window.invoke_request_remove_bookmark(2);
            assert!(!window.get_current_page_bookmarked());
            assert_eq!(window.get_bookmark_items().row_count(), 0);

            // Toggle adds and then removes.
            window.invoke_request_toggle_bookmark();
            assert!(window.get_current_page_bookmarked());
            window.invoke_request_toggle_bookmark();
            assert!(!window.get_current_page_bookmarked());

            let _ = scheduler.shutdown();
        });
    }

    #[test]
    fn paper_tint_callback_clamps_and_persists_to_preferences_file() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let dir = tempfile::tempdir().expect("temp dir");
            let prefs_path = dir.path().join("prefs.json");
            let state = Rc::new(RefCell::new(AppState::new(UserPreferences::default())));
            let window = AppWindow::new().expect("headless AppWindow constructs");
            let scheduler = Rc::new(
                RenderScheduler::spawn(MockBackend, barepdf_core::MemoryBudget::new(1024 * 1024))
                    .expect("scheduler spawns"),
            );

            connect_niche_feature_callbacks(&window, &state, &scheduler, &prefs_path);

            window.invoke_request_set_paper_tint(2);
            assert_eq!(state.borrow().preferences.paper_tint, 2);
            assert_eq!(window.get_paper_tint(), 2);

            window.invoke_request_set_paper_tint(99);
            assert_eq!(state.borrow().preferences.paper_tint, 3);
            assert_eq!(window.get_paper_tint(), 3);

            let mut loaded = None;
            for _ in 0..100 {
                if let Ok(prefs) = try_load_from_file(&prefs_path) {
                    if prefs.paper_tint == 3 {
                        loaded = Some(prefs);
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(loaded.expect("persisted prefs").paper_tint, 3);

            let _ = scheduler.shutdown();
        });
    }
}
