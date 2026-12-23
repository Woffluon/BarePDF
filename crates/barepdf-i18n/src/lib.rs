#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU8, Ordering};

pub use barepdf_core::{Language, ResolvedLanguage};

// 0 = unset, 1 = English, 2 = Turkish, 3 = Spanish
static WINDOWS_SYSTEM_LANGUAGE: AtomicU8 = AtomicU8::new(0);

#[must_use]
pub fn resolve_language(language: Language) -> ResolvedLanguage {
    match language {
        Language::English => ResolvedLanguage::English,
        Language::Turkish => ResolvedLanguage::Turkish,
        Language::Spanish => ResolvedLanguage::Spanish,
        Language::System => detect_system_language(),
    }
}

pub trait LanguageExt {
    #[must_use]
    fn resolve(self) -> ResolvedLanguage;
}

impl LanguageExt for Language {
    fn resolve(self) -> ResolvedLanguage {
        resolve_language(self)
    }
}

const ENGLISH_TRANSLATIONS: &[(&str, &str)] = &[
    ("action.dismiss", "Dismiss"),
    ("action.retry", "Retry"),
    ("annotation.typewriter", "Typewriter / Text"),
    ("app.title", "BarePDF"),
    ("bookmark.add", "Bookmark page"),
    ("bookmark.added", "Bookmark added"),
    ("bookmark.placeholder", "Bookmark note (optional)…"),
    ("bookmark.remove", "Remove bookmark"),
    ("bookmark.removed", "Bookmark removed"),
    ("capsule.dock_align", "Switch Side"),
    ("command_palette_invert_colors_desc", "High contrast inverted reading mode"),
    ("command_palette_invert_colors_title", "Toggle Inverted Page Colors (Ctrl+I)"),
    ("context.copy", "Copy"),
    ("context.find", "Find in Document"),
    ("context.fit_page", "Fit Page"),
    ("context.highlight", "Highlight"),
    ("context.rotate_cw", "Rotate Clockwise"),
    ("context.select_all", "Select All"),
    ("document.reloaded", "Reloaded document"),
    ("draw.clear", "Clear"),
    ("draw.discard", "Discard"),
    ("draw.eraser", "Eraser"),
    ("draw.pen", "Pen"),
    ("draw.redo", "Redo"),
    ("draw.save", "Save"),
    ("draw.save_as", "Save As…"),
    ("draw.text", "Typewriter / Text"),
    ("draw.typewriter", "Typewriter / Text"),
    ("draw.undo", "Undo"),
    ("empty.desc", "Click 'Open PDF' or drag a PDF file here to begin reading."),
    ("empty.title", "No Document Loaded"),
    ("fullscreen", "Full Screen"),
    ("hud.cmd.fit_page.subtitle", "Scale document page to fit window"),
    ("hud.cmd.fit_page.title", "Zoom: Fit Entire Page"),
    ("hud.cmd.fit_width.subtitle", "Scale document page to window width"),
    ("hud.cmd.fit_width.title", "Zoom: Fit to Width"),
    ("hud.cmd.invert_colors.subtitle", "High contrast inverted reading mode"),
    ("hud.cmd.invert_colors.title", "Toggle Inverted Page Colors (Ctrl+I)"),
    ("hud.cmd.print.subtitle", "Open print preview"),
    ("hud.cmd.print.title", "Print Document (Ctrl+P)"),
    ("hud.cmd.theme_dark.subtitle", "Neutral low-glare dark workspace"),
    ("hud.cmd.theme_dark.title", "Theme: Dark"),
    ("hud.cmd.theme_light.subtitle", "Clean daylight reading workspace"),
    ("hud.cmd.theme_light.title", "Theme: Light"),
    ("hud.cmd.theme_midnight.subtitle", "Deep slate-navy night workspace"),
    ("hud.cmd.theme_midnight.title", "Theme: Midnight"),
    ("hud.cmd.theme_sepia.subtitle", "Warm paper-toned reading workspace"),
    ("hud.cmd.theme_sepia.title", "Theme: Sepia"),
    ("hud.cmd.theme_system.subtitle", "Follow operating system appearance"),
    ("hud.cmd.theme_system.title", "Theme: System"),
    ("hud.cmd.tint_amber.subtitle", "Warm amber glow on deep black"),
    ("hud.cmd.tint_amber.title", "Paper Tint: OLED Amber"),
    ("hud.cmd.tint_night.subtitle", "Inverted high contrast night reading"),
    ("hud.cmd.tint_night.title", "Paper Tint: Dark Invert"),
    ("hud.cmd.tint_normal.subtitle", "Standard PDF colors"),
    ("hud.cmd.tint_normal.title", "Paper Tint: Original"),
    ("hud.cmd.tint_sepia.subtitle", "Eye comfort mode for book reading"),
    ("hud.cmd.tint_sepia.title", "Paper Tint: Warm Sepia"),
    ("hud.cmd.view_book.subtitle", "Two pages with first page as cover"),
    ("hud.cmd.view_book.title", "View Mode: Book Mode"),
    ("hud.cmd.view_continuous.subtitle", "Scroll pages vertically"),
    ("hud.cmd.view_continuous.title", "View Mode: Continuous"),
    ("hud.cmd.view_single.subtitle", "Display one page at a time"),
    ("hud.cmd.view_single.title", "View Mode: Single Page"),
    ("hud.cmd.view_two_page.subtitle", "Side-by-side spread view"),
    ("hud.cmd.view_two_page.title", "View Mode: Two Pages"),
    ("hud.cmd.zen.subtitle", "Focus view without distractions"),
    ("hud.cmd.zen.title", "Toggle Full Screen (F11)"),
    ("language.english", "English"),
    ("language.spanish", "Español"),
    ("language.turkish", "Türkçe"),
    ("open.file", "Open PDF"),
    ("open.file.tooltip", "Open PDF Document (Ctrl+O)"),
    ("outline.empty", "This document has no outline."),
    ("page.next", "Next page"),
    ("page.previous", "Previous page"),
    ("page.thumbnail", "Page"),
    ("paper_tint.amber", "Amber"),
    ("paper_tint.label", "Paper Tint"),
    ("paper_tint.night", "Night"),
    ("paper_tint.normal", "Original"),
    ("paper_tint.sepia", "Sepia"),
    ("password.cancel", "Cancel"),
    ("password.desc", "This document is encrypted. Enter password to open:"),
    ("password.error.too_long", "Password is too long."),
    ("password.placeholder", "Password"),
    ("password.title", "Password Required"),
    ("password.unlock", "Unlock"),
    ("paste.note_prefilled", "Clipboard text prefilled into note"),
    ("presentation", "Presentation"),
    ("presentation.exit", "Exit (Esc)"),
    ("print.action", "Print"),
    ("print.busy", "Another print job is already active."),
    ("print.cancel", "Cancel"),
    ("print.default_document", "BarePDF document"),
    ("print.dialog_failed", "Could not open the print dialog."),
    ("print.dialog_unavailable", "The Windows print dialog is unavailable."),
    ("print.open_document", "Open a PDF before printing."),
    ("print.preview.all_pages", "All"),
    ("print.preview.cancel_tooltip", "Cancel print preview"),
    ("print.preview.continue", "Continue"),
    ("print.preview.copies", "Copies"),
    ("print.preview.current_page", "Current"),
    ("print.preview.custom_range", "Custom"),
    ("print.preview.duplex", "Two-sided printing"),
    ("print.preview.duplex.long", "Flip on long edge"),
    ("print.preview.duplex.off", "One-sided"),
    ("print.preview.duplex.short", "Flip on short edge"),
    ("print.preview.empty", "Page preview"),
    ("print.preview.more_settings", "More settings"),
    ("print.preview.n_up", "Pages per sheet"),
    ("print.preview.orientation", "Orientation"),
    ("print.preview.orientation.auto", "Auto"),
    ("print.preview.orientation.landscape", "Landscape"),
    ("print.preview.orientation.portrait", "Portrait"),
    ("print.preview.page", "Page"),
    ("print.preview.page_range", "Page range"),
    ("print.preview.paper_size", "Paper size"),
    ("print.preview.printer", "Destination"),
    ("print.preview.range_accessible", "Print page range"),
    ("print.preview.range_placeholder", "All pages or 1-3"),
    ("print.preview.scale", "Scale"),
    ("print.preview.scale.custom", "Custom"),
    ("print.preview.scale.default", "100%"),
    ("print.preview.scale.fit", "Fit to printable area"),
    ("print.preview.select_printer", "Select a printer"),
    ("print.preview.title", "Print preview"),
    ("print.queue_failed", "Could not queue the print job."),
    ("print.start_failed", "Could not start printing."),
    ("print.status.cancelled", "Printing cancelled."),
    ("print.status.cancelling", "Cancelling print job…"),
    ("print.status.complete", "Printing complete."),
    ("print.status.failed", "Printing failed."),
    ("print.status.preparing", "Preparing print job…"),
    ("print.status.progress", "Printing page"),
    ("print.unavailable", "Printing is unavailable."),
    ("recent.title", "Recent files"),
    ("search.counter", "{current} / {total}"),
    ("search.match_case", "Match Case"),
    ("search.no_matches", "No matches found"),
    ("search.placeholder", "Find in document..."),
    ("search.whole_word", "Whole Word"),
    ("settings", "Settings"),
    ("settings.about", "About"),
    ("settings.appearance", "Appearance"),
    ("settings.close", "Close"),
    ("settings.developer", "Developer"),
    ("settings.language", "Language"),
    ("settings.manifesto", "Manifesto"),
    ("settings.manifesto.button", "Read the Manifesto ↗"),
    ("settings.project_website", "Website"),
    ("settings.reading_dir", "Reading Direction"),
    ("settings.reading_dir.ltr", "Left to Right (LTR)"),
    ("settings.reading_dir.rtl", "Right to Left (RTL)"),
    ("settings.theme", "Theme"),
    ("settings.theme.dark", "Dark"),
    ("settings.theme.light", "Light"),
    ("settings.theme.midnight", "Midnight"),
    ("settings.theme.sepia", "Sepia"),
    ("settings.theme.system", "System"),
    ("settings.title", "Preferences"),
    ("settings.view_mode", "Default View Mode"),
    ("settings_invert_colors", "Invert page colors"),
    ("sidebar.bookmarks", "Bookmarks"),
    ("sidebar.outline", "Outline"),
    ("sidebar.thumbnails", "Thumbnails"),
    ("sidebar.toggle", "Sidebar"),
    ("sign.apply", "Apply Signature"),
    ("sign.cancel", "Cancel"),
    ("sign.clear", "Clear"),
    ("sign.draw_tab", "Draw Signature"),
    ("sign.image_tab", "Upload Image"),
    ("sign.pick_image", "Choose Image (PNG/JPG)…"),
    ("sign.place", "Place on Page"),
    ("sign.title", "Add Signature"),
    ("status.error", "Error: {error}"),
    ("status.loading", "Loading"),
    ("status.opened", "{name} ({pages} pages)"),
    ("status.opening", "Opening document..."),
    ("status.ready", "Ready"),
    ("status.reloaded", "Reloaded document"),
    ("status.saved", "Saved changes to {name}"),
    ("tab.new", "New tab"),
    ("theme.custom_title", "Custom Themes"),
    ("theme.customize", "Customize Themes…"),
    ("theme.slot.accent", "Accent"),
    ("theme.slot.canvas", "Canvas"),
    ("theme.slot.control", "Control"),
    ("theme.slot.danger", "Danger"),
    ("theme.slot.divider", "Divider"),
    ("theme.slot.info", "Info"),
    ("theme.slot.layer", "Surface / Card"),
    ("theme.slot.layer_elevated", "Elevated Surface"),
    ("theme.slot.sidebar", "Sidebar"),
    ("theme.slot.stroke", "Border"),
    ("theme.slot.success", "Success"),
    ("theme.slot.text", "Text"),
    ("theme.slot.text_muted", "Muted Text"),
    ("theme.slot.toolbar", "Toolbar"),
    ("theme.slot.warning", "Warning"),
    ("theme.slot.window", "Window"),
    ("theme.studio.advanced_colors", "Advanced Colors"),
    ("theme.studio.auto", "Auto"),
    ("theme.studio.contrast_low", "Low contrast {ratio}:1 (< 4.5:1)"),
    ("theme.studio.contrast_ok", "Contrast {ratio}:1 (AA pass)"),
    ("theme.studio.copy_json", "Copy JSON"),
    ("theme.studio.copy_suffix", "{name} Copy"),
    ("theme.studio.core_colors", "Core Colors"),
    ("theme.studio.dark_mode", "Dark Theme Polarity"),
    ("theme.studio.default_name", "Custom {name}"),
    ("theme.studio.delete", "Delete"),
    ("theme.studio.duplicate", "Duplicate"),
    ("theme.studio.empty", "Create a custom theme from any preset or import a JSON theme file."),
    ("theme.studio.export_file", "Export JSON…"),
    ("theme.studio.import_file", "Import JSON…"),
    ("theme.studio.new_from", "New from Preset"),
    ("theme.studio.paste_json", "Paste JSON"),
    ("theme.studio.rename", "Theme Name"),
    ("theme.studio.reset", "Reset"),
    ("theme.studio.status.clipboard_error", "Clipboard access failed."),
    ("theme.studio.status.copied", "Theme JSON copied to clipboard."),
    ("theme.studio.status.deleted", "Custom theme deleted."),
    ("theme.studio.status.export_error", "Could not save theme file."),
    ("theme.studio.status.exported", "Theme exported to file."),
    ("theme.studio.status.import_error", "Could not import theme JSON."),
    ("theme.studio.status.imported", "Imported theme '{name}'."),
    ("theme.studio.status.invalid_hex", "Enter a valid hex color (e.g. #f69423)."),
    ("theme.studio.status.limit", "Maximum of 24 custom themes reached."),
    ("theme.studio.status.pasted", "Theme imported from clipboard."),
    ("theme.studio.status.reset", "Theme reset to base preset."),
    ("theme.studio.title", "Theme Studio"),
    ("toolbar.book", "Book View"),
    ("toolbar.command_palette", "Command Palette (Ctrl+K)"),
    ("toolbar.crop", "Crop Pages"),
    ("toolbar.dock_bottom", "Move toolbar to bottom"),
    ("toolbar.dock_top", "Move toolbar to top"),
    ("toolbar.draw", "Draw"),
    ("toolbar.fit", "Fit"),
    ("toolbar.more", "More"),
    ("toolbar.organizer", "Visual Organizer"),
    ("toolbar.pan", "Pan"),
    ("toolbar.rotate", "Rotate (Ctrl+R)"),
    ("toolbar.search", "Find (Ctrl+F)"),
    ("toolbar.sign", "Sign"),
    ("toolbar.text", "Text"),
    ("toolbar.theme", "Theme"),
    ("toolbar.typewriter", "Typewriter / Text"),
    ("tools.btn.add_files", "Add Files…"),
    ("tools.btn.cancel", "Cancel"),
    ("tools.btn.clear", "Clear All"),
    ("tools.btn.execute", "Process"),
    ("tools.btn.move_down", "Move Down"),
    ("tools.btn.move_up", "Move Up"),
    ("tools.btn.remove", "Remove"),
    ("tools.btn.save", "Save Result…"),
    ("tools.compress", "Compress PDF"),
    ("tools.compress.after", "After"),
    ("tools.compress.before", "Before"),
    ("tools.compress.btn_run", "Compress & Save…"),
    ("tools.compress.desc", "Shrink raster images while keeping vector text and drawings 100% lossless."),
    ("tools.compress.mode", "Compression Mode"),
    ("tools.compress.mode.balanced", "Balanced (150 DPI)"),
    ("tools.compress.mode.balanced_detail", "150 DPI · 75% JPEG · Optimal balance of clarity and size"),
    ("tools.compress.mode.light", "Light (220 DPI)"),
    ("tools.compress.mode.light_detail", "220 DPI · 85% JPEG · High-resolution archival quality"),
    ("tools.compress.mode.maximum", "Maximum (110 DPI)"),
    ("tools.compress.mode.maximum_detail", "110 DPI · 60% JPEG · Smallest footprint for sharing"),
    ("tools.compress.open_output", "Open Compressed PDF"),
    ("tools.compress.result_title", "Compression Complete"),
    ("tools.compress.result_unchanged", "Already Optimal Size"),
    ("tools.compress.saved", "Saved"),
    ("tools.compress.vector_note", "Text, fonts, and vector paths remain 100% lossless. Transparent images are untouched."),
    ("tools.convert", "Convert PDF"),
    ("tools.convert.all_pages", "All pages"),
    ("tools.convert.btn_all", "Convert All Pages"),
    ("tools.convert.custom_range", "Custom pages"),
    ("tools.convert.desc", "Export pages or text in a format that suits your workflow."),
    ("tools.crop", "Crop Pages"),
    ("tools.crop.bottom", "Bottom"),
    ("tools.crop.canvas_hint", "Drag edges or corners"),
    ("tools.crop.desc", "Crop margins or custom areas from pages."),
    ("tools.crop.left", "Left"),
    ("tools.crop.placeholder", "Empty = all (e.g. 1-3)"),
    ("tools.crop.preset", "Margin Preset"),
    ("tools.crop.preset.custom", "Custom"),
    ("tools.crop.preset.narrow", "Narrow 18pt"),
    ("tools.crop.preset.normal", "Normal 36pt"),
    ("tools.crop.preset.wide", "Wide 54pt"),
    ("tools.crop.preview", "Live Crop Preview"),
    ("tools.crop.preview_next", "Next Page"),
    ("tools.crop.preview_prev", "Previous Page"),
    ("tools.crop.right", "Right"),
    ("tools.crop.top", "Top"),
    ("tools.crop.unit_pt", "pt"),
    ("tools.crop.unit_px", "px"),
    ("tools.delete_pages", "Delete Pages"),
    ("tools.delete_pages.desc", "Remove selected pages and create a new PDF document."),
    ("tools.drop.compress", "Drop a PDF to compress"),
    ("tools.drop.convert", "Drop a PDF to convert"),
    ("tools.drop.crop", "Drop a PDF to crop pages"),
    ("tools.drop.delete", "Drop a PDF to delete pages"),
    ("tools.drop.merge", "Drop PDFs to add to the merge"),
    ("tools.drop.reorder", "Drop a PDF to reorder pages"),
    ("tools.drop.rotate", "Drop a PDF to rotate pages"),
    ("tools.drop.split", "Drop a PDF to split"),
    ("tools.error.busy", "A PDF tool is already running."),
    ("tools.error.drop_pdf", "Drop one or more PDF files."),
    ("tools.error.format", "Choose a conversion format."),
    ("tools.error.invalid_range", "Invalid page range entered."),
    ("tools.error.no_files", "Please select at least one PDF file."),
    ("tools.error.no_pages", "Please specify pages to process."),
    ("tools.error.resolution", "Choose 150 or 300 DPI."),
    ("tools.error.single_source", "Choose one PDF source for this tool."),
    ("tools.error.source", "Choose a PDF source first."),
    ("tools.format", "Format"),
    ("tools.jpeg_quality", "JPEG quality"),
    ("tools.label.pages", "Pages (e.g. 1-3, 5, 8-10):"),
    ("tools.label.rotation", "Rotation:"),
    ("tools.label.split_mode", "Split Mode:"),
    ("tools.log.background", "Run in Background"),
    ("tools.log.cancelled", "Operation cancelled."),
    ("tools.log.clear", "Clear"),
    ("tools.log.completed", "Operation completed."),
    ("tools.log.empty", "No activity yet."),
    ("tools.log.failed", "Operation failed."),
    ("tools.log.stage.encoding", "Writing output"),
    ("tools.log.stage.finalizing", "Finalizing"),
    ("tools.log.stage.preparing", "Preparing"),
    ("tools.log.stage.processing", "Processing pages"),
    ("tools.log.stage.reading", "Reading source"),
    ("tools.log.started", "Operation started."),
    ("tools.log.title", "Operation Log"),
    ("tools.merge", "Merge PDFs"),
    ("tools.merge.desc", "Combine multiple PDF documents into a single file."),
    ("tools.merge.drag_hint", "First page • drag or ↑ / ↓ to reorder"),
    ("tools.merge.dragged_hint", "Release on a card to move"),
    ("tools.organizer", "Visual Organizer"),
    ("tools.organizer.desc", "Reorder, rotate, or delete pages visually."),
    ("tools.pages.clear_selection", "Clear"),
    ("tools.pages.empty_hint", "empty for all pages"),
    ("tools.pages.select_all", "Select All"),
    ("tools.pages.unit", "pages"),
    ("tools.password.incorrect", "The password is incorrect. Try again."),
    ("tools.password.required", "This PDF is password protected."),
    ("tools.prompt.open_result", "Open in New Tab"),
    ("tools.range.delete_placeholder", "2, 4-6, 10"),
    ("tools.range.rotate_placeholder", "All pages or e.g. 1, 3-5"),
    ("tools.range.split_placeholder", "1-3, 5, 8-10"),
    ("tools.reorder", "Reorder Pages"),
    ("tools.reorder.hint", "Drag page cards or use Move Earlier / Later to reorder."),
    ("tools.reorder.move_earlier", "Move Earlier"),
    ("tools.reorder.move_later", "Move Later"),
    ("tools.reorder.reset", "Reset"),
    ("tools.reorder.sequence_label", "Page Order:"),
    ("tools.resolution", "Resolution"),
    ("tools.rotate", "Rotate Pages"),
    ("tools.rotate.desc", "Rotate pages by 90°, 180°, or 270° and save the result."),
    ("tools.rotation.180", "180°"),
    ("tools.rotation.180_short", "180°"),
    ("tools.rotation.270", "90° Counter-Clockwise"),
    ("tools.rotation.270_short", "90° CCW"),
    ("tools.rotation.90", "90° Clockwise"),
    ("tools.rotation.90_short", "90° CW"),
    ("tools.split", "Split / Extract Pages"),
    ("tools.split.desc", "Extract specific page ranges or split every page into separate files."),
    ("tools.split_mode.extract", "Extract page range to single file"),
    ("tools.split_mode.extract_short", "Extract Range"),
    ("tools.split_mode.separate", "Split every page into separate files"),
    ("tools.split_mode.separate_short", "Split All Pages"),
    ("tools.status.failed", "Operation failed."),
    ("tools.status.success", "Operation completed successfully."),
    ("tools.status.working", "Processing PDF operation…"),
    ("tools.title", "PDF Tools"),
    ("tools.toast.cancel", "Cancel"),
    ("tools.toast.open_result", "Open"),
    ("tools.toast.running_title", "Running PDF tool"),
    ("tools.tooltip", "PDF Operations and Tools"),
    ("tour.btn.done", "Done"),
    ("tour.btn.next", "Next"),
    ("tour.btn.prev", "Back"),
    ("tour.btn.replay", "Start Onboarding Tour"),
    ("tour.btn.skip", "Skip Tour"),
    ("tour.step.1.desc", "Switch between open PDFs, rearrange tabs, or open a new tab anytime from the title bar."),
    ("tour.step.1.title", "Document Tabs"),
    ("tour.step.2.desc", "Open PDF files from disk and toggle the sidebar to browse page thumbnails, bookmarks, or outlines."),
    ("tour.step.2.title", "Open & Page Sidebar"),
    ("tour.step.3.desc", "Jump to any page number, adjust zoom, or switch between Single, Spread, Book, and Fullscreen views."),
    ("tour.step.3.title", "Navigation & Zoom"),
    ("tour.step.4.desc", "Annotate pages with freehand ink or notes, pan comfortably by dragging, or insert your signature."),
    ("tour.step.4.title", "Draw, Pan & Sign"),
    ("tour.step.5.desc", "Open the print preview with Ctrl+P to select page ranges, layout options, and your printer."),
    ("tour.step.5.title", "Fast Printing"),
    ("tour.step.6.desc", "Merge, split, rotate, watermark, encrypt, compress, or visually crop PDF pages right on your device."),
    ("tour.step.6.title", "Offline PDF Tools"),
    ("tour.step.7.desc", "Customize theme, language, and preferences here, or replay this onboarding tour whenever you want."),
    ("tour.step.7.title", "Settings & Tour Replay"),
    ("updates", "Updates"),
    ("updates.action.download", "Download update"),
    ("updates.action.install", "Install update"),
    ("updates.action.release", "View release"),
    ("updates.check_now", "Check now"),
    ("updates.consent.body", "Allow BarePDF to check GitHub for updates? If enabled, it checks at most once every 24 hours. You can change this later in Settings."),
    ("updates.consent.title", "BarePDF updates"),
    ("updates.disabled", "Disabled"),
    ("updates.enabled", "Enabled"),
    ("updates.status.available", "A new BarePDF version is available."),
    ("updates.status.checking", "Checking for updates..."),
    ("updates.status.current", "BarePDF is up to date."),
    ("updates.status.downloading", "Downloading and verifying the update..."),
    ("updates.status.error", "The update could not be completed."),
    ("updates.status.installing", "Starting the installer..."),
    ("updates.status.ready", "Ready to check for updates."),
    ("updates.status.verified", "Update verified and ready to install."),
    ("view.mode", "View"),
    ("view.mode.book", "Book View"),
    ("view.mode.continuous", "Continuous"),
    ("view.mode.single", "Single Page"),
    ("view.mode.two_page", "Two Pages"),
    ("window.close", "Close"),
    ("window.maximize", "Maximize"),
    ("window.minimize", "Minimize"),
    ("window.restore", "Restore"),
    ("zoom.actual_size", "Actual Size"),
    ("zoom.fit_page", "Fit Page"),
    ("zoom.fit_width", "Fit Width"),
    ("zoom.in", "Zoom In"),
    ("zoom.label", "Zoom"),
    ("zoom.out", "Zoom Out"),
];

