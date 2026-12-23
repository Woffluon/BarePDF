use barepdf_ui::{AppWindow, BookmarkItem, CustomThemeItem, PageItem, TabItem};
use slint::{Color, Image, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{LazyLock, Mutex};

/// Slint's default winit platform initializes a process-wide `EventLoop` on the first
/// thread that creates a window and cannot recreate it on other threads.
/// A dedicated worker thread allows multiple independent `#[test]` functions to
/// instantiate `AppWindow` headlessly (suspended, without showing an OS window or creating an OpenGL context).
struct UiTestThread {
    tx: std::sync::mpsc::SyncSender<Box<dyn FnOnce() + Send>>,
}

static UI_TEST_THREAD: LazyLock<Mutex<UiTestThread>> = LazyLock::new(|| {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Box<dyn FnOnce() + Send>>(0);
    std::thread::spawn(move || {
        while let Ok(job) = rx.recv() {
            job();
        }
    });
    Mutex::new(UiTestThread { tx })
});

fn run_on_ui_thread<F>(f: F)
where
    F: FnOnce() + Send + 'static,
{
    let guard = UI_TEST_THREAD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    guard
        .tx
        .send(Box::new(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = done_tx.send(result);
        }))
        .expect("UI test worker thread should be running");
    match done_rx
        .recv()
        .expect("UI test worker should report completion")
    {
        Ok(()) => {}
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

#[test]
fn app_window_initializes_with_expected_defaults() {
    run_on_ui_thread(|| {
        let app = AppWindow::new().expect("headless AppWindow should initialize");

        assert!(!app.get_has_document());
        assert_eq!(app.get_zoom_str().as_str(), "100%");
        assert!(app.get_sidebar_visible());
        assert_eq!(app.get_current_page_str().as_str(), "1");
        assert_eq!(app.get_total_pages_str().as_str(), "0");
        assert_eq!(app.get_status_text().as_str(), "Ready");
        assert_eq!(app.get_tab_items().row_count(), 0);
        assert_eq!(app.get_visible_pages().row_count(), 0);
        assert_eq!(app.get_bookmark_items().row_count(), 0);
    });
}

#[test]
fn app_window_binds_and_reads_tab_page_and_bookmark_models() {
    run_on_ui_thread(|| {
        let app = AppWindow::new().expect("headless AppWindow should initialize");

        let tabs = Rc::new(VecModel::from(vec![
            TabItem {
                id: 1,
                title: SharedString::from("first.pdf"),
                is_active: true,
                is_loading: false,
            },
            TabItem {
                id: 2,
                title: SharedString::from("second.pdf"),
                is_active: false,
                is_loading: true,
            },
        ]));
        app.set_tab_items(ModelRc::from(tabs));

        let pages = Rc::new(VecModel::from(vec![PageItem {
            page_index: 0,
            page_number: SharedString::from("1"),
            width: 612.0,
            height: 792.0,
            y_offset: 0.0,
            bitmap: Image::default(),
            has_bitmap: false,
            selection_boxes: ModelRc::default(),
            search_highlights: ModelRc::default(),
        }]));
        app.set_visible_pages(ModelRc::from(pages));

        let bookmarks = Rc::new(VecModel::from(vec![BookmarkItem {
            title: SharedString::from("Overview"),
            page_index: 0,
            page_number: SharedString::from("1"),
        }]));
        app.set_bookmark_items(ModelRc::from(bookmarks));

        let bound_tabs = app.get_tab_items();
        assert_eq!(bound_tabs.row_count(), 2);
        let first_tab = bound_tabs.row_data(0).expect("first tab row should exist");
        assert_eq!(first_tab.id, 1);
        assert_eq!(first_tab.title.as_str(), "first.pdf");
        assert!(first_tab.is_active);

        let bound_pages = app.get_visible_pages();
        assert_eq!(bound_pages.row_count(), 1);
        let first_page = bound_pages
            .row_data(0)
            .expect("first page row should exist");
        assert_eq!(first_page.page_index, 0);
        assert_eq!(first_page.page_number.as_str(), "1");

        let bound_bookmarks = app.get_bookmark_items();
        assert_eq!(bound_bookmarks.row_count(), 1);
        let first_bookmark = bound_bookmarks
            .row_data(0)
            .expect("first bookmark row should exist");
        assert_eq!(first_bookmark.title.as_str(), "Overview");
        assert_eq!(first_bookmark.page_index, 0);
    });
}

#[test]
fn app_window_registers_and_invokes_core_callbacks() {
    run_on_ui_thread(|| {
        let app = AppWindow::new().expect("headless AppWindow should initialize");

        let opened = Rc::new(AtomicBool::new(false));
        let zoomed_in = Rc::new(AtomicBool::new(false));
        let activated_tab = Rc::new(AtomicI32::new(-1));

        {
            let opened = Rc::clone(&opened);
            app.on_request_open_file(move || {
                opened.store(true, Ordering::SeqCst);
            });
        }
        {
            let zoomed_in = Rc::clone(&zoomed_in);
            app.on_request_zoom_in(move || {
                zoomed_in.store(true, Ordering::SeqCst);
            });
        }
        {
            let activated_tab = Rc::clone(&activated_tab);
            app.on_request_activate_tab(move |tab_id| {
                activated_tab.store(tab_id, Ordering::SeqCst);
            });
        }

        let numpad_page = Rc::new(Mutex::new(String::new()));
        {
            let numpad_page = Rc::clone(&numpad_page);
            app.on_submit_numpad_page(move |page_str| {
                *numpad_page.lock().unwrap() = page_str.as_str().to_string();
            });
        }

        assert!(!app.get_numpad_open());
        app.set_numpad_open(true);
        assert!(app.get_numpad_open());

        app.invoke_request_open_file();
        app.invoke_request_zoom_in();
        app.invoke_request_activate_tab(42);
        app.invoke_submit_numpad_page(SharedString::from("15"));

        assert!(opened.load(Ordering::SeqCst));
        assert!(zoomed_in.load(Ordering::SeqCst));
        assert_eq!(activated_tab.load(Ordering::SeqCst), 42);
        assert_eq!(numpad_page.lock().unwrap().as_str(), "15");
    });
}

#[test]
fn app_window_binds_theme_and_bookmark_controls() {
    run_on_ui_thread(|| {
        let app = AppWindow::new().expect("headless AppWindow should initialize");

        assert_eq!(app.get_current_theme(), 0);
        assert!(!app.get_current_page_bookmarked());
        assert!(!app.get_theme_menu_open());

        app.set_current_theme(3);
        assert_eq!(app.get_current_theme(), 3);
        app.set_current_theme(4);
        assert_eq!(app.get_current_theme(), 4);

        app.set_current_page_bookmarked(true);
        assert!(app.get_current_page_bookmarked());

        app.set_theme_menu_open(true);
        assert!(app.get_theme_menu_open());

        let selected_theme = Rc::new(AtomicI32::new(-1));
        let added_bookmark_note = Rc::new(Mutex::new(String::new()));
        let removed_bookmark_page = Rc::new(AtomicI32::new(-1));

        {
            let selected_theme = Rc::clone(&selected_theme);
            app.on_request_change_theme(move |theme_idx| {
                selected_theme.store(theme_idx, Ordering::SeqCst);
            });
        }
        {
            let added_bookmark_note = Rc::clone(&added_bookmark_note);
            app.on_request_add_bookmark(move |note| {
                *added_bookmark_note.lock().unwrap() = note.as_str().to_string();
            });
        }
        {
            let removed_bookmark_page = Rc::clone(&removed_bookmark_page);
            app.on_request_remove_bookmark(move |page_idx| {
                removed_bookmark_page.store(page_idx, Ordering::SeqCst);
            });
        }

        app.invoke_request_change_theme(4);
        app.invoke_request_add_bookmark(SharedString::from("Section 2"));
        app.invoke_request_remove_bookmark(7);

        assert_eq!(selected_theme.load(Ordering::SeqCst), 4);
        assert_eq!(added_bookmark_note.lock().unwrap().as_str(), "Section 2");
        assert_eq!(removed_bookmark_page.load(Ordering::SeqCst), 7);
    });
}

struct ThemeStudioCallbackState {
    studio_opened: Rc<AtomicBool>,
    selected_custom_id: Rc<Mutex<String>>,
    created_preset: Rc<AtomicI32>,
    duplicated_id: Rc<Mutex<String>>,
    renamed: Rc<Mutex<(String, String)>>,
    dark_toggled: Rc<Mutex<(String, bool)>>,
    deleted_id: Rc<Mutex<String>>,
    reset_id: Rc<Mutex<String>>,
    selected_slot: Rc<AtomicI32>,
    hsv_values: Rc<Mutex<(f32, f32, f32)>>,
    submitted_hex: Rc<Mutex<String>>,
    reset_slot_idx: Rc<AtomicI32>,
    exported_id: Rc<Mutex<String>>,
    imported_file: Rc<AtomicBool>,
    copied_json_id: Rc<Mutex<String>>,
    pasted_json: Rc<AtomicBool>,
    paper_tint_selected: Rc<AtomicI32>,
}

impl ThemeStudioCallbackState {
    fn new() -> Self {
        Self {
            studio_opened: Rc::new(AtomicBool::new(false)),
            selected_custom_id: Rc::new(Mutex::new(String::new())),
            created_preset: Rc::new(AtomicI32::new(-1)),
            duplicated_id: Rc::new(Mutex::new(String::new())),
            renamed: Rc::new(Mutex::new((String::new(), String::new()))),
            dark_toggled: Rc::new(Mutex::new((String::new(), false))),
            deleted_id: Rc::new(Mutex::new(String::new())),
            reset_id: Rc::new(Mutex::new(String::new())),
            selected_slot: Rc::new(AtomicI32::new(-1)),
            hsv_values: Rc::new(Mutex::new((0.0_f32, 0.0_f32, 0.0_f32))),
            submitted_hex: Rc::new(Mutex::new(String::new())),
            reset_slot_idx: Rc::new(AtomicI32::new(-1)),
            exported_id: Rc::new(Mutex::new(String::new())),
            imported_file: Rc::new(AtomicBool::new(false)),
            copied_json_id: Rc::new(Mutex::new(String::new())),
            pasted_json: Rc::new(AtomicBool::new(false)),
            paper_tint_selected: Rc::new(AtomicI32::new(-1)),
        }
    }
}

fn assert_theme_studio_models(app: &AppWindow) {
    assert!(!app.get_theme_studio_open());
    assert_eq!(app.get_active_custom_theme_id().as_str(), "");
    assert_eq!(app.get_custom_theme_items().row_count(), 0);
    assert_eq!(app.get_studio_slot_hexes().row_count(), 16);
    assert_eq!(app.get_studio_slot_is_override().row_count(), 16);
    assert_eq!(app.get_studio_slot_colors().row_count(), 16);
    assert_eq!(app.get_paper_tint(), 0);

    app.set_theme_studio_open(true);
    assert!(app.get_theme_studio_open());
    app.set_active_custom_theme_id(SharedString::from("ocean-calm"));
    assert_eq!(app.get_active_custom_theme_id().as_str(), "ocean-calm");

    let custom_items = Rc::new(VecModel::from(vec![CustomThemeItem {
        id: SharedString::from("ocean-calm"),
        name: SharedString::from("Ocean Calm"),
        is_dark: true,
        is_active: true,
        canvas_color: Color::from_rgb_u8(16, 26, 40),
        toolbar_color: Color::from_rgb_u8(24, 38, 56),
        accent_color: Color::from_rgb_u8(78, 184, 247),
    }]));
    app.set_custom_theme_items(ModelRc::from(custom_items));
    let bound_items = app.get_custom_theme_items();
    assert_eq!(bound_items.row_count(), 1);
    let first_custom = bound_items
        .row_data(0)
        .expect("custom theme row should exist");
    assert_eq!(first_custom.id.as_str(), "ocean-calm");
    assert_eq!(first_custom.name.as_str(), "Ocean Calm");
    assert!(first_custom.is_dark);
    assert!(first_custom.is_active);

    let slot_hexes = Rc::new(VecModel::from(vec![
        SharedString::from("#101a28"),
        SharedString::from("#182638"),
    ]));
    app.set_studio_slot_hexes(ModelRc::from(slot_hexes));
    assert_eq!(app.get_studio_slot_hexes().row_count(), 2);
    assert_eq!(
        app.get_studio_slot_hexes().row_data(0).unwrap().as_str(),
        "#101a28"
    );

    app.set_paper_tint(2);
    assert_eq!(app.get_paper_tint(), 2);
}

fn register_theme_studio_callbacks(app: &AppWindow, state: &ThemeStudioCallbackState) {
    let opened = Rc::clone(&state.studio_opened);
    app.on_request_open_theme_studio(move || opened.store(true, Ordering::SeqCst));

    let selected_id = Rc::clone(&state.selected_custom_id);
    app.on_request_select_custom_theme(move |id| {
        *selected_id.lock().unwrap() = id.as_str().to_string();
    });

    let created_preset = Rc::clone(&state.created_preset);
    app.on_request_create_custom_theme(move |preset| {
        created_preset.store(preset, Ordering::SeqCst);
    });

    let duplicated_id = Rc::clone(&state.duplicated_id);
    app.on_request_duplicate_custom_theme(move |id| {
        *duplicated_id.lock().unwrap() = id.as_str().to_string();
    });

    let renamed = Rc::clone(&state.renamed);
    app.on_request_rename_custom_theme(move |id, name| {
        *renamed.lock().unwrap() = (id.as_str().to_string(), name.as_str().to_string());
    });

    let dark_toggled = Rc::clone(&state.dark_toggled);
    app.on_request_set_custom_theme_dark(move |id, is_dark| {
        *dark_toggled.lock().unwrap() = (id.as_str().to_string(), is_dark);
    });

    let deleted_id = Rc::clone(&state.deleted_id);
    app.on_request_delete_custom_theme(move |id| {
        *deleted_id.lock().unwrap() = id.as_str().to_string();
    });

    let reset_id = Rc::clone(&state.reset_id);
    app.on_request_reset_custom_theme(move |id| {
        *reset_id.lock().unwrap() = id.as_str().to_string();
    });

    let selected_slot = Rc::clone(&state.selected_slot);
    app.on_request_studio_select_slot(move |slot| {
        selected_slot.store(slot, Ordering::SeqCst);
    });

    let hsv_values = Rc::clone(&state.hsv_values);
    app.on_request_studio_hsv_changed(move |h, s, v| {
        *hsv_values.lock().unwrap() = (h, s, v);
    });

    let submitted_hex = Rc::clone(&state.submitted_hex);
    app.on_request_studio_hex_submitted(move |hex| {
        *submitted_hex.lock().unwrap() = hex.as_str().to_string();
    });

    let reset_slot_idx = Rc::clone(&state.reset_slot_idx);
    app.on_request_studio_reset_slot(move |slot| {
        reset_slot_idx.store(slot, Ordering::SeqCst);
    });

    let exported_id = Rc::clone(&state.exported_id);
    app.on_request_export_custom_theme_file(move |id| {
        *exported_id.lock().unwrap() = id.as_str().to_string();
    });

    let imported_file = Rc::clone(&state.imported_file);
    app.on_request_import_custom_theme_file(move || imported_file.store(true, Ordering::SeqCst));

    let copied_json_id = Rc::clone(&state.copied_json_id);
    app.on_request_copy_custom_theme_json(move |id| {
        *copied_json_id.lock().unwrap() = id.as_str().to_string();
    });

    let pasted_json = Rc::clone(&state.pasted_json);
    app.on_request_paste_custom_theme_json(move || pasted_json.store(true, Ordering::SeqCst));

    let paper_tint_selected = Rc::clone(&state.paper_tint_selected);
    app.on_request_set_paper_tint(move |tint| {
        paper_tint_selected.store(tint, Ordering::SeqCst);
    });
}

fn invoke_and_assert_theme_studio_callbacks(app: &AppWindow, state: &ThemeStudioCallbackState) {
    app.invoke_request_open_theme_studio();
    app.invoke_request_select_custom_theme(SharedString::from("ocean-calm"));
    app.invoke_request_create_custom_theme(4);
    app.invoke_request_duplicate_custom_theme(SharedString::from("ocean-calm"));
    app.invoke_request_rename_custom_theme(
        SharedString::from("ocean-calm"),
        SharedString::from("Midnight Ocean"),
    );
    app.invoke_request_set_custom_theme_dark(SharedString::from("ocean-calm"), true);
    app.invoke_request_delete_custom_theme(SharedString::from("ocean-calm"));
    app.invoke_request_reset_custom_theme(SharedString::from("ocean-calm"));
    app.invoke_request_studio_select_slot(3);
    app.invoke_request_studio_hsv_changed(210.0, 0.75, 0.85);
    app.invoke_request_studio_hex_submitted(SharedString::from("#2b6cb0"));
    app.invoke_request_studio_reset_slot(3);
    app.invoke_request_export_custom_theme_file(SharedString::from("ocean-calm"));
    app.invoke_request_import_custom_theme_file();
    app.invoke_request_copy_custom_theme_json(SharedString::from("ocean-calm"));
    app.invoke_request_paste_custom_theme_json();
    app.invoke_request_set_paper_tint(1);

    assert!(state.studio_opened.load(Ordering::SeqCst));
    assert_eq!(
        state.selected_custom_id.lock().unwrap().as_str(),
        "ocean-calm"
    );
    assert_eq!(state.created_preset.load(Ordering::SeqCst), 4);
    assert_eq!(state.duplicated_id.lock().unwrap().as_str(), "ocean-calm");
    assert_eq!(
        *state.renamed.lock().unwrap(),
        ("ocean-calm".to_string(), "Midnight Ocean".to_string())
    );
    assert_eq!(
        *state.dark_toggled.lock().unwrap(),
        ("ocean-calm".to_string(), true)
    );
    assert_eq!(state.deleted_id.lock().unwrap().as_str(), "ocean-calm");
    assert_eq!(state.reset_id.lock().unwrap().as_str(), "ocean-calm");
    assert_eq!(state.selected_slot.load(Ordering::SeqCst), 3);
    assert_eq!(*state.hsv_values.lock().unwrap(), (210.0, 0.75, 0.85));
    assert_eq!(state.submitted_hex.lock().unwrap().as_str(), "#2b6cb0");
    assert_eq!(state.reset_slot_idx.load(Ordering::SeqCst), 3);
    assert_eq!(state.exported_id.lock().unwrap().as_str(), "ocean-calm");
    assert!(state.imported_file.load(Ordering::SeqCst));
    assert_eq!(state.copied_json_id.lock().unwrap().as_str(), "ocean-calm");
    assert!(state.pasted_json.load(Ordering::SeqCst));
    assert_eq!(state.paper_tint_selected.load(Ordering::SeqCst), 1);
}

#[test]
fn app_window_binds_theme_studio_and_paper_tint_controls() {
    run_on_ui_thread(|| {
        let app = AppWindow::new().expect("headless AppWindow should initialize");
        assert_theme_studio_models(&app);

        let state = ThemeStudioCallbackState::new();
        register_theme_studio_callbacks(&app, &state);
        invoke_and_assert_theme_studio_callbacks(&app, &state);

        let window_slint = include_str!("../ui/app_window.slint");
        assert!(window_slint.contains("if root.theme-studio-open : ThemeStudioDialog"));
        assert!(window_slint.contains("|| root.theme-studio-open"));
        assert!(window_slint.contains("root.text-paper-tint-label"));
        assert!(window_slint.contains("root.text-theme-customize"));
        assert!(window_slint.contains("root.request-open-theme-studio();"));
    });
}
