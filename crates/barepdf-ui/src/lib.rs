#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

#[allow(
    clippy::all,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable
)]
mod generated {
    slint::include_modules!();
}
pub use generated::*;

#[cfg(test)]
#[deny(clippy::all, clippy::pedantic)]
mod tests {
    use super::{
        AppWindow, BookmarkItem, FreeTextItem, OutlineItem, OverlayRectData, PageItem,
        RecentFileItem, SelectionBox, TabItem, ThumbnailItem, ToolLogItem, ToolsState,
    };
    use slint::{Color, Image, Model, ModelRc, SharedString, VecModel};
    use std::rc::Rc;

    #[test]
    fn exported_ui_structs_preserve_field_values_and_model_contracts() {
        let selection = SelectionBox {
            x: 12.0,
            y: 24.0,
            width: 120.0,
            height: 18.0,
        };
        assert!((selection.x - 12.0).abs() < f32::EPSILON);
        assert!((selection.width - 120.0).abs() < f32::EPSILON);

        let overlay = OverlayRectData {
            x_ratio: 0.1,
            y_ratio: 0.2,
            width_ratio: 0.5,
            height_ratio: 0.05,
            color: Color::from_argb_u8(128, 255, 235, 59),
        };
        assert!((overlay.width_ratio - 0.5).abs() < f32::EPSILON);
        assert_eq!(overlay.color.alpha(), 128);

        let free_text = FreeTextItem {
            page_index: 0,
            x_ratio: 0.1,
            y_ratio: 0.2,
            text: SharedString::from("Typewriter"),
            font_size: 14.0,
            color: Color::from_argb_u8(255, 0, 0, 0),
        };
        assert_eq!(free_text.page_index, 0);
        assert_eq!(free_text.text.as_str(), "Typewriter");
        assert!((free_text.font_size - 14.0).abs() < f32::EPSILON);

        let bookmark = BookmarkItem {
            title: SharedString::from("Intro"),
            page_index: 0,
            page_number: SharedString::from("1"),
        };
        assert_eq!(bookmark.title.as_str(), "Intro");
        assert_eq!(bookmark.page_index, 0);

        let page = PageItem {
            page_index: 2,
            page_number: SharedString::from("3"),
            width: 612.0,
            height: 792.0,
            y_offset: 1600.0,
            bitmap: Image::default(),
            has_bitmap: false,
            selection_boxes: ModelRc::from(Rc::new(VecModel::from(vec![selection.clone()]))),
            search_highlights: ModelRc::default(),
        };
        assert_eq!(page.page_index, 2);
        assert_eq!(page.selection_boxes.row_count(), 1);
        assert_eq!(page.search_highlights.row_count(), 0);

        let thumb = ThumbnailItem {
            page_index: 1,
            page_number: SharedString::from("2"),
            width: 120.0,
            height: 160.0,
            bitmap: Image::default(),
            has_bitmap: false,
            is_selected: true,
        };
        assert!(thumb.is_selected);

        let outline = OutlineItem {
            title: SharedString::from("Chapter 1"),
            page_index: 4,
            depth: 1,
            has_children: true,
            expanded: false,
        };
        assert!(outline.has_children);
        assert!(!outline.expanded);

        let recent = RecentFileItem {
            name: SharedString::from("spec.pdf"),
            path: SharedString::from("C:/docs/spec.pdf"),
        };
        assert_eq!(recent.name.as_str(), "spec.pdf");

        let tab = TabItem {
            id: 7,
            title: SharedString::from("spec.pdf"),
            is_active: true,
            is_loading: false,
        };
        assert_eq!(tab.id, 7);
        assert!(tab.is_active);
        assert!(!tab.is_loading);

        let log_item = ToolLogItem {
            timestamp: SharedString::from("12:00:00"),
            level: 1,
            message: SharedString::from("Started"),
        };
        assert_eq!(log_item.timestamp, "12:00:00");
        assert_eq!(log_item.level, 1);
        assert_eq!(log_item.message, "Started");
    }