const TURKISH_TRANSLATIONS: &[(&str, &str)] = &[
    ("action.dismiss", "Kapat"),
    ("action.retry", "Tekrar dene"),
    ("annotation.typewriter", "Metin Ekle"),
    ("app.title", "BarePDF"),
    ("bookmark.add", "Yer imi ekle"),
    ("bookmark.added", "Yer imi eklendi"),
    ("bookmark.placeholder", "Yer imi notu (isteğe bağlı)…"),
    ("bookmark.remove", "Yer imini kaldır"),
    ("bookmark.removed", "Yer imi kaldırıldı"),
    ("capsule.dock_align", "Konumu Değiştir"),
    ("command_palette_invert_colors_desc", "Yüksek kontrastlı ters çevrilmiş okuma modu"),
    ("command_palette_invert_colors_title", "Sayfa Renklerini Ters Çevir (Ctrl+I)"),
    ("context.copy", "Kopyala"),
    ("context.find", "Belgede Bul"),
    ("context.fit_page", "Sayfaya Sığdır"),
    ("context.highlight", "Vurgula"),
    ("context.rotate_cw", "Saat Yönünde Döndür"),
    ("context.select_all", "Tümünü Seç"),
    ("document.reloaded", "Belge güncellendi"),
    ("draw.clear", "Temizle"),
    ("draw.discard", "Vazgeç"),
    ("draw.eraser", "Silgi"),
    ("draw.pen", "Kalem"),
    ("draw.redo", "Yinele"),
    ("draw.save", "Kaydet"),
    ("draw.save_as", "Farklı Kaydet…"),
    ("draw.text", "Metin Ekle"),
    ("draw.typewriter", "Metin Ekle"),
    ("draw.undo", "Geri Al"),
    ("empty.desc", "Okumaya başlamak için 'PDF Aç' seçeneğine tıklayın veya bir PDF dosyasını buraya sürükleyin."),
    ("empty.title", "Yüklü Belge Yok"),
    ("fullscreen", "Tam Ekran"),
    ("hud.cmd.fit_page.subtitle", "Belge sayfasını pencereye sığacak şekilde ölçekle"),
    ("hud.cmd.fit_page.title", "Yakınlaştırma: Tam Sayfa Sığdır"),
    ("hud.cmd.fit_width.subtitle", "Belge sayfasını pencere genişliğine ölçekle"),
    ("hud.cmd.fit_width.title", "Yakınlaştırma: Genişliğe Sığdır"),
    ("hud.cmd.invert_colors.subtitle", "Yüksek kontrastlı ters çevrilmiş okuma modu"),
    ("hud.cmd.invert_colors.title", "Sayfa Renklerini Ters Çevir (Ctrl+I)"),
    ("hud.cmd.print.subtitle", "Yazdırma önizlemesini aç"),
    ("hud.cmd.print.title", "Belgeyi Yazdır (Ctrl+P)"),
    ("hud.cmd.theme_dark.subtitle", "Düşük parlamalı nötr koyu arayüz"),
    ("hud.cmd.theme_dark.title", "Tema: Koyu"),
    ("hud.cmd.theme_light.subtitle", "Aydınlık ve net çalışma yüzeyi"),
    ("hud.cmd.theme_light.title", "Tema: Açık"),
    ("hud.cmd.theme_midnight.subtitle", "Derin lacivert gece çalışma arayüzü"),
    ("hud.cmd.theme_midnight.title", "Tema: Gece Mavisi"),
    ("hud.cmd.theme_sepia.subtitle", "Sıcak kağıt tonlu okuma arayüzü"),
    ("hud.cmd.theme_sepia.title", "Tema: Sepya"),
    ("hud.cmd.theme_system.subtitle", "İşletim sistemi görünümünü izle"),
    ("hud.cmd.theme_system.title", "Tema: Sistem"),
    ("hud.cmd.tint_amber.subtitle", "Derin siyah üzerinde sıcak kehribar tonu"),
    ("hud.cmd.tint_amber.title", "Kağıt Tonu: OLED Kehribar"),
    ("hud.cmd.tint_night.subtitle", "Ters çevrilmiş yüksek kontrastlı gece okuması"),
    ("hud.cmd.tint_night.title", "Kağıt Tonu: Gece Ters"),
    ("hud.cmd.tint_normal.subtitle", "Standart PDF renkleri"),
    ("hud.cmd.tint_normal.title", "Kağıt Tonu: Orijinal"),
    ("hud.cmd.tint_sepia.subtitle", "Kitap okuma için göz dostu mod"),
    ("hud.cmd.tint_sepia.title", "Kağıt Tonu: Sıcak Sepya"),
    ("hud.cmd.view_book.subtitle", "İlk sayfa kapak olacak şekilde iki sayfa"),
    ("hud.cmd.view_book.title", "Görünüm Modu: Kitap Görünümü"),
    ("hud.cmd.view_continuous.subtitle", "Sayfaları dikey olarak kaydır"),
    ("hud.cmd.view_continuous.title", "Görünüm Modu: Sürekli"),
    ("hud.cmd.view_single.subtitle", "Her seferinde tek sayfa göster"),
    ("hud.cmd.view_single.title", "Görünüm Modu: Tek Sayfa"),
    ("hud.cmd.view_two_page.subtitle", "Yan yana iki sayfa görünümü"),
    ("hud.cmd.view_two_page.title", "Görünüm Modu: Çift Sayfa"),
    ("hud.cmd.zen.subtitle", "Dikkat dağıtıcılar olmadan odaklanın"),
    ("hud.cmd.zen.title", "Tam Ekranı Aç/Kapat (F11)"),
    ("language.english", "İngilizce"),
    ("language.spanish", "Español"),
    ("language.turkish", "Türkçe"),
    ("open.file", "PDF Aç"),
    ("open.file.tooltip", "PDF Belgesi Aç (Ctrl+O)"),
    ("outline.empty", "Bu belgede içindekiler bulunmuyor."),
    ("page.next", "Sonraki sayfa"),
    ("page.previous", "Önceki sayfa"),
    ("page.thumbnail", "Sayfa"),
    ("paper_tint.amber", "Kehribar"),
    ("paper_tint.label", "Kağıt Tonu"),
    ("paper_tint.night", "Gece"),
    ("paper_tint.normal", "Orijinal"),
    ("paper_tint.sepia", "Sepya"),
    ("password.cancel", "İptal"),
    ("password.desc", "Bu belge şifrelenmiş. Açmak için parolayı girin:"),
    ("password.error.too_long", "Parola çok uzun."),
    ("password.placeholder", "Parola"),
    ("password.title", "Parola Gerekli"),
    ("password.unlock", "Kilidi Aç"),
    ("paste.note_prefilled", "Pano metni not alanına aktarıldı"),
    ("presentation", "Sunum"),
    ("presentation.exit", "Sunumdan Çık (Esc)"),
    ("print.action", "Yazdır"),
    ("print.busy", "Başka bir yazdırma işi zaten etkin."),
    ("print.cancel", "İptal"),
    ("print.default_document", "BarePDF belgesi"),
    ("print.dialog_failed", "Yazdırma iletişim kutusu açılamadı."),
    ("print.dialog_unavailable", "Windows yazdırma iletişim kutusu kullanılamıyor."),
    ("print.open_document", "Yazdırmadan önce bir PDF açın."),
    ("print.preview.all_pages", "Tümü"),
    ("print.preview.cancel_tooltip", "Yazdırma önizlemesini iptal et"),
    ("print.preview.continue", "Devam Et"),
    ("print.preview.copies", "Kopya Sayısı"),
    ("print.preview.current_page", "Geçerli"),
    ("print.preview.custom_range", "Özel"),
    ("print.preview.duplex", "Çift Taraflı Yazdırma"),
    ("print.preview.duplex.long", "Uzun Kenar"),
    ("print.preview.duplex.off", "Tek Taraflı"),
    ("print.preview.duplex.short", "Kısa Kenar"),
    ("print.preview.empty", "Sayfa önizlemesi"),
    ("print.preview.more_settings", "Daha Fazla Ayar"),
    ("print.preview.n_up", "Sayfa Başına Sayfa"),
    ("print.preview.orientation", "Yönlendirme"),
    ("print.preview.orientation.auto", "Otomatik"),
    ("print.preview.orientation.landscape", "Yatay"),
    ("print.preview.orientation.portrait", "Dikey"),
    ("print.preview.page", "Sayfa"),
    ("print.preview.page_range", "Sayfa aralığı"),
    ("print.preview.paper_size", "Kağıt Boyutu"),
    ("print.preview.printer", "Yazıcı Seçimi"),
    ("print.preview.range_accessible", "Yazdırılacak sayfa aralığı"),
    ("print.preview.range_placeholder", "Tüm sayfalar veya 1-3"),
    ("print.preview.scale", "Ölçekleme"),
    ("print.preview.scale.custom", "Özel"),
    ("print.preview.scale.default", "%100"),
    ("print.preview.scale.fit", "Sığdır"),
    ("print.preview.select_printer", "Yazıcı seçiniz"),
    ("print.preview.title", "Yazdırma önizlemesi"),
    ("print.queue_failed", "Yazdırma işi kuyruğa eklenemedi."),
    ("print.start_failed", "Yazdırma başlatılamadı."),
    ("print.status.cancelled", "Yazdırma iptal edildi."),
    ("print.status.cancelling", "Yazdırma işi iptal ediliyor…"),
    ("print.status.complete", "Yazdırma tamamlandı."),
    ("print.status.failed", "Yazdırma başarısız oldu."),
    ("print.status.preparing", "Yazdırma işi hazırlanıyor…"),
    ("print.status.progress", "Sayfa yazdırılıyor"),
    ("print.unavailable", "Yazdırma kullanılamıyor."),
    ("recent.title", "Son dosyalar"),
    ("search.counter", "{current} / {total}"),
    ("search.match_case", "Büyük/Küçük Harf Duyarlı"),
    ("search.no_matches", "Eşleşme bulunamadı"),
    ("search.placeholder", "Belgede ara..."),
    ("search.whole_word", "Tam Sözcük"),
    ("settings", "Ayarlar"),
    ("settings.about", "Hakkında"),
    ("settings.appearance", "Görünüm"),
    ("settings.close", "Kapat"),
    ("settings.developer", "Geliştirici"),
    ("settings.language", "Dil"),
    ("settings.manifesto", "Bildiri"),
    ("settings.manifesto.button", "Manifestoyu oku ↗"),
    ("settings.project_website", "Web Sitesi"),
    ("settings.reading_dir", "Okuma Yönü"),
    ("settings.reading_dir.ltr", "Soldan Sağa (LTR)"),
    ("settings.reading_dir.rtl", "Sağdan Sola (RTL)"),
    ("settings.theme", "Tema"),
    ("settings.theme.dark", "Koyu"),
    ("settings.theme.light", "Açık"),
    ("settings.theme.midnight", "Gece Mavisi"),
    ("settings.theme.sepia", "Sepya"),
    ("settings.theme.system", "Sistem"),
    ("settings.title", "Tercihler"),
    ("settings.view_mode", "Varsayılan Görünüm Mode"),
    ("settings_invert_colors", "Sayfa renklerini ters çevir"),
    ("sidebar.bookmarks", "Yer İmleri"),
    ("sidebar.outline", "İçindekiler"),
    ("sidebar.thumbnails", "Sayfalar"),
    ("sidebar.toggle", "Kenar Çubuğu"),
    ("sign.apply", "İmzayı Uygula"),
    ("sign.cancel", "İptal"),
    ("sign.clear", "Temizle"),
    ("sign.draw_tab", "İmza Çiz"),
    ("sign.image_tab", "Görsel Yükle"),
    ("sign.pick_image", "Görsel Seç (PNG/JPG)…"),
    ("sign.place", "Sayfaya Yerleştir"),
    ("sign.title", "İmza Ekle"),
    ("status.error", "Hata: {error}"),
    ("status.loading", "Yükleniyor"),
    ("status.opened", "{name} ({pages} sayfa)"),
    ("status.opening", "Belge açılıyor..."),
    ("status.ready", "Hazır"),
    ("status.reloaded", "Belge güncellendi"),
    ("status.saved", "Değişiklikler kaydedildi: {name}"),
    ("tab.new", "Yeni sekme"),
    ("theme.custom_title", "Özel Temalar"),
    ("theme.customize", "Temaları Özelleştir…"),
    ("theme.slot.accent", "Vurgu"),
    ("theme.slot.canvas", "Tuval"),
    ("theme.slot.control", "Denetim"),
    ("theme.slot.danger", "Tehlike"),
    ("theme.slot.divider", "Ayırıcı"),
    ("theme.slot.info", "Bilgi"),
    ("theme.slot.layer", "Yüzey / Kart"),
    ("theme.slot.layer_elevated", "Yükseltilmiş Yüzey"),
    ("theme.slot.sidebar", "Kenar Çubuğu"),
    ("theme.slot.stroke", "Kenarlık"),
    ("theme.slot.success", "Başarı"),
    ("theme.slot.text", "Metin"),
    ("theme.slot.text_muted", "Soluk Metin"),
    ("theme.slot.toolbar", "Araç Çubuğu"),
    ("theme.slot.warning", "Uyarı"),
    ("theme.slot.window", "Pencere"),
    ("theme.studio.advanced_colors", "Gelişmiş Renkler"),
    ("theme.studio.auto", "Otomatik"),
    ("theme.studio.contrast_low", "Düşük kontrast {ratio}:1 (< 4.5:1)"),
    ("theme.studio.contrast_ok", "Kontrast {ratio}:1 (AA uyumlu)"),
    ("theme.studio.copy_json", "JSON Kopyala"),
    ("theme.studio.copy_suffix", "{name} Kopya"),
    ("theme.studio.core_colors", "Ana Renkler"),
    ("theme.studio.dark_mode", "Koyu Tema Polaritesi"),
    ("theme.studio.default_name", "Özel {name}"),
    ("theme.studio.delete", "Sil"),
    ("theme.studio.duplicate", "Çoğalt"),
    ("theme.studio.empty", "Herhangi bir hazır temadan özel tema oluşturun veya bir JSON tema dosyası içe aktarın."),
    ("theme.studio.export_file", "JSON Dışa Aktar…"),
    ("theme.studio.import_file", "JSON İçe Aktar…"),
    ("theme.studio.new_from", "Şablondan Yeni"),
    ("theme.studio.paste_json", "JSON Yapıştır"),
    ("theme.studio.rename", "Tema Adı"),
    ("theme.studio.reset", "Sıfırla"),
    ("theme.studio.status.clipboard_error", "Pano erişimi başarısız oldu."),
    ("theme.studio.status.copied", "Tema JSON'ı panoya kopyalandı."),
    ("theme.studio.status.deleted", "Özel tema silindi."),
    ("theme.studio.status.export_error", "Tema dosyası kaydedilemedi."),
    ("theme.studio.status.exported", "Tema dosyaya aktarıldı."),
    ("theme.studio.status.import_error", "Tema JSON'ı içe aktarılamadı."),
    ("theme.studio.status.imported", "'{name}' teması içe aktarıldı."),
    ("theme.studio.status.invalid_hex", "Geçerli bir hex renk girin (örn. #f69423)."),
    ("theme.studio.status.limit", "En fazla 24 özel tema oluşturulabilir."),
    ("theme.studio.status.pasted", "Tema panodan içe aktarıldı."),
    ("theme.studio.status.reset", "Tema temel şablona sıfırlandı."),
    ("theme.studio.title", "Tema Stüdyosu"),
    ("toolbar.book", "Kitap Görünümü"),
    ("toolbar.command_palette", "Komut Paleti (Ctrl+K)"),
    ("toolbar.crop", "Sayfaları Kırp"),
    ("toolbar.dock_bottom", "Araç çubuğunu alta taşı"),
    ("toolbar.dock_top", "Araç çubuğunu üste taşı"),
    ("toolbar.draw", "Çizim"),
    ("toolbar.fit", "Sığdır"),
    ("toolbar.more", "Diğer"),
    ("toolbar.organizer", "Sayfa Düzenleyici"),
    ("toolbar.pan", "Kaydır"),
    ("toolbar.rotate", "Döndür (Ctrl+R)"),
    ("toolbar.search", "Bul (Ctrl+F)"),
    ("toolbar.sign", "İmzala"),
    ("toolbar.text", "Metin Ekle"),
    ("toolbar.theme", "Tema"),
    ("toolbar.typewriter", "Metin Ekle"),
    ("tools.btn.add_files", "Dosya Ekle…"),
    ("tools.btn.cancel", "İptal"),
    ("tools.btn.clear", "Tümünü Temizle"),
    ("tools.btn.execute", "İşlemi Uygula"),
    ("tools.btn.move_down", "Aşağı Taşı"),
    ("tools.btn.move_up", "Yukarı Taşı"),
    ("tools.btn.remove", "Kaldır"),
    ("tools.btn.save", "Sonucu Kaydet…"),
    ("tools.compress", "PDF Sıkıştır"),
    ("tools.compress.after", "Sonraki"),
    ("tools.compress.before", "Önceki"),
    ("tools.compress.btn_run", "Sıkıştır ve Kaydet…"),
    ("tools.compress.desc", "Metin ve vektör çizimleri %100 kayıpsız koruyarak raster görselleri küçültün."),
    ("tools.compress.mode", "Sıkıştırma Modu"),
    ("tools.compress.mode.balanced", "Dengeli (150 DPI)"),
    ("tools.compress.mode.balanced_detail", "150 DPI · %75 JPEG · Netlik ve boyut arasında önerilen denge"),
    ("tools.compress.mode.light", "Hafif (220 DPI)"),
    ("tools.compress.mode.light_detail", "220 DPI · %85 JPEG · Yüksek çözünürlüklü arşiv kalitesi"),
    ("tools.compress.mode.maximum", "Maksimum (110 DPI)"),
    ("tools.compress.mode.maximum_detail", "110 DPI · %60 JPEG · Paylaşım için en küçük dosya boyutu"),
    ("tools.compress.open_output", "Sıkıştırılan PDF'i Aç"),
    ("tools.compress.result_title", "Sıkıştırma Tamamlandı"),
    ("tools.compress.result_unchanged", "Dosya Zaten En İyi Boyutta"),
    ("tools.compress.saved", "Kazanç"),
    ("tools.compress.vector_note", "Metinler, fontlar ve vektör çizimler %100 kayıpsız korunur. Saydam görsellere dokunulmaz."),
    ("tools.convert", "PDF Dönüştür"),
    ("tools.convert.all_pages", "Tüm sayfalar"),
    ("tools.convert.btn_all", "Tüm Sayfaları Dönüştür"),
    ("tools.convert.custom_range", "Özel sayfalar"),
    ("tools.convert.desc", "Sayfaları veya metni iş akışınıza uygun bir biçimde dışa aktarın."),
    ("tools.crop", "Sayfaları Kırp"),
    ("tools.crop.bottom", "Alt"),
    ("tools.crop.canvas_hint", "Kenar veya köşeleri sürükleyin"),
    ("tools.crop.desc", "Sayfalardan kenar boşluklarını veya özel alanları kırpın."),
    ("tools.crop.left", "Sol"),
    ("tools.crop.placeholder", "Tümü için boş (örn. 1-3)"),
    ("tools.crop.preset", "Kenar Boşluğu Şablonu"),
    ("tools.crop.preset.custom", "Özel"),
    ("tools.crop.preset.narrow", "Dar 18pt"),
    ("tools.crop.preset.normal", "Normal 36pt"),
    ("tools.crop.preset.wide", "Geniş 54pt"),
    ("tools.crop.preview", "Canlı Kırpma Önizlemesi"),
    ("tools.crop.preview_next", "Sonraki Sayfa"),
    ("tools.crop.preview_prev", "Önceki Sayfa"),
    ("tools.crop.right", "Sağ"),
    ("tools.crop.top", "Üst"),
    ("tools.crop.unit_pt", "pt"),
    ("tools.crop.unit_px", "px"),
    ("tools.delete_pages", "Sayfa Sil"),
    ("tools.delete_pages.desc", "Seçilen sayfaları çıkarıp yeni bir PDF belgesi oluşturun."),
    ("tools.drop.compress", "Sıkıştırmak için bir PDF bırakın"),
    ("tools.drop.convert", "Dönüştürmek için bir PDF bırakın"),
    ("tools.drop.crop", "Sayfaları kırpmak için bir PDF bırakın"),
    ("tools.drop.delete", "Sayfaları silmek için bir PDF bırakın"),
    ("tools.drop.merge", "Birleştirmeye eklemek için PDF'leri bırakın"),
    ("tools.drop.reorder", "Sayfaları sıralamak için bir PDF bırakın"),
    ("tools.drop.rotate", "Sayfaları döndürmek için bir PDF bırakın"),
    ("tools.drop.split", "Bölmek için bir PDF bırakın"),
    ("tools.error.busy", "Bir PDF aracı zaten çalışıyor."),
    ("tools.error.drop_pdf", "Bir veya daha fazla PDF bırakın."),
    ("tools.error.format", "Bir dönüştürme biçimi seçin."),
    ("tools.error.invalid_range", "Geçersiz sayfa aralığı girildi."),
    ("tools.error.no_files", "Lütfen en az bir PDF dosyası seçin."),
    ("tools.error.no_pages", "Lütfen işlenecek sayfaları belirtin."),
    ("tools.error.resolution", "150 veya 300 DPI seçin."),
    ("tools.error.single_source", "Bu araç için tek bir PDF kaynağı seçin."),
    ("tools.error.source", "Önce bir PDF kaynağı seçin."),
    ("tools.format", "Biçim"),
    ("tools.jpeg_quality", "JPEG kalitesi"),
    ("tools.label.pages", "Sayfalar (örn. 1-3, 5, 8-10):"),
    ("tools.label.rotation", "Döndürme Açısı:"),
    ("tools.label.split_mode", "Bölme Modu:"),
    ("tools.log.background", "Arka Plana Al"),
    ("tools.log.cancelled", "İşlem iptal edildi."),
    ("tools.log.clear", "Temizle"),
    ("tools.log.completed", "İşlem tamamlandı."),
    ("tools.log.empty", "Henüz işlem kaydı yok."),
    ("tools.log.failed", "İşlem başarısız oldu."),
    ("tools.log.stage.encoding", "Çıktı yazılıyor"),
    ("tools.log.stage.finalizing", "Tamamlanıyor"),
    ("tools.log.stage.preparing", "Hazırlanıyor"),
    ("tools.log.stage.processing", "Sayfalar işleniyor"),
    ("tools.log.stage.reading", "Kaynak okunuyor"),
    ("tools.log.started", "İşlem başlatıldı."),
    ("tools.log.title", "İşlem Günlüğü"),
    ("tools.merge", "PDF Birleştir"),
    ("tools.merge.desc", "Birden fazla PDF belgesini tek bir dosyada birleştirin."),
    ("tools.merge.drag_hint", "İlk sayfa • sürükleyip bırakarak yeniden sıralayın"),
    ("tools.merge.dragged_hint", "Taşımak için bir kartın üzerine bırakın"),
    ("tools.organizer", "Sayfa Düzenleyici"),
    ("tools.organizer.desc", "Sayfaları görsel olarak yeniden sıralayın, döndürün veya silin."),
    ("tools.pages.clear_selection", "Temizle"),
    ("tools.pages.empty_hint", "tüm sayfalar için boş bırakın"),
    ("tools.pages.select_all", "Tümünü Seç"),
    ("tools.pages.unit", "sayfa"),
    ("tools.password.incorrect", "Parola yanlış. Tekrar deneyin."),
    ("tools.password.required", "Bu PDF parola korumalı."),
    ("tools.prompt.open_result", "Yeni Sekmede Aç"),
    ("tools.range.delete_placeholder", "2, 4-6, 10"),
    ("tools.range.rotate_placeholder", "Tüm sayfalar veya örn. 1, 3-5"),
    ("tools.range.split_placeholder", "1-3, 5, 8-10"),
    ("tools.reorder", "Sayfa Düzenleyici"),
    ("tools.reorder.hint", "Kartları sürükleyin veya Öne Al / Arkaya Al butonlarıyla sıralayın."),
    ("tools.reorder.move_earlier", "Öne Al"),
    ("tools.reorder.move_later", "Arkaya Al"),
    ("tools.reorder.reset", "Sıfırla"),
    ("tools.reorder.sequence_label", "Sayfa Sırası:"),
    ("tools.resolution", "Çözünürlük"),
    ("tools.rotate", "Sayfa Döndür"),
    ("tools.rotate.desc", "Sayfaları 90°, 180° veya 270° döndürüp kaydedin."),
    ("tools.rotation.180", "180°"),
    ("tools.rotation.180_short", "180°"),
    ("tools.rotation.270", "90° Saatin Tersi Yönünde"),
    ("tools.rotation.270_short", "90° Sol"),
    ("tools.rotation.90", "90° Saat Yönünde"),
    ("tools.rotation.90_short", "90° Sağ"),
    ("tools.split", "Sayfa Ayıkla / Böl"),
    ("tools.split.desc", "Belirli sayfa aralıklarını ayıklayın veya tüm sayfaları ayrı dosyalara bölün."),
    ("tools.split_mode.extract", "Sayfa aralığını tek dosyaya çıkart"),
    ("tools.split_mode.extract_short", "Aralık Ayıkla"),
    ("tools.split_mode.separate", "Tüm sayfaları ayrı dosyalara böl"),
    ("tools.split_mode.separate_short", "Tüm Sayfaları Böl"),
    ("tools.status.failed", "İşlem başarısız oldu."),
    ("tools.status.success", "İşlem başarıyla tamamlandı."),
    ("tools.status.working", "PDF işlemi gerçekleştiriliyor…"),
    ("tools.title", "PDF Araçları"),
    ("tools.toast.cancel", "İptal Et"),
    ("tools.toast.open_result", "Aç"),
    ("tools.toast.running_title", "PDF aracı çalışıyor"),
    ("tools.tooltip", "PDF İşlemleri ve Araçları"),
    ("tour.btn.done", "Tamamla"),
    ("tour.btn.next", "İleri"),
    ("tour.btn.prev", "Geri"),
    ("tour.btn.replay", "Öğretim Turunu Başlat"),
    ("tour.btn.skip", "Turu Atla"),
    ("tour.step.1.desc", "Üst çubuktan açık PDF'ler arasında geçiş yapın, sekmeleri düzenleyin veya yeni sekme açın."),
    ("tour.step.1.title", "Belge Sekmeleri"),
    ("tour.step.2.desc", "Bilgisayarınızdan PDF açın ve sayfa küçük resimlerini, yer imlerini veya içindekileri görmek için kenar çubuğunu açın."),
    ("tour.step.2.title", "Dosya Açma ve Kenar Çubuğu"),
    ("tour.step.3.desc", "İstediğiniz sayfaya atlayın, yakınlaştırmayı ayarlayın veya Tek, Çift, Kitap ve Tam Ekran görünümleri arasında geçin."),
    ("tour.step.3.title", "Sayfa Gezintisi ve Yakınlaştırma"),
    ("tour.step.4.desc", "Sayfalara serbest çizim veya metin notu ekleyin, sürükleyerek gezinin ya da imzanızı yerleştirin."),
    ("tour.step.4.title", "Çizim, Kaydırma ve İmza"),
    ("tour.step.5.desc", "Sayfa aralığı, düzen ve yazıcı seçimi için Ctrl+P ile yazdırma önizlemesini açın."),
    ("tour.step.5.title", "Hızlı Yazdırma"),
    ("tour.step.6.desc", "PDF sayfalarını cihazınızda çevrimdışı olarak birleştirin, bölün, döndürün, filigran ekleyin, şifreleyin, sıkıştırın veya görsel olarak kırpın."),
    ("tour.step.6.title", "Çevrimdışı PDF Araçları"),
    ("tour.step.7.desc", "Tema, dil ve tercihlerinizi buradan özelleştirin ya da istediğiniz zaman bu öğretim turunu yeniden başlatın."),
    ("tour.step.7.title", "Ayarlar ve Turu Tekrarla"),
    ("updates", "Güncellemeler"),
    ("updates.action.download", "Güncellemeyi indir"),
    ("updates.action.install", "Güncellemeyi kur"),
    ("updates.action.release", "Sürümü görüntüle"),
    ("updates.check_now", "Şimdi denetle"),
    ("updates.consent.body", "BarePDF'in GitHub üzerinden güncellemeleri denetlemesine izin verilsin mi? Etkinleştirilirse en fazla 24 saatte bir denetler. Bunu daha sonra Ayarlar'dan değiştirebilirsiniz."),
    ("updates.consent.title", "BarePDF güncellemeleri"),
    ("updates.disabled", "Kapalı"),
    ("updates.enabled", "Açık"),
    ("updates.status.available", "Yeni bir BarePDF sürümü mevcut."),
    ("updates.status.checking", "Güncellemeler denetleniyor..."),
    ("updates.status.current", "BarePDF güncel."),
    ("updates.status.downloading", "Güncelleme indiriliyor ve doğrulanıyor..."),
    ("updates.status.error", "Güncelleme tamamlanamadı."),
    ("updates.status.installing", "Kurulum başlatılıyor..."),
    ("updates.status.ready", "Güncelleme denetimine hazır."),
    ("updates.status.verified", "Güncelleme doğrulandı ve kuruluma hazır."),
    ("view.mode", "Görünüm"),
    ("view.mode.book", "Kitap Görünümü"),
    ("view.mode.continuous", "Sürekli"),
    ("view.mode.single", "Tek Sayfa"),
    ("view.mode.two_page", "Çift Sayfa"),
    ("window.close", "Kapat"),
    ("window.maximize", "Ekranı kapla"),
    ("window.minimize", "Simge durumuna küçült"),
    ("window.restore", "Aşağı geri getir"),
    ("zoom.actual_size", "Gerçek Boyut"),
    ("zoom.fit_page", "Sayfaya Sığdır"),
    ("zoom.fit_width", "Genişliğe Sığdır"),
    ("zoom.in", "Yakınlaştır"),
    ("zoom.label", "Yakınlaştırma"),
    ("zoom.out", "Uzaklaştır"),
];

