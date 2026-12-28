use super::crop_preview::reset_crop_preview;
use super::render_dispatch::send_render_command;
use super::theme_i18n::{is_pdf_path, persist_preferences, show_banner};
use crate::application::OpenTab;
use crate::infrastructure::{default_config_path, OutlineNode};
use crate::presentation::callbacks::{
    clear_document_transients, restore_active_view, snapshot_active_view,
};
use crate::presentation::models::refresh_tab_model;
use crate::presentation::state::{AppState, FlatOutlineEntry};
use barepdf_core::{
    DocumentId, DocumentSession, PageIndex, SecretPassword, MAX_OPEN_TABS, MAX_OUTLINE_DEPTH,
    MAX_OUTLINE_ITEMS,
};
use barepdf_render::{OpenDocumentCommand, RenderCommand, RenderScheduler};
use barepdf_ui::{AppWindow, OutlineItem, RecentFileItem};
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

pub(super) const WELCOME_DOCUMENT_NAME: &str = "BarePDF Welcome.pdf";
const WELCOME_PDF: &[u8] = include_bytes!("../../../../../assets/barepdf-welcome.pdf");

pub(super) fn persist_window_state_before_close(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    preferences_path: &Path,
) {
    let mut app = state.borrow_mut();
    snapshot_active_view(&mut app, window);
    crate::presentation::window_chrome::capture_live_window_state(window, &mut app.preferences);
    let (sessions, active_index) = snapshot_sessions(&app);
    app.preferences.open_tabs = sessions;
    app.preferences.active_tab_index = active_index;
    persist_preferences(&app.preferences, preferences_path, None);
}

pub(crate) fn snapshot_sessions(app: &AppState) -> (Vec<DocumentSession>, usize) {
    let active_id = app.application.tabs.active_id();
    let mut active_index = 0;
    let mut sessions = Vec::new();
    for tab in app.application.tabs.tabs() {
        if let Some(path) = &tab.path {
            if Some(tab.id) == active_id {
                active_index = sessions.len();
            }
            let bookmarks = app
                .preferences
                .open_tabs
                .iter()
                .find(|s| &s.path == path)
                .map_or_else(Vec::new, |s| s.bookmarks.clone());
            sessions.push(DocumentSession {
                path: path.clone(),
                page_index: tab.view.current_page,
                scroll_y: tab.view.scroll_y,
                zoom_mode: tab.view.zoom_mode,
                bookmarks,
            });
        }
    }
    (sessions, active_index)
}

pub(crate) fn begin_open(
    path: PathBuf,
    mut password: Option<SecretPassword>,
    state: &Rc<RefCell<AppState>>,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    if !is_pdf_path(&path) {
        if let Some(ref mut secret) = password {
            secret.clear();
        }
        show_banner(window, "Choose an existing PDF file.", false);
        return;
    }
    let path = std::path::absolute(&path).unwrap_or(path);
    let title = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("document.pdf")
        .to_string();
    window.set_password_required(false);
    window.set_password_error(SharedString::default());
    let document_id = {
        let mut app = state.borrow_mut();
        snapshot_active_view(&mut app, window);
        let previous_tab = app.application.tabs.active_id();
        if matches!(
            app.application.tabs.open(path.clone(), title),
            OpenTab::Full
        ) {
            if let Some(ref mut secret) = password {
                secret.clear();
            }
            show_banner(
                window,
                format!("A maximum of {MAX_OPEN_TABS} tabs can be open."),
                false,
            );
            return;
        }
        if app.application.tabs.active_id() != previous_tab {
            app.generation = scheduler.bump_generation();
            app.previous_page = None;
            app.failed_thumbnails.clear();
            app.thumbnail_attempts.clear();
            app.thumbnail_request_pages.clear();
            app.tools.sidebar_thumbnails_document = None;
            app.tools.tool_thumbnails_document = None;
            reset_crop_preview(&mut app, window);
            clear_document_transients(&mut app, window);
        }
        restore_active_view(&mut app, window);
        let Some(tab_id) = app.application.tabs.active_id() else {
            if let Some(ref mut secret) = password {
                secret.clear();
            }
            return;
        };
        let Some(document_id) = DocumentId::new(tab_id.get()) else {
            if let Some(ref mut secret) = password {
                secret.clear();
            }
            return;
        };
        document_id
    };
    let mut app = state.borrow_mut();
    app.application
        .begin_open(document_id, path.clone(), Instant::now());
    app.set_pending_document_password(document_id, password.clone());
    window.set_status_text(SharedString::from("Opening document…"));
    window.set_password_error(SharedString::default());
    if !send_render_command(
        &mut app,
        scheduler,
        RenderCommand::OpenDocument(Box::new(OpenDocumentCommand {
            document_id,
            path,
            password,
        })),
    ) {
        app.application.cancel_open(document_id);
        app.clear_pending_document_password(document_id);
        show_banner(window, "PDF work queue is unavailable. Try again.", true);
    }
    refresh_tab_model(&app, window);
}