    #[test]
    fn context_menu_exposes_only_single_canonical_action_callbacks() {
        type ActionCallbackSetter = fn(&AppWindow, Box<dyn Fn()>);
        let callbacks: [ActionCallbackSetter; 8] = [
            AppWindow::on_request_copy,
            AppWindow::on_context_find_selection,
            AppWindow::on_context_highlight_selection,
            AppWindow::on_request_select_all,
            AppWindow::on_rotate_view_cw,
            AppWindow::on_request_fit_page,
            AppWindow::on_request_prev_page,
            AppWindow::on_request_next_page,
        ];
        assert_eq!(callbacks.len(), 8);

        let context_menu_slint = include_str!("../ui/components/context_menu.slint");
        for canonical in [
            "root.request-copy();",
            "root.context-find-selection();",
            "root.context-highlight-selection();",
            "root.request-select-all();",
            "root.rotate-view-cw();",
            "root.request-fit-page();",
            "root.request-prev-page();",
            "root.request-next-page();",
        ] {
            assert_eq!(
                context_menu_slint.matches(canonical).count(),
                1,
                "expected context menu to invoke `{canonical}` exactly once"
            );
        }

        for duplicate in [
            "root.copy-selection()",
            "root.fit-page()",
            "root.select-all()",
            "root.prev-page()",
            "root.next-page()",
        ] {
            assert!(
                !context_menu_slint.contains(duplicate),
                "unexpected duplicate callback `{duplicate}` in context_menu.slint"
            );
        }
    }

    #[test]
    fn drawing_and_pan_callbacks_and_contracts_are_exposed() {
        type VoidCallbackSetter = fn(&AppWindow, Box<dyn Fn()>);
        type IntCallbackSetter = fn(&AppWindow, Box<dyn Fn(i32)>);
        type BoolGetter = fn(&AppWindow) -> bool;
        type IntGetter = fn(&AppWindow) -> i32;
        type FloatGetter = fn(&AppWindow) -> f32;

        let callbacks: [VoidCallbackSetter; 3] = [
            AppWindow::on_toggle_pan_mode,
            AppWindow::on_drawing_redo,
            AppWindow::on_toggle_drawing_toolbar_position,
        ];
        assert_eq!(callbacks.len(), 3);

        let int_callbacks: [IntCallbackSetter; 2] = [
            AppWindow::on_set_drawing_eraser_size,
            AppWindow::on_select_drawing_tool,
        ];
        assert_eq!(int_callbacks.len(), 2);

        let bool_getters: [BoolGetter; 4] = [
            AppWindow::get_pan_mode_active,
            AppWindow::get_drawing_can_undo,
            AppWindow::get_drawing_can_redo,
            AppWindow::get_drawing_toolbar_at_bottom,
        ];
        assert_eq!(bool_getters.len(), 4);

        let int_getters: [IntGetter; 1] = [AppWindow::get_drawing_eraser_size_index];
        assert_eq!(int_getters.len(), 1);

        let float_getters: [FloatGetter; 1] = [AppWindow::get_drawing_eraser_diameter_norm];
        assert_eq!(float_getters.len(), 1);
    }

    #[test]
    fn crop_and_reorder_callbacks_are_exposed() {
        type CropCallbackSetter = fn(
            &AppWindow,
            Box<dyn Fn(SharedString, SharedString, SharedString, SharedString, SharedString)>,
        );
        type ReorderCallbackSetter = fn(&AppWindow, Box<dyn Fn(SharedString)>);

        let _: CropCallbackSetter = AppWindow::on_request_crop_pages_execute;
        let _: ReorderCallbackSetter = AppWindow::on_request_reorder_pages_execute;
    }