const SPANISH_TRANSLATIONS: &[(&str, &str)] = &[
    ("action.dismiss", "Descartar"),
    ("action.retry", "Reintentar"),
    ("annotation.typewriter", "Máquina de escribir / Texto"),
    ("app.title", "BarePDF"),
    ("bookmark.add", "Añadir marcador"),
    ("bookmark.added", "Marcador añadido"),
    ("bookmark.placeholder", "Nota del marcador (opcional)…"),
    ("bookmark.remove", "Quitar marcador"),
    ("bookmark.removed", "Marcador eliminado"),
    ("capsule.dock_align", "Cambiar de lado"),
    ("command_palette_invert_colors_desc", "Modo de lectura invertido de alto contraste"),
    ("command_palette_invert_colors_title", "Alternar colores invertidos de página (Ctrl+I)"),
    ("context.copy", "Copiar"),
    ("context.find", "Buscar en el documento"),
    ("context.fit_page", "Ajustar página"),
    ("context.highlight", "Resaltar"),
    ("context.rotate_cw", "Girar a la derecha"),
    ("context.select_all", "Seleccionar todo"),
    ("document.reloaded", "Documento recargado"),
    ("draw.clear", "Limpiar"),
    ("draw.discard", "Descartar"),
    ("draw.eraser", "Borrador"),
    ("draw.pen", "Lápiz"),
    ("draw.redo", "Rehacer"),
    ("draw.save", "Guardar"),
    ("draw.save_as", "Guardar como…"),
    ("draw.text", "Máquina de escribir / Texto"),
    ("draw.typewriter", "Máquina de escribir / Texto"),
    ("draw.undo", "Deshacer"),
    ("empty.desc", "Haz clic en «Abrir PDF» o arrastra un archivo PDF aquí para empezar a leer."),
    ("empty.title", "No hay ningún documento cargado"),
    ("fullscreen", "Pantalla completa"),
    ("hud.cmd.fit_page.subtitle", "Ajustar la página del documento a la ventana"),
    ("hud.cmd.fit_page.title", "Zoom: Ajustar página completa"),
    ("hud.cmd.fit_width.subtitle", "Ajustar la página del documento al ancho de la ventana"),
    ("hud.cmd.fit_width.title", "Zoom: Ajustar al ancho"),
    ("hud.cmd.invert_colors.subtitle", "Modo de lectura invertido de alto contraste"),
    ("hud.cmd.invert_colors.title", "Alternar colores invertidos de página (Ctrl+I)"),
    ("hud.cmd.print.subtitle", "Abrir vista previa de impresión"),
    ("hud.cmd.print.title", "Imprimir documento (Ctrl+P)"),
    ("hud.cmd.theme_dark.subtitle", "Espacio de trabajo oscuro neutro de bajo brillo"),
    ("hud.cmd.theme_dark.title", "Tema: Oscuro"),
    ("hud.cmd.theme_light.subtitle", "Espacio de trabajo claro para lectura diurna"),
    ("hud.cmd.theme_light.title", "Tema: Claro"),
    ("hud.cmd.theme_midnight.subtitle", "Espacio de trabajo nocturno en azul pizarra profundo"),
    ("hud.cmd.theme_midnight.title", "Tema: Medianoche"),
    ("hud.cmd.theme_sepia.subtitle", "Espacio de trabajo con tono de papel cálido"),
    ("hud.cmd.theme_sepia.title", "Tema: Sepia"),
    ("hud.cmd.theme_system.subtitle", "Seguir la apariencia del sistema operativo"),
    ("hud.cmd.theme_system.title", "Tema: Sistema"),
    ("hud.cmd.tint_amber.subtitle", "Brillo ámbar cálido sobre negro profundo"),
    ("hud.cmd.tint_amber.title", "Tinte de papel: Ámbar OLED"),
    ("hud.cmd.tint_night.subtitle", "Lectura nocturna invertida de alto contraste"),
    ("hud.cmd.tint_night.title", "Tinte de papel: Oscuro invertido"),
    ("hud.cmd.tint_normal.subtitle", "Colores estándar del PDF"),
    ("hud.cmd.tint_normal.title", "Tinte de papel: Original"),
    ("hud.cmd.tint_sepia.subtitle", "Modo de descanso visual para leer libros"),
    ("hud.cmd.tint_sepia.title", "Tinte de papel: Sepia cálido"),
    ("hud.cmd.view_book.subtitle", "Dos páginas con la primera como portada"),
    ("hud.cmd.view_book.title", "Modo de vista: Vista de libro"),
    ("hud.cmd.view_continuous.subtitle", "Desplazar páginas verticalmente"),
    ("hud.cmd.view_continuous.title", "Modo de vista: Continuo"),
    ("hud.cmd.view_single.subtitle", "Mostrar una página a la vez"),
    ("hud.cmd.view_single.title", "Modo de vista: Una página"),
    ("hud.cmd.view_two_page.subtitle", "Vista de doble página lado a lado"),
    ("hud.cmd.view_two_page.title", "Modo de vista: Dos páginas"),
    ("hud.cmd.zen.subtitle", "Vista de concentración sin distracciones"),
    ("hud.cmd.zen.title", "Alternar pantalla completa (F11)"),
    ("language.english", "English"),
    ("language.spanish", "Español"),
    ("language.turkish", "Türkçe"),
    ("open.file", "Abrir PDF"),
    ("open.file.tooltip", "Abrir documento PDF (Ctrl+O)"),
    ("outline.empty", "Este documento no tiene índice."),
    ("page.next", "Página siguiente"),
    ("page.previous", "Página anterior"),
    ("page.thumbnail", "Página"),
    ("paper_tint.amber", "Ámbar"),
    ("paper_tint.label", "Tinte de papel"),
    ("paper_tint.night", "Noche"),
    ("paper_tint.normal", "Original"),
    ("paper_tint.sepia", "Sepia"),
    ("password.cancel", "Cancelar"),
    ("password.desc", "Este documento está cifrado. Introduce la contraseña para abrirlo:"),
    ("password.error.too_long", "La contraseña es demasiado larga."),
    ("password.placeholder", "Contraseña"),
    ("password.title", "Se requiere contraseña"),
    ("password.unlock", "Desbloquear"),
    ("paste.note_prefilled", "Texto del portapapeles insertado en la nota"),
    ("presentation", "Presentación"),
    ("presentation.exit", "Salir (Esc)"),
    ("print.action", "Imprimir"),
    ("print.busy", "Ya hay otro trabajo de impresión en curso."),
    ("print.cancel", "Cancelar"),
    ("print.default_document", "Documento de BarePDF"),
    ("print.dialog_failed", "No se pudo abrir el cuadro de diálogo de impresión."),
    ("print.dialog_unavailable", "El cuadro de diálogo de impresión de Windows no está disponible."),
    ("print.open_document", "Abre un PDF antes de imprimir."),
    ("print.preview.all_pages", "Todas"),
    ("print.preview.cancel_tooltip", "Cancelar vista previa de impresión"),
    ("print.preview.continue", "Continuar"),
    ("print.preview.copies", "Copias"),
    ("print.preview.current_page", "Actual"),
    ("print.preview.custom_range", "Personalizado"),
    ("print.preview.duplex", "Impresión a doble cara"),
    ("print.preview.duplex.long", "Voltear por el borde largo"),
    ("print.preview.duplex.off", "Una cara"),
    ("print.preview.duplex.short", "Voltear por el borde corto"),
    ("print.preview.empty", "Vista previa de página"),
    ("print.preview.more_settings", "Más ajustes"),
    ("print.preview.n_up", "Páginas por hoja"),
    ("print.preview.orientation", "Orientación"),
    ("print.preview.orientation.auto", "Automática"),
    ("print.preview.orientation.landscape", "Horizontal"),
    ("print.preview.orientation.portrait", "Vertical"),
    ("print.preview.page", "Página"),
    ("print.preview.page_range", "Intervalo de páginas"),
    ("print.preview.paper_size", "Tamaño de papel"),
    ("print.preview.printer", "Destino"),
    ("print.preview.range_accessible", "Intervalo de páginas a imprimir"),
    ("print.preview.range_placeholder", "Todas o 1-3"),
    ("print.preview.scale", "Escala"),
    ("print.preview.scale.custom", "Personalizada"),
    ("print.preview.scale.default", "100%"),
    ("print.preview.scale.fit", "Ajustar al área imprimible"),
    ("print.preview.select_printer", "Selecciona una impresora"),
    ("print.preview.title", "Vista previa de impresión"),
    ("print.queue_failed", "No se pudo poner en cola el trabajo de impresión."),
    ("print.start_failed", "No se pudo iniciar la impresión."),
    ("print.status.cancelled", "Impresión cancelada."),
    ("print.status.cancelling", "Cancelando trabajo de impresión…"),
    ("print.status.complete", "Impresión completada."),
    ("print.status.failed", "Error de impresión."),
    ("print.status.preparing", "Preparando trabajo de impresión…"),
    ("print.status.progress", "Imprimiendo página"),
    ("print.unavailable", "La impresión no está disponible."),
    ("recent.title", "Archivos recientes"),
    ("search.counter", "{current} / {total}"),
    ("search.match_case", "Mayús./minús."),
    ("search.no_matches", "No se encontraron coincidencias"),
    ("search.placeholder", "Buscar en el documento..."),
    ("search.whole_word", "Palabra completa"),
    ("settings", "Ajustes"),
    ("settings.about", "Acerca de"),
    ("settings.appearance", "Apariencia"),
    ("settings.close", "Cerrar"),
    ("settings.developer", "Desarrollador"),
    ("settings.language", "Idioma"),
    ("settings.manifesto", "Manifiesto"),
    ("settings.manifesto.button", "Leer el manifiesto ↗"),
    ("settings.project_website", "Sitio web"),
    ("settings.reading_dir", "Dirección de lectura"),
    ("settings.reading_dir.ltr", "Izquierda a derecha (LTR)"),
    ("settings.reading_dir.rtl", "Derecha a izquierda (RTL)"),
    ("settings.theme", "Tema"),
    ("settings.theme.dark", "Oscuro"),
    ("settings.theme.light", "Claro"),
    ("settings.theme.midnight", "Medianoche"),
    ("settings.theme.sepia", "Sepia"),
    ("settings.theme.system", "Sistema"),
    ("settings.title", "Preferencias"),
    ("settings.view_mode", "Modo de vista predeterminado"),
    ("settings_invert_colors", "Invertir colores de página"),
    ("sidebar.bookmarks", "Marcadores"),
    ("sidebar.outline", "Índice"),
    ("sidebar.thumbnails", "Miniaturas"),
    ("sidebar.toggle", "Barra lateral"),
    ("sign.apply", "Aplicar firma"),
    ("sign.cancel", "Cancelar"),
    ("sign.clear", "Limpiar"),
    ("sign.draw_tab", "Dibujar firma"),
    ("sign.image_tab", "Subir imagen"),
    ("sign.pick_image", "Elegir imagen (PNG/JPG)…"),
    ("sign.place", "Colocar en la página"),
    ("sign.title", "Añadir firma"),
    ("status.error", "Error: {error}"),
    ("status.loading", "Cargando"),
    ("status.opened", "{name} ({pages} páginas)"),
    ("status.opening", "Abriendo documento..."),
    ("status.ready", "Listo"),
    ("status.reloaded", "Documento recargado"),
    ("status.saved", "Cambios guardados en {name}"),
    ("tab.new", "Nueva pestaña"),
    ("theme.custom_title", "Temas personalizados"),
    ("theme.customize", "Personalizar temas…"),
    ("theme.slot.accent", "Acento"),
    ("theme.slot.canvas", "Lienzo"),
    ("theme.slot.control", "Control"),
    ("theme.slot.danger", "Peligro"),
    ("theme.slot.divider", "Separador"),
    ("theme.slot.info", "Información"),
    ("theme.slot.layer", "Superficie / Tarjeta"),
    ("theme.slot.layer_elevated", "Superficie elevada"),
    ("theme.slot.sidebar", "Barra lateral"),
    ("theme.slot.stroke", "Borde"),
    ("theme.slot.success", "Éxito"),
    ("theme.slot.text", "Texto"),
    ("theme.slot.text_muted", "Texto secundario"),
    ("theme.slot.toolbar", "Barra de herramientas"),
    ("theme.slot.warning", "Aviso"),
    ("theme.slot.window", "Ventana"),
    ("theme.studio.advanced_colors", "Colores avanzados"),
    ("theme.studio.auto", "Auto"),
    ("theme.studio.contrast_low", "Contraste bajo {ratio}:1 (< 4.5:1)"),
    ("theme.studio.contrast_ok", "Contraste {ratio}:1 (cumple AA)"),
    ("theme.studio.copy_json", "Copiar JSON"),
    ("theme.studio.copy_suffix", "Copia de {name}"),
    ("theme.studio.core_colors", "Colores principales"),
    ("theme.studio.dark_mode", "Polaridad de tema oscuro"),
    ("theme.studio.default_name", "{name} personalizado"),
    ("theme.studio.delete", "Eliminar"),
    ("theme.studio.duplicate", "Duplicar"),
    ("theme.studio.empty", "Crea un tema personalizado desde cualquier ajuste preestablecido o importa un archivo JSON."),
    ("theme.studio.export_file", "Exportar JSON…"),
    ("theme.studio.import_file", "Importar JSON…"),
    ("theme.studio.new_from", "Nuevo desde plantilla"),
    ("theme.studio.paste_json", "Pegar JSON"),
    ("theme.studio.rename", "Nombre del tema"),
    ("theme.studio.reset", "Restablecer"),
    ("theme.studio.status.clipboard_error", "Error al acceder al portapapeles."),
    ("theme.studio.status.copied", "JSON del tema copiado al portapapeles."),
    ("theme.studio.status.deleted", "Tema personalizado eliminado."),
    ("theme.studio.status.export_error", "No se pudo guardar el archivo del tema."),
    ("theme.studio.status.exported", "Tema exportado a archivo."),
    ("theme.studio.status.import_error", "No se pudo importar el JSON del tema."),
    ("theme.studio.status.imported", "Tema «{name}» importado."),
    ("theme.studio.status.invalid_hex", "Introduce un color hexadecimal válido (p. ej. #f69423)."),
    ("theme.studio.status.limit", "Se alcanzó el máximo de 24 temas personalizados."),
    ("theme.studio.status.pasted", "Tema importado desde el portapapeles."),
    ("theme.studio.status.reset", "Tema restablecido a la plantilla base."),
    ("theme.studio.title", "Estudio de temas"),
    ("toolbar.book", "Vista de libro"),
    ("toolbar.command_palette", "Paleta de comandos (Ctrl+K)"),
    ("toolbar.crop", "Recortar páginas"),
    ("toolbar.dock_bottom", "Mover barra abajo"),
    ("toolbar.dock_top", "Mover barra arriba"),
    ("toolbar.draw", "Dibujar"),
    ("toolbar.fit", "Ajustar"),
    ("toolbar.more", "Más"),
    ("toolbar.organizer", "Organizador visual"),
    ("toolbar.pan", "Mover"),
    ("toolbar.rotate", "Girar (Ctrl+R)"),
    ("toolbar.search", "Buscar (Ctrl+F)"),
    ("toolbar.sign", "Firmar"),
    ("toolbar.text", "Texto"),
    ("toolbar.theme", "Tema"),
    ("toolbar.typewriter", "Máquina de escribir / Texto"),
    ("tools.btn.add_files", "Añadir archivos…"),
    ("tools.btn.cancel", "Cancelar"),
    ("tools.btn.clear", "Limpiar todo"),
    ("tools.btn.execute", "Procesar"),
    ("tools.btn.move_down", "Bajar"),
    ("tools.btn.move_up", "Subir"),
    ("tools.btn.remove", "Quitar"),
    ("tools.btn.save", "Guardar resultado…"),
    ("tools.compress", "Comprimir PDF"),
    ("tools.compress.after", "Después"),
    ("tools.compress.before", "Antes"),
    ("tools.compress.btn_run", "Comprimir y guardar…"),
    ("tools.compress.desc", "Reduce las imágenes de mapa de bits manteniendo el texto y los vectores 100 % sin pérdidas."),
    ("tools.compress.mode", "Modo de compresión"),
    ("tools.compress.mode.balanced", "Equilibrado (150 DPI)"),
    ("tools.compress.mode.balanced_detail", "150 DPI · 75% JPEG · Equilibrio óptimo entre nitidez y tamaño"),
    ("tools.compress.mode.light", "Ligero (220 DPI)"),
    ("tools.compress.mode.light_detail", "220 DPI · 85% JPEG · Calidad de archivo de alta resolución"),
    ("tools.compress.mode.maximum", "Máximo (110 DPI)"),
    ("tools.compress.mode.maximum_detail", "110 DPI · 60% JPEG · Tamaño mínimo para compartir"),
    ("tools.compress.open_output", "Abrir PDF comprimido"),
    ("tools.compress.result_title", "Compresión completada"),
    ("tools.compress.result_unchanged", "Ya tiene el tamaño óptimo"),
    ("tools.compress.saved", "Ahorrado"),
    ("tools.compress.vector_note", "El texto, las fuentes y los trazos vectoriales permanecen 100 % sin pérdidas. Las imágenes transparentes no se alteran."),
    ("tools.convert", "Convertir PDF"),
    ("tools.convert.all_pages", "Todas las páginas"),
    ("tools.convert.btn_all", "Convertir todas las páginas"),
    ("tools.convert.custom_range", "Páginas personalizadas"),
    ("tools.convert.desc", "Exporta páginas o texto al formato que mejor se adapte a tu flujo de trabajo."),
    ("tools.crop", "Recortar páginas"),
    ("tools.crop.bottom", "Inferior"),
    ("tools.crop.canvas_hint", "Arrastra los bordes o esquinas"),
    ("tools.crop.desc", "Recorta márgenes o áreas personalizadas de las páginas."),
    ("tools.crop.left", "Izquierdo"),
    ("tools.crop.placeholder", "Vacío = todas (p. ej. 1-3)"),
    ("tools.crop.preset", "Ajuste de márgenes"),
    ("tools.crop.preset.custom", "Personalizado"),
    ("tools.crop.preset.narrow", "Estrecho 18 pt"),
    ("tools.crop.preset.normal", "Normal 36 pt"),
    ("tools.crop.preset.wide", "Ancho 54 pt"),
    ("tools.crop.preview", "Vista previa de recorte"),
    ("tools.crop.preview_next", "Página siguiente"),
    ("tools.crop.preview_prev", "Página anterior"),
    ("tools.crop.right", "Derecho"),
    ("tools.crop.top", "Superior"),
    ("tools.crop.unit_pt", "pt"),
    ("tools.crop.unit_px", "px"),
    ("tools.delete_pages", "Eliminar páginas"),
    ("tools.delete_pages.desc", "Elimina las páginas seleccionadas y crea un nuevo documento PDF."),
    ("tools.drop.compress", "Suelta un PDF para comprimir"),
    ("tools.drop.convert", "Suelta un PDF para convertir"),
    ("tools.drop.crop", "Suelta un PDF para recortar páginas"),
    ("tools.drop.delete", "Suelta un PDF para eliminar páginas"),
    ("tools.drop.merge", "Suelta PDFs para añadirlos a la combinación"),
    ("tools.drop.reorder", "Suelta un PDF para reordenar páginas"),
    ("tools.drop.rotate", "Suelta un PDF para girar páginas"),
    ("tools.drop.split", "Suelta un PDF para dividir"),
    ("tools.error.busy", "Ya hay una herramienta PDF en ejecución."),
    ("tools.error.drop_pdf", "Suelta uno o más archivos PDF."),
    ("tools.error.format", "Elige un formato de conversión."),
    ("tools.error.invalid_range", "El intervalo de páginas no es válido."),
    ("tools.error.no_files", "Selecciona al menos un archivo PDF."),
    ("tools.error.no_pages", "Indica las páginas que quieres procesar."),
    ("tools.error.resolution", "Elige 150 o 300 DPI."),
    ("tools.error.single_source", "Elige un único PDF de origen para esta herramienta."),
    ("tools.error.source", "Elige primero un PDF de origen."),
    ("tools.format", "Formato"),
    ("tools.jpeg_quality", "Calidad JPEG"),
    ("tools.label.pages", "Páginas (p. ej. 1-3, 5, 8-10):"),
    ("tools.label.rotation", "Rotación:"),
    ("tools.label.split_mode", "Modo de división:"),
    ("tools.log.background", "Ejecutar en segundo plano"),
    ("tools.log.cancelled", "Operación cancelada."),
    ("tools.log.clear", "Limpiar"),
    ("tools.log.completed", "Operación completada."),
    ("tools.log.empty", "Sin actividad todavía."),
    ("tools.log.failed", "La operación ha fallado."),
    ("tools.log.stage.encoding", "Escribiendo salida"),
    ("tools.log.stage.finalizing", "Finalizando"),
    ("tools.log.stage.preparing", "Preparando"),
    ("tools.log.stage.processing", "Procesando páginas"),
    ("tools.log.stage.reading", "Leyendo origen"),
    ("tools.log.started", "Operación iniciada."),
    ("tools.log.title", "Registro de operaciones"),
    ("tools.merge", "Combinar PDFs"),
    ("tools.merge.desc", "Une varios documentos PDF en un único archivo."),
    ("tools.merge.drag_hint", "Primera página • arrastra o usa ↑ / ↓ para reordenar"),
    ("tools.merge.dragged_hint", "Suelta sobre una tarjeta para mover"),
    ("tools.organizer", "Organizador visual"),
    ("tools.organizer.desc", "Reordena, gira o elimina páginas de forma visual."),
    ("tools.pages.clear_selection", "Limpiar"),
    ("tools.pages.empty_hint", "vacío para todas las páginas"),
    ("tools.pages.select_all", "Seleccionar todo"),
    ("tools.pages.unit", "páginas"),
    ("tools.password.incorrect", "La contraseña no es correcta. Inténtalo de nuevo."),
    ("tools.password.required", "Este PDF está protegido con contraseña."),
    ("tools.prompt.open_result", "Abrir en nueva pestaña"),
    ("tools.range.delete_placeholder", "2, 4-6, 10"),
    ("tools.range.rotate_placeholder", "Todas o p. ej. 1, 3-5"),
    ("tools.range.split_placeholder", "1-3, 5, 8-10"),
    ("tools.reorder", "Reordenar páginas"),
    ("tools.reorder.hint", "Arrastra las tarjetas o usa Mover antes / después para reordenar."),
    ("tools.reorder.move_earlier", "Mover antes"),
    ("tools.reorder.move_later", "Mover después"),
    ("tools.reorder.reset", "Restablecer"),
    ("tools.reorder.sequence_label", "Orden de páginas:"),
    ("tools.resolution", "Resolución"),
    ("tools.rotate", "Girar páginas"),
    ("tools.rotate.desc", "Gira las páginas 90°, 180° o 270° y guarda el resultado."),
    ("tools.rotation.180", "180°"),
    ("tools.rotation.180_short", "180°"),
    ("tools.rotation.270", "90° a la izquierda"),
    ("tools.rotation.270_short", "90° izq."),
    ("tools.rotation.90", "90° a la derecha"),
    ("tools.rotation.90_short", "90° der."),
    ("tools.split", "Dividir / Extraer páginas"),
    ("tools.split.desc", "Extrae intervalos específicos o divide cada página en archivos independientes."),
    ("tools.split_mode.extract", "Extraer intervalo de páginas a un único archivo"),
    ("tools.split_mode.extract_short", "Extraer intervalo"),
    ("tools.split_mode.separate", "Dividir cada página en archivos independientes"),
    ("tools.split_mode.separate_short", "Dividir todas"),
    ("tools.status.failed", "La operación ha fallado."),
    ("tools.status.success", "Operación completada correctamente."),
    ("tools.status.working", "Procesando operación PDF…"),
    ("tools.title", "Herramientas PDF"),
    ("tools.toast.cancel", "Cancelar"),
    ("tools.toast.open_result", "Abrir"),
    ("tools.toast.running_title", "Ejecutando herramienta PDF"),
    ("tools.tooltip", "Operaciones y herramientas PDF"),
    ("tour.btn.done", "Listo"),
    ("tour.btn.next", "Siguiente"),
    ("tour.btn.prev", "Atrás"),
    ("tour.btn.replay", "Iniciar visita guiada"),
    ("tour.btn.skip", "Omitir visita"),
    ("tour.step.1.desc", "Cambia entre PDFs abiertos, reordena pestañas o abre una nueva en cualquier momento desde la barra superior."),
    ("tour.step.1.title", "Pestañas de documentos"),
    ("tour.step.2.desc", "Abre archivos PDF desde el disco y muestra la barra lateral para explorar miniaturas, marcadores o el índice."),
    ("tour.step.2.title", "Abrir y barra lateral"),
    ("tour.step.3.desc", "Salta a cualquier página, ajusta el zoom o cambia entre vista Única, Doble, Libro y Pantalla completa."),
    ("tour.step.3.title", "Navegación y zoom"),
    ("tour.step.4.desc", "Anota páginas a mano alzada o con notas, muévete arrastrando con comodidad o inserta tu firma."),
    ("tour.step.4.title", "Dibujar, mover y firmar"),
    ("tour.step.5.desc", "Abre la vista previa de impresión con Ctrl+P para elegir intervalos de páginas, diseño e impresora."),
    ("tour.step.5.title", "Impresión rápida"),
    ("tour.step.6.desc", "Combina, divide, gira, comprime o recorta visualmente páginas PDF directamente en tu equipo."),
    ("tour.step.6.title", "Herramientas PDF sin conexión"),
    ("tour.step.7.desc", "Personaliza el tema, el idioma y tus preferencias aquí, o repite esta visita guiada cuando quieras."),
    ("tour.step.7.title", "Ajustes y repetir visita"),
    ("updates", "Actualizaciones"),
    ("updates.action.download", "Descargar actualización"),
    ("updates.action.install", "Instalar actualización"),
    ("updates.action.release", "Ver versión"),
    ("updates.check_now", "Buscar ahora"),
    ("updates.consent.body", "¿Permitir que BarePDF busque actualizaciones en GitHub? Si lo activas, comprobará como máximo una vez cada 24 horas. Puedes cambiarlo en Ajustes."),
    ("updates.consent.title", "Actualizaciones de BarePDF"),
    ("updates.disabled", "Desactivado"),
    ("updates.enabled", "Activado"),
    ("updates.status.available", "Hay una nueva versión de BarePDF disponible."),
    ("updates.status.checking", "Buscando actualizaciones..."),
    ("updates.status.current", "BarePDF está actualizado."),
    ("updates.status.downloading", "Descargando y verificando la actualización..."),
    ("updates.status.error", "No se pudo completar la actualización."),
    ("updates.status.installing", "Iniciando el instalador..."),
    ("updates.status.ready", "Listo para buscar actualizaciones."),
    ("updates.status.verified", "Actualización verificada y lista para instalar."),
    ("view.mode", "Vista"),
    ("view.mode.book", "Vista de libro"),
    ("view.mode.continuous", "Continuo"),
    ("view.mode.single", "Una página"),
    ("view.mode.two_page", "Dos páginas"),
    ("window.close", "Cerrar"),
    ("window.maximize", "Maximizar"),
    ("window.minimize", "Minimizar"),
    ("window.restore", "Restaurar"),
    ("zoom.actual_size", "Tamaño real"),
    ("zoom.fit_page", "Ajustar página"),
    ("zoom.fit_width", "Ajustar ancho"),
    ("zoom.in", "Acercar"),
    ("zoom.label", "Zoom"),
    ("zoom.out", "Alejar"),
];

