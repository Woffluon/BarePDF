use crate::presentation::state::AppState;

use crate::presentation::ui::{invalidate_layout_and_render, zoom_mode_index};
use barepdf_i18n::{t, LanguageExt as _, ResolvedLanguage};
use barepdf_render::RenderScheduler;
use barepdf_ui::AppWindow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HudCommandItem {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudCommandDef {
    pub id: &'static str,
    pub title_key: &'static str,
    pub subtitle_key: &'static str,
    pub action: HudAction,
}

impl HudCommandDef {
    #[must_use]
    pub fn resolve(self, lang: ResolvedLanguage) -> HudCommandItem {
        HudCommandItem {
            id: self.id,
            title: t(lang, self.title_key),
            subtitle: t(lang, self.subtitle_key),
        }
    }
}

pub const HUD_COMMAND_DEFS: &[HudCommandDef] = &[
    HudCommandDef {
        id: "zen",
        title_key: "hud.cmd.zen.title",
        subtitle_key: "hud.cmd.zen.subtitle",
        action: HudAction::ToggleFullscreen,
    },
    HudCommandDef {
        id: "invert_colors",
        title_key: "hud.cmd.invert_colors.title",
        subtitle_key: "hud.cmd.invert_colors.subtitle",
        action: HudAction::ToggleInvertColors,
    },
    HudCommandDef {
        id: "theme_system",
        title_key: "hud.cmd.theme_system.title",
        subtitle_key: "hud.cmd.theme_system.subtitle",
        action: HudAction::SetTheme(barepdf_core::ThemeMode::System),
    },
    HudCommandDef {
        id: "theme_light",
        title_key: "hud.cmd.theme_light.title",
        subtitle_key: "hud.cmd.theme_light.subtitle",
        action: HudAction::SetTheme(barepdf_core::ThemeMode::Light),
    },
    HudCommandDef {
        id: "theme_dark",
        title_key: "hud.cmd.theme_dark.title",
        subtitle_key: "hud.cmd.theme_dark.subtitle",
        action: HudAction::SetTheme(barepdf_core::ThemeMode::Dark),
    },
    HudCommandDef {
        id: "theme_sepia",
        title_key: "hud.cmd.theme_sepia.title",
        subtitle_key: "hud.cmd.theme_sepia.subtitle",
        action: HudAction::SetTheme(barepdf_core::ThemeMode::Sepia),
    },
    HudCommandDef {
        id: "theme_midnight",
        title_key: "hud.cmd.theme_midnight.title",
        subtitle_key: "hud.cmd.theme_midnight.subtitle",
        action: HudAction::SetTheme(barepdf_core::ThemeMode::Midnight),
    },
    HudCommandDef {
        id: "tint_sepia",
        title_key: "hud.cmd.tint_sepia.title",
        subtitle_key: "hud.cmd.tint_sepia.subtitle",
        action: HudAction::SetPaperTint(1),
    },
    HudCommandDef {
        id: "tint_night",
        title_key: "hud.cmd.tint_night.title",
        subtitle_key: "hud.cmd.tint_night.subtitle",
        action: HudAction::SetPaperTint(2),
    },
    HudCommandDef {
        id: "tint_amber",
        title_key: "hud.cmd.tint_amber.title",
        subtitle_key: "hud.cmd.tint_amber.subtitle",
        action: HudAction::SetPaperTint(3),
    },
    HudCommandDef {
        id: "tint_normal",
        title_key: "hud.cmd.tint_normal.title",
        subtitle_key: "hud.cmd.tint_normal.subtitle",
        action: HudAction::SetPaperTint(0),
    },
    HudCommandDef {
        id: "print",
        title_key: "hud.cmd.print.title",
        subtitle_key: "hud.cmd.print.subtitle",
        action: HudAction::RequestPrint,
    },
    HudCommandDef {
        id: "fit_width",
        title_key: "hud.cmd.fit_width.title",
        subtitle_key: "hud.cmd.fit_width.subtitle",
        action: HudAction::SetZoomMode(barepdf_core::ZoomMode::FitWidth),
    },
    HudCommandDef {
        id: "fit_page",
        title_key: "hud.cmd.fit_page.title",
        subtitle_key: "hud.cmd.fit_page.subtitle",
        action: HudAction::SetZoomMode(barepdf_core::ZoomMode::FitPage),
    },
    HudCommandDef {
        id: "view_book",
        title_key: "hud.cmd.view_book.title",
        subtitle_key: "hud.cmd.view_book.subtitle",
        action: HudAction::SetViewingMode(barepdf_core::ViewingMode::BookMode),
    },
    HudCommandDef {
        id: "view_continuous",
        title_key: "hud.cmd.view_continuous.title",
        subtitle_key: "hud.cmd.view_continuous.subtitle",
        action: HudAction::SetViewingMode(barepdf_core::ViewingMode::ContinuousVertical),
    },
    HudCommandDef {
        id: "view_single",
        title_key: "hud.cmd.view_single.title",
        subtitle_key: "hud.cmd.view_single.subtitle",
        action: HudAction::SetViewingMode(barepdf_core::ViewingMode::SinglePage),
    },
    HudCommandDef {
        id: "view_two_page",
        title_key: "hud.cmd.view_two_page.title",
        subtitle_key: "hud.cmd.view_two_page.subtitle",
        action: HudAction::SetViewingMode(barepdf_core::ViewingMode::TwoPageSpread),
    },
];

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[must_use]
pub fn filter_hud_commands(lang: ResolvedLanguage, query: &str) -> Vec<HudCommandItem> {
    let q = query.trim();
    HUD_COMMAND_DEFS
        .iter()
        .map(|def| def.resolve(lang))
        .filter(|item| {
            q.is_empty()
                || contains_ignore_ascii_case(item.title, q)
                || contains_ignore_ascii_case(item.subtitle, q)
                || contains_ignore_ascii_case(item.id, q)
        })
        .collect()
}

pub(crate) fn refresh_command_palette_model(
    window: &AppWindow,
    lang: ResolvedLanguage,
    query: &str,
) {
    let matching = filter_hud_commands(lang, query);
    let titles: Vec<slint::SharedString> = matching
        .iter()
        .map(|c| slint::SharedString::from(c.title))
        .collect();
    let subtitles: Vec<slint::SharedString> = matching
        .iter()
        .map(|c| slint::SharedString::from(c.subtitle))
        .collect();
    window.set_command_palette_titles(slint::ModelRc::new(slint::VecModel::from(titles)));
    window.set_command_palette_subtitles(slint::ModelRc::new(slint::VecModel::from(subtitles)));
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HudAction {
    None,
    NavigateToPage(u32),
    ToggleFullscreen,
    ToggleInvertColors,
    SetTheme(barepdf_core::ThemeMode),
    SetPaperTint(u8),
    RequestPrint,
    SetZoomMode(barepdf_core::ZoomMode),
    SetViewingMode(barepdf_core::ViewingMode),
}

#[must_use]
pub fn parse_hud_action(lang: ResolvedLanguage, query: &str) -> HudAction {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return HudAction::None;
    }
    if let Ok(page_num) = trimmed.parse::<u32>() {
        if page_num >= 1 {
            return HudAction::NavigateToPage(page_num - 1);
        }
    }

    for def in HUD_COMMAND_DEFS {
        if trimmed.eq_ignore_ascii_case(def.id)
            || trimmed.eq_ignore_ascii_case(t(lang, def.title_key))
        {
            return def.action;
        }
    }

    let lower = trimmed.to_lowercase();
    if lower.contains("zen")
        || lower.contains("fullscreen")
        || lower.contains("full screen")
        || lower.contains("tam ekran")
        || lower.contains("pantalla completa")
        || lower.contains("f11")
    {
        HudAction::ToggleFullscreen
    } else if lower.contains("theme") || lower.contains("tema") {
        if lower.contains("midnight")
            || lower.contains("gece")
            || lower.contains("medianoche")
        {
            HudAction::SetTheme(barepdf_core::ThemeMode::Midnight)
        } else if lower.contains("sepia") || lower.contains("sepya") {
            HudAction::SetTheme(barepdf_core::ThemeMode::Sepia)
        } else if lower.contains("dark")
            || lower.contains("koyu")
            || lower.contains("oscuro")
        {
            HudAction::SetTheme(barepdf_core::ThemeMode::Dark)
        } else if lower.contains("light")
            || lower.contains("açık")
            || lower.contains("acik")
            || lower.contains("claro")
        {
            HudAction::SetTheme(barepdf_core::ThemeMode::Light)
        } else if lower.contains("system")
            || lower.contains("sistem")
            || lower.contains("sistema")
        {
            HudAction::SetTheme(barepdf_core::ThemeMode::System)
        } else {
            HudAction::None
        }
    } else if lower.contains("midnight")
        || lower.contains("gece mavisi")
        || lower.contains("medianoche")
    {
        HudAction::SetTheme(barepdf_core::ThemeMode::Midnight)
    } else if lower.contains("night")
        || lower.contains("gece")
        || lower.contains("dark")
        || lower.contains("noche")
    {
        HudAction::SetPaperTint(2)
    } else if lower.contains("invert") || lower.contains("ters") {
        HudAction::ToggleInvertColors
    } else if lower.contains("sepia") || lower.contains("sepya") {
        HudAction::SetPaperTint(1)
    } else if lower.contains("amber")
        || lower.contains("kehribar")
        || lower.contains("ámbar")
        || lower.contains("ambar")
    {
        HudAction::SetPaperTint(3)
    } else if lower.contains("normal") || lower.contains("orijinal") || lower.contains("original") {
        HudAction::SetPaperTint(0)
    } else if lower.contains("print")
        || lower.contains("yazd")
        || lower.contains("imprimir")
    {
        HudAction::RequestPrint
    } else if lower.contains("fit width")
        || lower.contains("fit to width")
        || lower.contains("geni")
        || lower.contains("ajustar ancho")
        || lower.contains("ajustar al ancho")
    {
        HudAction::SetZoomMode(barepdf_core::ZoomMode::FitWidth)
    } else if lower.contains("fit page")
        || lower.contains("fit entire page")
        || lower.contains("sayfa s")
        || lower.contains("tam sayfa")
        || lower.contains("ajustar página")
        || lower.contains("ajustar pagina")
    {
        HudAction::SetZoomMode(barepdf_core::ZoomMode::FitPage)
    } else if lower.contains("book") || lower.contains("kitap") || lower.contains("libro") {
        HudAction::SetViewingMode(barepdf_core::ViewingMode::BookMode)
    } else if lower.contains("two page")
        || lower.contains("çift")
        || lower.contains("spread")
        || lower.contains("doble página")
        || lower.contains("doble pagina")
        || lower.contains("dos páginas")
        || lower.contains("dos paginas")
    {
        HudAction::SetViewingMode(barepdf_core::ViewingMode::TwoPageSpread)
    } else if lower.contains("single page")
        || lower.contains("tek sayfa")
        || lower.contains("una página")
        || lower.contains("una pagina")
    {
        HudAction::SetViewingMode(barepdf_core::ViewingMode::SinglePage)
    } else if lower.contains("continuous")
        || lower.contains("sürekli")
        || lower.contains("continuo")
    {
        HudAction::SetViewingMode(barepdf_core::ViewingMode::ContinuousVertical)
    } else {
        HudAction::None
    }
}

pub fn execute_hud_action(
    action: HudAction,
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
) {
    match action {
        HudAction::None => {}
        HudAction::NavigateToPage(target_index) => {
            super::ui::navigate_to_page_inner(target_index, app, scheduler, window);
        }
        HudAction::ToggleFullscreen => {
            let new_mode = app.request_toggle_fullscreen();
            let enabled = new_mode == barepdf_core::WindowMode::FullScreen;
            window.set_window_mode(if enabled { 1 } else { 0 });
            super::window_chrome::apply_fullscreen_state(window, app, enabled);
        }
        HudAction::ToggleInvertColors => {
            app.preferences.invert_colors = !app.preferences.invert_colors;
            scheduler.set_invert_colors(app.preferences.invert_colors);
            window.set_invert_page_colors(app.preferences.invert_colors);
            invalidate_layout_and_render(app, scheduler, window, true);
        }
        HudAction::SetTheme(theme) => {
            app.preferences.theme = theme;
            app.preferences.active_custom_theme_id = None;
            app.preferences.paper_tint = 0;
            window.set_paper_tint(0);
            crate::presentation::ui::apply_active_theme(window, &app.preferences);
            crate::presentation::models::refresh_custom_theme_models(app, window, true);
        }
        HudAction::SetPaperTint(tint) => {
            let clamped = tint.min(3);
            app.preferences.paper_tint = clamped;
            window.set_paper_tint(i32::from(clamped));
            invalidate_layout_and_render(app, scheduler, window, false);
        }
        HudAction::RequestPrint => {}
        HudAction::SetZoomMode(mode) => {
            app.zoom_mode = mode;
            app.preferences.zoom_mode = mode;
            window.set_zoom_mode(zoom_mode_index(app.zoom_mode));
            invalidate_layout_and_render(app, scheduler, window, false);
        }
        HudAction::SetViewingMode(mode) => {
            app.viewing_mode = mode;
            app.preferences.viewing_mode = mode;
            app.layout_key = None;
            window.set_view_mode(crate::presentation::ui::view_mode_index(app.viewing_mode));
            window.set_view_mode_label(slint::SharedString::from(
                crate::presentation::ui::view_mode_label(
                    app.viewing_mode,
                    app.preferences.language.resolve(),
                ),
            ));
            crate::presentation::ui::navigate_to_page_inner(
                app.current_page,
                app,
                scheduler,
                window,
            );
        }
    }
}

pub fn execute_hud_command(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
    query: &str,
) -> HudAction {
    handle_hud_query(app, scheduler, window, query)
}

pub fn handle_hud_query(
    app: &mut AppState,
    scheduler: &RenderScheduler,
    window: &AppWindow,
    query: &str,
) -> HudAction {
    let lang = app.preferences.language.resolve();
    let action = parse_hud_action(lang, query);
    window.set_command_palette_open(false);

    if action == HudAction::None {
        let trimmed = query.trim();
        if !trimmed.is_empty() {
            crate::presentation::ui::show_banner(
                window,
                format!("Unknown command: {trimmed}"),
                false,
            );
        }
    } else {
        execute_hud_action(action, app, scheduler, window);
    }

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::ComponentHandle;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn parse_hud_action_identifies_all_commands() {
        for lang in [
            ResolvedLanguage::English,
            ResolvedLanguage::Turkish,
            ResolvedLanguage::Spanish,
        ] {
            assert_eq!(parse_hud_action(lang, "print"), HudAction::RequestPrint);
            assert_eq!(parse_hud_action(lang, "PRINT"), HudAction::RequestPrint);
            assert_eq!(parse_hud_action(lang, "  print  "), HudAction::RequestPrint);
            assert_eq!(parse_hud_action(lang, "yazdır"), HudAction::RequestPrint);
            assert_eq!(parse_hud_action(lang, "imprimir"), HudAction::RequestPrint);
            assert_eq!(parse_hud_action(lang, "zen"), HudAction::ToggleFullscreen);
            assert_eq!(
                parse_hud_action(lang, "invert"),
                HudAction::ToggleInvertColors
            );
            assert_eq!(parse_hud_action(lang, "42"), HudAction::NavigateToPage(41));
            assert_eq!(parse_hud_action(lang, ""), HudAction::None);

            for def in HUD_COMMAND_DEFS {
                let item = def.resolve(lang);
                assert_eq!(parse_hud_action(lang, item.id), def.action);
                assert_eq!(parse_hud_action(lang, item.title), def.action);
            }
        }

        assert_eq!(
            parse_hud_action(ResolvedLanguage::English, "Print Document (Ctrl+P)"),
            HudAction::RequestPrint
        );
        assert_eq!(
            parse_hud_action(ResolvedLanguage::Turkish, "Belgeyi Yazdır (Ctrl+P)"),
            HudAction::RequestPrint
        );
        assert_eq!(
            parse_hud_action(ResolvedLanguage::Spanish, "Imprimir documento (Ctrl+P)"),
            HudAction::RequestPrint
        );
    }

    #[test]
    fn all_hud_commands_contain_valid_print_item() {
        for (lang, expected_subtitle, filter_query) in [
            (ResolvedLanguage::English, "Open print preview", "preview"),
            (
                ResolvedLanguage::Turkish,
                "Yazdırma önizlemesini aç",
                "önizleme",
            ),
            (
                ResolvedLanguage::Spanish,
                "Abrir vista previa de impresión",
                "vista previa",
            ),
        ] {
            let items = filter_hud_commands(lang, "");
            assert_eq!(items.len(), HUD_COMMAND_DEFS.len());
            let print_item = items.iter().find(|cmd| cmd.id == "print");
            assert!(print_item.is_some());
            let print_item = print_item.unwrap();
            assert_eq!(print_item.subtitle, expected_subtitle);
            assert!(!print_item.subtitle.contains("Windows"));
            assert_eq!(
                parse_hud_action(lang, print_item.id),
                HudAction::RequestPrint
            );
            assert_eq!(
                parse_hud_action(lang, print_item.title),
                HudAction::RequestPrint
            );

            let filtered = filter_hud_commands(lang, filter_query);
            assert!(filtered.iter().any(|cmd| cmd.id == "print"));
        }
    }

    #[test]
    fn hud_print_action_dispatch_avoids_refcell_borrow_panic() {
        let state = Rc::new(RefCell::new(AppState::new(
            barepdf_core::UserPreferences::default(),
        )));
        let print_called = Rc::new(AtomicBool::new(false));

        let state_print = state.clone();
        let print_called_clone = print_called.clone();
        let on_request_print = move || {
            let mut _app = state_print.borrow_mut();
            print_called_clone.store(true, Ordering::SeqCst);
        };

        let state_cmd = state.clone();
        let action = {
            let mut _app = state_cmd.borrow_mut();
            parse_hud_action(ResolvedLanguage::English, "print")
        };

        if action == HudAction::RequestPrint {
            on_request_print();
        }

        assert!(print_called.load(Ordering::SeqCst));
    }

    #[test]
    fn hud_commands_all_registered_ids_execute_cleanly() {
        crate::presentation::test_support::run_on_ui_thread(|| {
            let mut app = AppState::new(barepdf_core::UserPreferences::default());
            let engine =
                crate::infrastructure::pdf_runtime::TestPdfiumEngine::new().expect("pdf engine");
            let scheduler =
                RenderScheduler::spawn(engine, barepdf_core::MemoryBudget::new(1024 * 1024));
            let window = AppWindow::new().expect("slint app window");

            for item in HUD_COMMAND_DEFS {
                let action = execute_hud_command(&mut app, &scheduler, &window, item.id);
                assert_ne!(
                    action,
                    HudAction::None,
                    "command ID '{}' failed to parse a recognized HudAction",
                    item.id
                );
                let banner = window.get_banner_text();
                assert!(
                    !banner.starts_with("Unknown command"),
                    "command ID '{}' failed to match and produced banner: {}",
                    item.id,
                    banner
                );
            }
        });
    }

    #[test]
    fn parse_and_execute_hud_theme_commands_reset_paper_tint() {
        use barepdf_core::{CustomThemeProfile, ThemeMode};

        for (query, expected) in [
            ("theme_system", HudAction::SetTheme(ThemeMode::System)),
            ("theme_light", HudAction::SetTheme(ThemeMode::Light)),
            ("theme_dark", HudAction::SetTheme(ThemeMode::Dark)),
            ("theme_sepia", HudAction::SetTheme(ThemeMode::Sepia)),
            ("theme_midnight", HudAction::SetTheme(ThemeMode::Midnight)),
            ("theme sepia", HudAction::SetTheme(ThemeMode::Sepia)),
            ("tema gece mavisi", HudAction::SetTheme(ThemeMode::Midnight)),
            ("midnight", HudAction::SetTheme(ThemeMode::Midnight)),
            ("sepia", HudAction::SetPaperTint(1)),
            ("night", HudAction::SetPaperTint(2)),
            ("amber", HudAction::SetPaperTint(3)),
            ("normal", HudAction::SetPaperTint(0)),
        ] {
            assert_eq!(
                parse_hud_action(ResolvedLanguage::English, query),
                expected,
                "EN mismatch for '{query}'"
            );
        }

        for (query, expected) in [
            ("tema sistem", HudAction::SetTheme(ThemeMode::System)),
            ("tema açık", HudAction::SetTheme(ThemeMode::Light)),
            ("tema koyu", HudAction::SetTheme(ThemeMode::Dark)),
            ("tema sepya", HudAction::SetTheme(ThemeMode::Sepia)),
            ("gece mavisi", HudAction::SetTheme(ThemeMode::Midnight)),
            ("sepya", HudAction::SetPaperTint(1)),
            ("gece", HudAction::SetPaperTint(2)),
        ] {
            assert_eq!(
                parse_hud_action(ResolvedLanguage::Turkish, query),
                expected,
                "TR mismatch for '{query}'"
            );
        }

        for (query, expected) in [
            ("tema sistema", HudAction::SetTheme(ThemeMode::System)),
            ("tema claro", HudAction::SetTheme(ThemeMode::Light)),
            ("tema oscuro", HudAction::SetTheme(ThemeMode::Dark)),
            ("tema sepia", HudAction::SetTheme(ThemeMode::Sepia)),
            ("medianoche", HudAction::SetTheme(ThemeMode::Midnight)),
            ("noche", HudAction::SetPaperTint(2)),
            ("ámbar", HudAction::SetPaperTint(3)),
        ] {
            assert_eq!(
                parse_hud_action(ResolvedLanguage::Spanish, query),
                expected,
                "ES mismatch for '{query}'"
            );
        }

        crate::presentation::test_support::run_on_ui_thread(|| {
            let mut app = AppState::new(barepdf_core::UserPreferences {
                paper_tint: 2,
                custom_themes: vec![CustomThemeProfile::from_preset(
                    ThemeMode::Dark,
                    "custom-dark",
                    "Custom Dark",
                )],
                active_custom_theme_id: Some("custom-dark".into()),
                ..Default::default()
            });
            let engine =
                crate::infrastructure::pdf_runtime::TestPdfiumEngine::new().expect("pdf engine");
            let scheduler =
                RenderScheduler::spawn(engine, barepdf_core::MemoryBudget::new(1024 * 1024));
            let window = AppWindow::new().expect("slint app window");
            window.set_paper_tint(2);

            let action = execute_hud_command(&mut app, &scheduler, &window, "theme_sepia");
            assert_eq!(action, HudAction::SetTheme(ThemeMode::Sepia));
            assert_eq!(app.preferences.theme, ThemeMode::Sepia);
            assert_eq!(window.get_current_theme(), 3);
            assert_eq!(app.preferences.paper_tint, 0);
            assert_eq!(window.get_paper_tint(), 0);
            assert_eq!(app.preferences.active_custom_theme_id, None);
            assert!(!window
                .global::<barepdf_ui::ThemeTokens>()
                .get_custom_active());

            app.preferences.paper_tint = 3;
            window.set_paper_tint(3);
            let action = execute_hud_command(&mut app, &scheduler, &window, "theme_midnight");
            assert_eq!(action, HudAction::SetTheme(ThemeMode::Midnight));
            assert_eq!(app.preferences.theme, ThemeMode::Midnight);
            assert_eq!(window.get_current_theme(), 4);
            assert_eq!(app.preferences.paper_tint, 0);
            assert_eq!(window.get_paper_tint(), 0);

            let _ = scheduler.shutdown();
        });
    }
}