    #[test]
    fn text_note_dialog_properties_and_callbacks_are_exposed() {
        type TextNoteCallbackSetter =
            fn(&AppWindow, Box<dyn Fn(i32, f32, f32, SharedString, f32, i32)>);
        type BoolGetter = fn(&AppWindow) -> bool;
        type BoolSetter = fn(&AppWindow, bool);
        type IntGetter = fn(&AppWindow) -> i32;
        type IntSetter = fn(&AppWindow, i32);
        type FloatGetter = fn(&AppWindow) -> f32;
        type FloatSetter = fn(&AppWindow, f32);
        type StringGetter = fn(&AppWindow) -> SharedString;
        type StringSetter = fn(&AppWindow, SharedString);

        let _: TextNoteCallbackSetter = AppWindow::on_request_add_free_text;
        let _: BoolGetter = AppWindow::get_text_note_dialog_open;
        let _: BoolSetter = AppWindow::set_text_note_dialog_open;
        let _: IntGetter = AppWindow::get_text_note_page_index;
        let _: IntSetter = AppWindow::set_text_note_page_index;
        let _: FloatGetter = AppWindow::get_text_note_norm_x;
        let _: FloatSetter = AppWindow::set_text_note_norm_x;
        let _: FloatGetter = AppWindow::get_text_note_norm_y;
        let _: FloatSetter = AppWindow::set_text_note_norm_y;
        let _: StringGetter = AppWindow::get_text_note_content;
        let _: StringSetter = AppWindow::set_text_note_content;
        let _: FloatGetter = AppWindow::get_text_note_font_size;
        let _: FloatSetter = AppWindow::set_text_note_font_size;
        let _: IntGetter = AppWindow::get_text_note_color_index;
        let _: IntSetter = AppWindow::set_text_note_color_index;

        let slint_dialog = include_str!("../ui/dialogs/text_annotation_dialog.slint");
        assert!(slint_dialog.contains("export component TextAnnotationDialog"));
        assert!(slint_dialog.contains("callback insert(string, float, int);"));
        assert!(slint_dialog.contains("callback close();"));
        assert!(slint_dialog.contains("dialog-width: 440px;"));
        assert!(slint_dialog.contains("dialog-height: 280px;"));
        assert!(slint_dialog.contains("12pt"));
        assert!(slint_dialog.contains("14pt"));
        assert!(slint_dialog.contains("18pt"));
        assert!(slint_dialog.contains("24pt"));
    }