fn lookup_translation(table: &[(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .binary_search_by_key(&key, |&(k, _)| k)
        .ok()
        .and_then(|idx| table.get(idx).map(|&(_, value)| value))
}

#[must_use]
pub fn t(lang: ResolvedLanguage, key: &str) -> &'static str {
    let table = match lang {
        ResolvedLanguage::English => ENGLISH_TRANSLATIONS,
        ResolvedLanguage::Turkish => TURKISH_TRANSLATIONS,
        ResolvedLanguage::Spanish => SPANISH_TRANSLATIONS,
    };

    lookup_translation(table, key)
        .or_else(|| lookup_translation(ENGLISH_TRANSLATIONS, key))
        .unwrap_or("")
}

/// Maps a Win32 `LANGID` to the corresponding BarePDF UI [`Language`].
#[must_use]
pub const fn detect_system_language_from_lcid(lang_id: u16) -> Language {
    let primary_lang = lang_id & 0x3FF; // LANGID primary language bits
    match primary_lang {
        0x1F => Language::Turkish, // LANG_TURKISH
        0x0A => Language::Spanish, // LANG_SPANISH
        _ => Language::English,
    }
}

/// Registers the detected Windows system UI language for `Language::System::resolve()`.
pub fn set_system_language(language: Language) {
    let encoded = match language {
        Language::System => 0,
        Language::English => 1,
        Language::Turkish => 2,
        Language::Spanish => 3,
    };
    WINDOWS_SYSTEM_LANGUAGE.store(encoded, Ordering::Release);
}

#[must_use]
pub fn detect_system_language() -> ResolvedLanguage {
    #[cfg(target_os = "windows")]
    {
        match WINDOWS_SYSTEM_LANGUAGE.load(Ordering::Acquire) {
            2 => ResolvedLanguage::Turkish,
            3 => ResolvedLanguage::Spanish,
            _ => ResolvedLanguage::English,
        }
    }
    #[cfg(target_os = "linux")]
    {
        detect_system_language_with(|name| std::env::var(name).ok())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        ResolvedLanguage::English
    }
}

/// POSIX locale detection for Linux: `LC_ALL` wins, then `LC_MESSAGES`, then `LANG`;
/// the first set variable decides the language. The lookup hook keeps this testable
/// without mutating process-wide environment state.
#[cfg(any(target_os = "linux", test))]
fn detect_system_language_with<F>(lookup: F) -> ResolvedLanguage
where
    F: Fn(&str) -> Option<String>,
{
    for variable in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(name) = lookup(variable) {
            if let Some(language) = locale_language(&name) {
                return language;
            }
        }
    }
    ResolvedLanguage::English
}