pub(super) fn should_open_welcome_document(
    has_explicit_argument: bool,
    has_saved_tabs: bool,
    welcome_seen: bool,
) -> bool {
    !has_explicit_argument && !has_saved_tabs && !welcome_seen
}

pub(super) fn ensure_welcome_document() -> Option<PathBuf> {
    let config_path = default_config_path();
    let parent = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let path = parent.join(WELCOME_DOCUMENT_NAME);

    if matches!(std::fs::read(&path), Ok(bytes) if bytes == WELCOME_PDF) {
        return Some(path);
    }

    if let Err(e) = std::fs::create_dir_all(parent) {
        tracing::warn!(error = %e, "failed to create directory for welcome document");
        return None;
    }

    match tempfile::NamedTempFile::new_in(parent) {
        Ok(mut temp) => {
            use std::io::Write;
            if let Err(e) = temp.write_all(WELCOME_PDF) {
                tracing::warn!(error = %e, "failed to write welcome document bytes");
                return None;
            }
            if let Err(e) = temp.persist(&path) {
                tracing::warn!(error = %e, "failed to persist welcome document");
                return None;
            }
            Some(path)
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to create tempfile for welcome document");
            None
        }
    }
}

pub(crate) fn refresh_outline_model(app: &mut AppState, window: &AppWindow) {
    let mut items = Vec::new();
    let mut flat = Vec::new();
    let outline = std::sync::Arc::clone(app.outline());
    flatten_outline(&outline, &app.expanded_outline, &mut items, &mut flat);
    app.flat_outline = flat;
    window.set_outline_items(ModelRc::new(VecModel::from(items)));
}

pub(super) fn flatten_outline(
    nodes: &[OutlineNode],
    expanded: &HashSet<Vec<usize>>,
    items: &mut Vec<OutlineItem>,
    flat: &mut Vec<FlatOutlineEntry>,
) {
    struct Frame<'a> {
        nodes: &'a [OutlineNode],
        next: usize,
    }

    let mut path = Vec::new();
    let mut stack = vec![Frame { nodes, next: 0 }];
    while let Some(frame) = stack.last_mut() {
        if items.len() >= MAX_OUTLINE_ITEMS {
            tracing::warn!(limit = MAX_OUTLINE_ITEMS, "outline truncated at item limit");
            break;
        }
        if frame.next == frame.nodes.len() {
            stack.pop();
            if !stack.is_empty() {
                path.pop();
            }
            continue;
        }

        let index = frame.next;
        frame.next += 1;
        let node = &frame.nodes[index];
        path.push(index);
        let has_children = !node.children.is_empty();
        let is_expanded = has_children && expanded.contains(&path);
        items.push(OutlineItem {
            title: SharedString::from(if node.title.is_empty() {
                "Untitled"
            } else {
                &node.title
            }),
            page_index: node
                .page_index
                .and_then(|page| i32::try_from(page).ok())
                .unwrap_or(-1),
            depth: i32::try_from(path.len().saturating_sub(1)).unwrap_or(i32::MAX),
            has_children,
            expanded: is_expanded,
        });
        flat.push(FlatOutlineEntry {
            path: path.clone(),
            page_index: node.page_index.and_then(PageIndex::checked_new),
            has_children,
        });
        if is_expanded && path.len() < MAX_OUTLINE_DEPTH {
            stack.push(Frame {
                nodes: &node.children,
                next: 0,
            });
        } else {
            if is_expanded && has_children {
                tracing::warn!(
                    limit = MAX_OUTLINE_DEPTH,
                    "outline truncated at depth limit"
                );
            }
            path.pop();
        }
    }
}

pub(super) fn refresh_recent_files(app: &mut AppState, window: &AppWindow) {
    let items = app
        .preferences
        .recent_files
        .iter()
        .take(5)
        .map(|path| {
            let name = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(path);
            RecentFileItem {
                name: SharedString::from(name),
                path: SharedString::from(path),
            }
        })
        .collect::<Vec<_>>();
    window.set_recent_files(ModelRc::new(VecModel::from(items)));
}