    fn assert_tools_state_api<'a>(_: &ToolsState<'a>) {
        type ToolsBoolGetter<'b> = fn(&ToolsState<'b>) -> bool;
        type ToolsBoolSetter<'b> = fn(&ToolsState<'b>, bool);
        type ToolsFloatGetter<'b> = fn(&ToolsState<'b>) -> f32;
        type ToolsFloatSetter<'b> = fn(&ToolsState<'b>, f32);
        type ToolsStringGetter<'b> = fn(&ToolsState<'b>) -> SharedString;
        type ToolsStringSetter<'b> = fn(&ToolsState<'b>, SharedString);
        type ToolLogModelSetter<'b> = fn(&ToolsState<'b>, ModelRc<ToolLogItem>);
        type ToolLogModelGetter<'b> = fn(&ToolsState<'b>) -> ModelRc<ToolLogItem>;

        let _: ToolLogModelSetter<'a> = ToolsState::set_tools_logs;
        let _: ToolLogModelGetter<'a> = ToolsState::get_tools_logs;
        let _: ToolsFloatGetter<'a> = ToolsState::get_tools_progress;
        let _: ToolsFloatSetter<'a> = ToolsState::set_tools_progress;
        let _: ToolsStringGetter<'a> = ToolsState::get_tools_progress_status;
        let _: ToolsStringSetter<'a> = ToolsState::set_tools_progress_status;
        let _: ToolsBoolGetter<'a> = ToolsState::get_tools_running_in_background;
        let _: ToolsBoolSetter<'a> = ToolsState::set_tools_running_in_background;
        let _: ToolsBoolGetter<'a> = ToolsState::get_tools_logs_expanded;
        let _: ToolsBoolSetter<'a> = ToolsState::set_tools_logs_expanded;
        let _: ToolsStringGetter<'a> = ToolsState::get_tools_background_output_path;
        let _: ToolsStringSetter<'a> = ToolsState::set_tools_background_output_path;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_hide_background;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_log_title;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_log_clear;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_log_empty;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_crop_unit_pt;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_crop_unit_px;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_crop_canvas_hint;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_crop_preview_prev;
        let _: ToolsStringSetter<'a> = ToolsState::set_text_tools_crop_preview_next;
    }

    #[test]
    fn shell_tools_crop_and_tour_properties_and_callbacks_are_exposed() {
        type VoidCallbackSetter = fn(&AppWindow, Box<dyn Fn()>);
        type BoolCallbackSetter = fn(&AppWindow, Box<dyn Fn(bool)>);
        type IntCallbackSetter = fn(&AppWindow, Box<dyn Fn(i32)>);
        type TwoIntCallbackSetter = fn(&AppWindow, Box<dyn Fn(i32, i32)>);
        type FourFloatCallbackSetter = fn(&AppWindow, Box<dyn Fn(f32, f32, f32, f32)>);
        type BoolGetter = fn(&AppWindow) -> bool;
        type BoolSetter = fn(&AppWindow, bool);
        type IntGetter = fn(&AppWindow) -> i32;
        type IntSetter = fn(&AppWindow, i32);
        type FloatGetter = fn(&AppWindow) -> f32;
        type FloatSetter = fn(&AppWindow, f32);
        type StringSetter = fn(&AppWindow, SharedString);
        type ToolThumbModelSetter = fn(&AppWindow, ModelRc<ThumbnailItem>);

        let void_callbacks: [VoidCallbackSetter; 5] = [
            AppWindow::on_request_paste,
            AppWindow::on_request_hide_tools_to_background,
            AppWindow::on_request_cancel_tools,
            AppWindow::on_request_clear_tools_log,
            AppWindow::on_request_start_onboarding,
        ];
        assert_eq!(void_callbacks.len(), 5);
        let _: VoidCallbackSetter = AppWindow::on_request_finish_onboarding;
        let _: BoolCallbackSetter = AppWindow::on_request_crop_unit_changed;
        let _: IntCallbackSetter = AppWindow::on_request_crop_preview_page;
        let _: IntCallbackSetter = AppWindow::on_request_onboarding_step;
        let _: TwoIntCallbackSetter = AppWindow::on_request_tool_thumbnails_visible;
        let _: FourFloatCallbackSetter = AppWindow::on_request_crop_margins_pt_changed;

        let _: ToolThumbModelSetter = AppWindow::set_tool_thumbnails;
        let _: fn(&ToolsState<'_>) = assert_tools_state_api;
        let _: FloatGetter = AppWindow::get_tool_thumbnail_scroll_y;
        let _: FloatGetter = AppWindow::get_tool_thumbnail_viewport_height;
        let _: IntGetter = AppWindow::get_tool_thumbnail_cols;
        let _: BoolGetter = AppWindow::get_crop_unit_px;
        let _: BoolSetter = AppWindow::set_crop_unit_px;
        let _: FloatGetter = AppWindow::get_crop_left_pt;
        let _: FloatSetter = AppWindow::set_crop_left_pt;
        let _: FloatGetter = AppWindow::get_crop_right_pt;
        let _: FloatSetter = AppWindow::set_crop_right_pt;
        let _: FloatGetter = AppWindow::get_crop_top_pt;
        let _: FloatSetter = AppWindow::set_crop_top_pt;
        let _: FloatGetter = AppWindow::get_crop_bottom_pt;
        let _: FloatSetter = AppWindow::set_crop_bottom_pt;
        let _: IntGetter = AppWindow::get_crop_preview_page_index;
        let _: IntSetter = AppWindow::set_crop_preview_page_index;
        let _: BoolGetter = AppWindow::get_onboarding_open;
        let _: BoolSetter = AppWindow::set_onboarding_open;
        let _: IntGetter = AppWindow::get_onboarding_step;
        let _: IntSetter = AppWindow::set_onboarding_step;
        let _: StringSetter = AppWindow::set_text_tour_title;
        let _: StringSetter = AppWindow::set_text_tour_body;
        let _: StringSetter = AppWindow::set_text_tour_prev;
        let _: StringSetter = AppWindow::set_text_tour_next;
        let _: StringSetter = AppWindow::set_text_tour_skip;
        let _: StringSetter = AppWindow::set_text_tour_done;
        let _: StringSetter = AppWindow::set_text_tour_replay;
        let _: StringSetter = AppWindow::set_text_tour_step_counter;
        let _: StringSetter = AppWindow::set_text_capsule_dock_align;
        let _: StringSetter = AppWindow::set_text_loading_short;

        let window_slint = include_str!("../ui/app_window.slint");
        assert!(window_slint.contains("main-focus := FocusScope"));
        assert!(window_slint.contains("PointerEventKind.cancel"));
        assert!(window_slint.contains("OnboardingTour"));
        assert!(window_slint.contains("dock-align-label: root.text-capsule-dock-align;"));
        assert!(window_slint.contains("root.request-hide-tools-to-background();"));
    }

    #[test]
    fn ux_fixes_properties_and_contracts_are_exposed() {
        type BoolGetter = fn(&AppWindow) -> bool;
        type BoolSetter = fn(&AppWindow, bool);
        type IntGetter = fn(&AppWindow) -> i32;
        type IntSetter = fn(&AppWindow, i32);
        type FloatGetter = fn(&AppWindow) -> f32;
        type FloatSetter = fn(&AppWindow, f32);
        type ImageGetter = fn(&AppWindow) -> Image;
        type ImageSetter = fn(&AppWindow, Image);

        let _: IntGetter = AppWindow::get_tool_thumbnail_first_visible;
        let _: IntSetter = AppWindow::set_tool_thumbnail_first_visible;
        let _: IntGetter = AppWindow::get_tool_thumbnail_visible_count;
        let _: IntSetter = AppWindow::set_tool_thumbnail_visible_count;
        let _: FloatGetter = AppWindow::get_sidebar_viewport_height;
        let _: FloatSetter = AppWindow::set_sidebar_viewport_height;
        let _: FloatGetter = AppWindow::get_presentation_page_width;
        let _: FloatSetter = AppWindow::set_presentation_page_width;
        let _: FloatGetter = AppWindow::get_presentation_page_height;
        let _: FloatSetter = AppWindow::set_presentation_page_height;
        let _: ImageGetter = AppWindow::get_crop_preview_image;
        let _: ImageSetter = AppWindow::set_crop_preview_image;
        let _: BoolGetter = AppWindow::get_crop_preview_has_image;
        let _: BoolSetter = AppWindow::set_crop_preview_has_image;

        let window_slint = include_str!("../ui/app_window.slint");
        assert!(window_slint.contains("modal-overlay-open"));
        assert!(window_slint.contains("sidebar-viewport-height"));
        assert!(window_slint.contains("presentation-page-width"));
        assert!(window_slint.contains("presentation-page-height"));
        assert!(window_slint.contains("crop-preview-image"));
        assert!(window_slint.contains("crop-preview-has-image"));
        assert!(window_slint.contains("slide_play_20_regular.svg"));

        let tools_slint = include_str!("../ui/dialogs/tools_dialog.slint");
        let tools_primitives_slint = include_str!("../ui/dialogs/tools/primitives.slint");
        let tools_crop_slint = include_str!("../ui/dialogs/tools/crop_panel.slint");
        let tools_reorder_slint = include_str!("../ui/dialogs/tools/reorder_panel.slint");
        assert!(tools_primitives_slint.contains("scrolled => { self.report-visible(); }"));
        assert!(tools_reorder_slint.contains("scrolled => { self.report-visible(); }"));
        assert!(tools_slint.contains("tool-thumbnail-first-visible"));
        assert!(tools_slint.contains("tool-thumbnail-visible-count"));
        assert!(tools_slint.contains("crop-preview-has-image"));
        assert!(tools_crop_slint.contains("crop-preview-has-image"));
    }
}