/// Maps a POSIX locale string (`tr_TR.UTF-8`, `en_US`, `C`, `POSIX`) to the UI language.
/// Everything other than the Turkish primary language resolves to English.
#[cfg(any(target_os = "linux", test))]
fn locale_language(locale: &str) -> Option<ResolvedLanguage> {
    let primary = locale.split(['_', '.', '@']).next()?;
    if primary.is_empty() {
        return None;
    }
    match primary.to_ascii_lowercase().as_str() {
        "tr" => Some(ResolvedLanguage::Turkish),
        "es" => Some(ResolvedLanguage::Spanish),
        _ => Some(ResolvedLanguage::English),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_translation_completeness() {
        assert!(
            ENGLISH_TRANSLATIONS.windows(2).all(|w| w[0].0 < w[1].0),
            "ENGLISH_TRANSLATIONS must be strictly sorted by key"
        );
        assert!(
            TURKISH_TRANSLATIONS.windows(2).all(|w| w[0].0 < w[1].0),
            "TURKISH_TRANSLATIONS must be strictly sorted by key"
        );
        assert!(
            SPANISH_TRANSLATIONS.windows(2).all(|w| w[0].0 < w[1].0),
            "SPANISH_TRANSLATIONS must be strictly sorted by key"
        );
        assert_eq!(
            ENGLISH_TRANSLATIONS.len(),
            TURKISH_TRANSLATIONS.len(),
            "English and Turkish translation table lengths must match"
        );
        assert_eq!(
            ENGLISH_TRANSLATIONS.len(),
            SPANISH_TRANSLATIONS.len(),
            "English and Spanish translation table lengths must match"
        );

        for &(key, en_val) in ENGLISH_TRANSLATIONS {
            let es_val = lookup_translation(SPANISH_TRANSLATIONS, key);
            assert!(
                es_val.is_some(),
                "Missing Spanish translation for key: {key}"
            );
            let es_val = es_val.unwrap();
            assert!(!es_val.is_empty(), "Empty Spanish translation for: {key}");

            let en_placeholders: Vec<&str> = en_val
                .match_indices('{')
                .filter_map(|(start, _)| {
                    en_val[start..]
                        .find('}')
                        .map(|end| &en_val[start..=start + end])
                })
                .collect();
            for placeholder in en_placeholders {
                assert!(
                    es_val.contains(placeholder),
                    "Spanish translation for '{key}' is missing placeholder '{placeholder}' from English '{en_val}'"
                );
            }
        }

        for &(key, en_val) in ENGLISH_TRANSLATIONS {
            let tr_val = lookup_translation(TURKISH_TRANSLATIONS, key);
            assert!(
                tr_val.is_some(),
                "Missing Turkish translation for key: {key}"
            );
            let tr_val = tr_val.unwrap();
            assert!(!en_val.is_empty(), "Empty English translation for: {key}");
            assert!(!tr_val.is_empty(), "Empty Turkish translation for: {key}");

            // Placeholder parity check: {placeholder} in en_val must be in tr_val
            let en_placeholders: Vec<&str> = en_val
                .match_indices('{')
                .filter_map(|(start, _)| {
                    en_val[start..]
                        .find('}')
                        .map(|end| &en_val[start..=start + end])
                })
                .collect();
            for placeholder in en_placeholders {
                assert!(
                    tr_val.contains(placeholder),
                    "Turkish translation for '{key}' is missing placeholder '{placeholder}' from English '{en_val}'"
                );
            }
        }
        for &(key, tr_val) in TURKISH_TRANSLATIONS {
            let en_val = lookup_translation(ENGLISH_TRANSLATIONS, key);
            assert!(
                en_val.is_some(),
                "Missing English translation for key: {key}"
            );
            let en_val = en_val.unwrap();
            assert!(!tr_val.is_empty(), "Empty Turkish translation for: {key}");
            assert!(!en_val.is_empty(), "Empty English translation for: {key}");

            let tr_placeholders: Vec<&str> = tr_val
                .match_indices('{')
                .filter_map(|(start, _)| {
                    tr_val[start..]
                        .find('}')
                        .map(|end| &tr_val[start..=start + end])
                })
                .collect();
            for placeholder in tr_placeholders {
                assert!(
                    en_val.contains(placeholder),
                    "English translation for '{key}' is missing placeholder '{placeholder}' from Turkish '{tr_val}'"
                );
            }
        }
    }

    #[test]
    fn linux_locale_with_turkish_lang_maps_to_turkish() {
        assert_eq!(
            detect_system_language_with(|name| (name == "LANG").then(|| "tr_TR.UTF-8".to_owned())),
            ResolvedLanguage::Turkish
        );
    }

    #[test]
    fn linux_locale_priority_lc_all_overrides_lc_messages_and_lang() {
        let lookup = |name: &str| -> Option<String> {
            match name {
                "LC_ALL" => Some("en_US.UTF-8".to_owned()),
                "LC_MESSAGES" => Some("tr_TR.UTF-8".to_owned()),
                "LANG" => Some("tr_TR.UTF-8".to_owned()),
                _ => None,
            }
        };
        assert_eq!(
            detect_system_language_with(lookup),
            ResolvedLanguage::English
        );
    }

    #[test]
    fn linux_locale_falls_back_to_lc_messages_and_lang_in_order() {
        let lookup = |name: &str| -> Option<String> {
            match name {
                "LC_MESSAGES" => Some("tr_TR".to_owned()),
                "LANG" => Some("en_US.UTF-8".to_owned()),
                _ => None,
            }
        };
        assert_eq!(
            detect_system_language_with(lookup),
            ResolvedLanguage::Turkish
        );
    }

    #[test]
    fn linux_locale_unset_c_or_posix_defaults_to_english() {
        assert_eq!(
            detect_system_language_with(|_| None),
            ResolvedLanguage::English
        );
        assert_eq!(
            detect_system_language_with(|name| (name == "LANG").then(|| "C".to_owned())),
            ResolvedLanguage::English
        );
        assert_eq!(
            detect_system_language_with(|name| (name == "LANG").then(|| "POSIX".to_owned())),
            ResolvedLanguage::English
        );
    }

    #[test]
    fn linux_locale_with_spanish_lang_maps_to_spanish() {
        assert_eq!(
            detect_system_language_with(|name| (name == "LANG").then(|| "es_ES.UTF-8".to_owned())),
            ResolvedLanguage::Spanish
        );
    }

    #[test]
    fn test_language_metadata_and_resolution() {
        assert_eq!(Language::System.code(), "system");
        assert_eq!(Language::English.code(), "en");
        assert_eq!(Language::Turkish.code(), "tr");
        assert_eq!(Language::Spanish.code(), "es");
        assert_eq!(Language::System.display_name(), "System Default");
        assert_eq!(Language::English.display_name(), "English");
        assert_eq!(Language::Turkish.display_name(), "Türkçe");
        assert_eq!(Language::Spanish.display_name(), "Español");
        assert_eq!(Language::English.resolve().code(), "en");
        assert_eq!(Language::Turkish.resolve().code(), "tr");
        assert_eq!(Language::Spanish.resolve().code(), "es");
    }

    #[test]
    fn detect_system_language_from_lcid_maps_turkish_and_defaults_to_english() {
        assert_eq!(detect_system_language_from_lcid(0x041F), Language::Turkish);
        assert_eq!(detect_system_language_from_lcid(0x001F), Language::Turkish);
        assert_eq!(detect_system_language_from_lcid(0x0C0A), Language::Spanish);
        assert_eq!(detect_system_language_from_lcid(0x000A), Language::Spanish);
        assert_eq!(detect_system_language_from_lcid(0x0409), Language::English);
        assert_eq!(detect_system_language_from_lcid(0x0407), Language::English);
        assert_eq!(detect_system_language_from_lcid(0x0000), Language::English);
        assert_eq!(
            detect_system_language_from_lcid(0x041F).resolve(),
            ResolvedLanguage::Turkish
        );
        assert_eq!(
            detect_system_language_from_lcid(0x0C0A).resolve(),
            ResolvedLanguage::Spanish
        );
        assert_eq!(
            detect_system_language_from_lcid(0x0409).resolve(),
            ResolvedLanguage::English
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_system_language_override_resolves_system_language() {
        set_system_language(detect_system_language_from_lcid(0x041F));
        assert_eq!(Language::System.resolve(), ResolvedLanguage::Turkish);

        set_system_language(detect_system_language_from_lcid(0x0C0A));
        assert_eq!(Language::System.resolve(), ResolvedLanguage::Spanish);

        set_system_language(detect_system_language_from_lcid(0x0409));
        assert_eq!(Language::System.resolve(), ResolvedLanguage::English);

        set_system_language(Language::System);
        assert_eq!(Language::System.resolve(), ResolvedLanguage::English);
    }

    #[test]
    fn test_translation_lookups() {
        assert_eq!(t(ResolvedLanguage::English, "open.file"), "Open PDF");
        assert_eq!(t(ResolvedLanguage::Turkish, "open.file"), "PDF Aç");
        assert_eq!(t(ResolvedLanguage::Spanish, "open.file"), "Abrir PDF");
        assert_eq!(t(ResolvedLanguage::Spanish, "presentation.exit"), "Salir (Esc)");
        assert_eq!(
            t(ResolvedLanguage::English, "sidebar.thumbnails"),
            "Thumbnails"
        );
        assert_eq!(
            t(ResolvedLanguage::Turkish, "sidebar.thumbnails"),
            "Sayfalar"
        );
        assert_eq!(t(ResolvedLanguage::Turkish, "tab.new"), "Yeni sekme");
        assert_eq!(t(ResolvedLanguage::Turkish, "print.action"), "Yazdır");
        assert_eq!(t(ResolvedLanguage::Turkish, "page.thumbnail"), "Sayfa");
        assert_eq!(t(ResolvedLanguage::English, "tools.title"), "PDF Tools");
        assert_eq!(t(ResolvedLanguage::Turkish, "tools.title"), "PDF Araçları");
        assert_eq!(t(ResolvedLanguage::English, "tools.merge"), "Merge PDFs");
        assert_eq!(t(ResolvedLanguage::Turkish, "tools.merge"), "PDF Birleştir");
        assert_eq!(t(ResolvedLanguage::Turkish, "nonexistent"), "");
    }

    #[test]
    fn annotation_and_context_strings_are_localized() {
        let pairs = [
            ("toolbar.rotate", "Rotate (Ctrl+R)", "Döndür (Ctrl+R)"),
            ("toolbar.draw", "Draw", "Çizim"),
            ("toolbar.pan", "Pan", "Kaydır"),
            ("toolbar.sign", "Sign", "İmzala"),
            (
                "toolbar.dock_top",
                "Move toolbar to top",
                "Araç çubuğunu üste taşı",
            ),
            (
                "toolbar.dock_bottom",
                "Move toolbar to bottom",
                "Araç çubuğunu alta taşı",
            ),
            ("context.find", "Find in Document", "Belgede Bul"),
            ("context.highlight", "Highlight", "Vurgula"),
            (
                "context.rotate_cw",
                "Rotate Clockwise",
                "Saat Yönünde Döndür",
            ),
            ("context.fit_page", "Fit Page", "Sayfaya Sığdır"),
            ("draw.pen", "Pen", "Kalem"),
            ("draw.eraser", "Eraser", "Silgi"),
            ("draw.undo", "Undo", "Geri Al"),
            ("draw.redo", "Redo", "Yinele"),
            ("draw.clear", "Clear", "Temizle"),
            ("draw.save", "Save", "Kaydet"),
            ("draw.save_as", "Save As…", "Farklı Kaydet…"),
            ("draw.discard", "Discard", "Vazgeç"),
            ("sign.title", "Add Signature", "İmza Ekle"),
            ("sign.draw_tab", "Draw Signature", "İmza Çiz"),
            ("sign.image_tab", "Upload Image", "Görsel Yükle"),
            (
                "sign.pick_image",
                "Choose Image (PNG/JPG)…",
                "Görsel Seç (PNG/JPG)…",
            ),
            ("sign.clear", "Clear", "Temizle"),
            ("sign.place", "Place on Page", "Sayfaya Yerleştir"),
            ("sign.apply", "Apply Signature", "İmzayı Uygula"),
            ("sign.cancel", "Cancel", "İptal"),
            (
                "status.saved",
                "Saved changes to {name}",
                "Değişiklikler kaydedildi: {name}",
            ),
        ];

        for (key, en, tr) in pairs {
            assert_eq!(t(ResolvedLanguage::English, key), en);
            assert_eq!(t(ResolvedLanguage::Turkish, key), tr);
        }
    }

    #[test]
    fn invert_colors_strings_are_localized() {
        assert_eq!(
            t(
                ResolvedLanguage::English,
                "command_palette_invert_colors_title"
            ),
            "Toggle Inverted Page Colors (Ctrl+I)"
        );
        assert_eq!(
            t(
                ResolvedLanguage::Turkish,
                "command_palette_invert_colors_title"
            ),
            "Sayfa Renklerini Ters Çevir (Ctrl+I)"
        );
        assert_eq!(
            t(
                ResolvedLanguage::English,
                "command_palette_invert_colors_desc"
            ),
            "High contrast inverted reading mode"
        );
        assert_eq!(
            t(
                ResolvedLanguage::Turkish,
                "command_palette_invert_colors_desc"
            ),
            "Yüksek kontrastlı ters çevrilmiş okuma modu"
        );
        assert_eq!(
            t(ResolvedLanguage::English, "settings_invert_colors"),
            "Invert page colors"
        );
        assert_eq!(
            t(ResolvedLanguage::Turkish, "settings_invert_colors"),
            "Sayfa renklerini ters çevir"
        );
    }

    #[test]
    fn print_preview_and_conversion_strings_are_localized() {
        let keys = [
            "toolbar.more",
            "print.preview.title",
            "print.preview.cancel_tooltip",
            "print.preview.empty",
            "print.preview.page",
            "print.preview.page_range",
            "print.preview.range_placeholder",
            "print.preview.range_accessible",
            "print.preview.orientation",
            "print.preview.orientation.auto",
            "print.preview.orientation.portrait",
            "print.preview.orientation.landscape",
            "print.preview.continue",
            "print.preview.printer",
            "print.preview.select_printer",
            "print.preview.copies",
            "print.preview.all_pages",
            "print.preview.current_page",
            "print.preview.custom_range",
            "print.preview.more_settings",
            "print.preview.paper_size",
            "print.preview.duplex",
            "print.preview.duplex.off",
            "print.preview.duplex.long",
            "print.preview.duplex.short",
            "print.preview.scale",
            "print.preview.scale.fit",
            "print.preview.scale.default",
            "print.preview.scale.custom",
            "print.preview.n_up",
            "settings.developer",
            "settings.project_website",
            "settings.manifesto",
            "settings.manifesto.button",
            "settings.about",
            "tools.convert",
            "tools.convert.desc",
            "tools.drop.merge",
            "tools.drop.split",
            "tools.drop.delete",
            "tools.drop.rotate",
            "tools.drop.convert",
            "tools.pages.unit",
            "tools.pages.empty_hint",
            "tools.pages.select_all",
            "tools.pages.clear_selection",
            "tools.convert.all_pages",
            "tools.convert.custom_range",
            "tools.convert.btn_all",
            "tools.range.split_placeholder",
            "tools.range.delete_placeholder",
            "tools.range.rotate_placeholder",
            "tools.format",
            "tools.resolution",
            "tools.jpeg_quality",
            "tools.merge.drag_hint",
            "tools.merge.dragged_hint",
        ];

        for key in keys {
            assert!(
                !t(ResolvedLanguage::English, key).is_empty(),
                "Missing English translation for key: {key}"
            );
            assert!(
                !t(ResolvedLanguage::Turkish, key).is_empty(),
                "Missing Turkish translation for key: {key}"
            );
        }

        let spot_checks = [
            (
                "print.preview.range_placeholder",
                "All pages or 1-3",
                "Tüm sayfalar veya 1-3",
            ),
            ("settings.developer", "Developer", "Geliştirici"),
            ("settings.project_website", "Website", "Web Sitesi"),
            ("settings.about", "About", "Hakkında"),
            ("tools.pages.select_all", "Select All", "Tümünü Seç"),
            ("tools.pages.clear_selection", "Clear", "Temizle"),
            ("tools.convert.all_pages", "All pages", "Tüm sayfalar"),
            (
                "tools.convert.custom_range",
                "Custom pages",
                "Özel sayfalar",
            ),
            (
                "tools.convert.btn_all",
                "Convert All Pages",
                "Tüm Sayfaları Dönüştür",
            ),
        ];

        for (key, en, tr) in spot_checks {
            assert_eq!(t(ResolvedLanguage::English, key), en);
            assert_eq!(t(ResolvedLanguage::Turkish, key), tr);
        }
    }

    #[test]
    fn window_and_toolbar_strings_are_localized() {
        let pairs = [
            ("window.minimize", "Minimize", "Simge durumuna küçült"),
            ("window.maximize", "Maximize", "Ekranı kapla"),
            ("window.restore", "Restore", "Aşağı geri getir"),
            ("window.close", "Close", "Kapat"),
            ("toolbar.fit", "Fit", "Sığdır"),
            ("toolbar.search", "Find (Ctrl+F)", "Bul (Ctrl+F)"),
            (
                "toolbar.command_palette",
                "Command Palette (Ctrl+K)",
                "Komut Paleti (Ctrl+K)",
            ),
        ];

        for (key, en, tr) in pairs {
            assert_eq!(t(ResolvedLanguage::English, key), en);
            assert_eq!(t(ResolvedLanguage::Turkish, key), tr);
        }

        for removed_key in [
            "settings.effects",
            "settings.efficient",
            "settings.enhanced",
            "settings.effects.help",
        ] {
            assert_eq!(t(ResolvedLanguage::English, removed_key), "");
            assert_eq!(t(ResolvedLanguage::Turkish, removed_key), "");
        }
    }

    #[test]
    fn wave_0_strings_are_localized() {
        let cases = [
            ("view.mode.book", "Book View", "Kitap Görünümü"),
            ("toolbar.book", "Book View", "Kitap Görünümü"),
            ("tools.crop", "Crop Pages", "Sayfaları Kırp"),
            ("toolbar.crop", "Crop Pages", "Sayfaları Kırp"),
            ("tools.organizer", "Visual Organizer", "Sayfa Düzenleyici"),
            ("toolbar.organizer", "Visual Organizer", "Sayfa Düzenleyici"),
            ("tools.reorder", "Reorder Pages", "Sayfa Düzenleyici"),
            ("toolbar.typewriter", "Typewriter / Text", "Metin Ekle"),
            ("draw.text", "Typewriter / Text", "Metin Ekle"),
            ("status.reloaded", "Reloaded document", "Belge güncellendi"),
            (
                "document.reloaded",
                "Reloaded document",
                "Belge güncellendi",
            ),
        ];

        for (key, en, tr) in cases {
            assert_eq!(
                t(ResolvedLanguage::English, key),
                en,
                "English mismatch for {key}"
            );
            assert_eq!(
                t(ResolvedLanguage::Turkish, key),
                tr,
                "Turkish mismatch for {key}"
            );
        }
    }

    #[test]
    fn compress_crop_reorder_strings_are_localized() {
        let cases = [
            ("tools.compress", "Compress PDF", "PDF Sıkıştır"),
            (
                "tools.compress.mode.light",
                "Light (220 DPI)",
                "Hafif (220 DPI)",
            ),
            (
                "tools.compress.mode.balanced",
                "Balanced (150 DPI)",
                "Dengeli (150 DPI)",
            ),
            (
                "tools.compress.mode.maximum",
                "Maximum (110 DPI)",
                "Maksimum (110 DPI)",
            ),
            ("tools.crop.preset.narrow", "Narrow 18pt", "Dar 18pt"),
            ("tools.crop.preset.normal", "Normal 36pt", "Normal 36pt"),
            ("tools.crop.preset.wide", "Wide 54pt", "Geniş 54pt"),
            ("tools.crop.preset.custom", "Custom", "Özel"),
            ("tools.crop.left", "Left", "Sol"),
            ("tools.crop.right", "Right", "Sağ"),
            ("tools.crop.top", "Top", "Üst"),
            ("tools.crop.bottom", "Bottom", "Alt"),
            (
                "tools.crop.placeholder",
                "Empty = all (e.g. 1-3)",
                "Tümü için boş (örn. 1-3)",
            ),
            (
                "tools.crop.canvas_hint",
                "Drag edges or corners",
                "Kenar veya köşeleri sürükleyin",
            ),
            ("tools.reorder.move_earlier", "Move Earlier", "Öne Al"),
            ("tools.reorder.move_later", "Move Later", "Arkaya Al"),
        ];

        for (key, en, tr) in cases {
            assert_eq!(
                t(ResolvedLanguage::English, key),
                en,
                "English mismatch for {key}"
            );
            assert_eq!(
                t(ResolvedLanguage::Turkish, key),
                tr,
                "Turkish mismatch for {key}"
            );
        }
    }

    #[test]
    fn shell_tools_crop_and_tour_keys_have_en_tr_parity() {
        let keys = [
            "capsule.dock_align",
            "paste.note_prefilled",
            "tools.toast.running_title",
            "tools.toast.open_result",
            "tools.toast.cancel",
            "tools.log.title",
            "tools.log.clear",
            "tools.log.empty",
            "tools.log.background",
            "tools.log.cancelled",
            "tools.log.started",
            "tools.log.completed",
            "tools.log.failed",
            "tools.log.stage.preparing",
            "tools.log.stage.reading",
            "tools.log.stage.processing",
            "tools.log.stage.encoding",
            "tools.log.stage.finalizing",
            "tools.crop.unit_pt",
            "tools.crop.unit_px",
            "tools.crop.canvas_hint",
            "tools.crop.preview_prev",
            "tools.crop.preview_next",
            "tour.btn.next",
            "tour.btn.prev",
            "tour.btn.skip",
            "tour.btn.done",
            "tour.btn.replay",
            "tour.step.1.title",
            "tour.step.1.desc",
            "tour.step.2.title",
            "tour.step.2.desc",
            "tour.step.3.title",
            "tour.step.3.desc",
            "tour.step.4.title",
            "tour.step.4.desc",
            "tour.step.5.title",
            "tour.step.5.desc",
            "tour.step.6.title",
            "tour.step.6.desc",
            "tour.step.7.title",
            "tour.step.7.desc",
        ];
        for key in keys {
            let en = t(ResolvedLanguage::English, key);
            let tr = t(ResolvedLanguage::Turkish, key);
            assert_ne!(en, key, "Missing English translation for {key}");
            assert_ne!(tr, key, "Missing Turkish translation for {key}");
            assert!(!en.trim().is_empty(), "Empty English value for {key}");
            assert!(!tr.trim().is_empty(), "Empty Turkish value for {key}");
        }
    }

    #[test]
    fn hud_command_strings_are_localized() {
        let ids = [
            "zen",
            "invert_colors",
            "theme_system",
            "theme_light",
            "theme_dark",
            "theme_sepia",
            "theme_midnight",
            "tint_sepia",
            "tint_night",
            "tint_amber",
            "tint_normal",
            "print",
            "fit_width",
            "fit_page",
            "view_book",
            "view_continuous",
            "view_single",
            "view_two_page",
        ];

        for id in ids {
            let title_key = format!("hud.cmd.{id}.title");
            let subtitle_key = format!("hud.cmd.{id}.subtitle");
            for key in [&title_key, &subtitle_key] {
                let en = t(ResolvedLanguage::English, key);
                let tr = t(ResolvedLanguage::Turkish, key);
                assert!(!en.trim().is_empty(), "Missing English value for {key}");
                assert!(!tr.trim().is_empty(), "Missing Turkish value for {key}");
            }
        }

        for (key, en, tr) in [
            ("settings.theme.sepia", "Sepia", "Sepya"),
            ("settings.theme.midnight", "Midnight", "Gece Mavisi"),
            ("toolbar.theme", "Theme", "Tema"),
            ("bookmark.add", "Bookmark page", "Yer imi ekle"),
            ("bookmark.remove", "Remove bookmark", "Yer imini kaldır"),
            (
                "bookmark.placeholder",
                "Bookmark note (optional)…",
                "Yer imi notu (isteğe bağlı)…",
            ),
        ] {
            assert_eq!(t(ResolvedLanguage::English, key), en);
            assert_eq!(t(ResolvedLanguage::Turkish, key), tr);
        }

        assert_eq!(
            t(ResolvedLanguage::English, "hud.cmd.print.subtitle"),
            "Open print preview"
        );
        assert_eq!(
            t(ResolvedLanguage::Turkish, "hud.cmd.print.subtitle"),
            "Yazdırma önizlemesini aç"
        );
        assert_eq!(
            resolve_language(Language::English),
            ResolvedLanguage::English
        );
        assert_eq!(
            resolve_language(Language::Turkish),
            ResolvedLanguage::Turkish
        );
    }
}
