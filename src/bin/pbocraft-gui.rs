#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::Result;
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use pbocraft::pbo::reader::{unpack_pbo, PboFile};
use pbocraft::pbo::writer::{pack_dir, PackOptions, PackReport};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const ACCENT: egui::Color32 = egui::Color32::from_rgb(64, 132, 235);
const ACCENT_DARK: egui::Color32 = egui::Color32::from_rgb(38, 92, 180);
const PANEL_BG: egui::Color32 = egui::Color32::from_rgb(29, 33, 41);
const BAR_BG: egui::Color32 = egui::Color32::from_rgb(24, 27, 34);
const OK_GREEN: egui::Color32 = egui::Color32::from_rgb(96, 200, 130);
const ERR_RED: egui::Color32 = egui::Color32::from_rgb(235, 100, 100);
const MUTED: egui::Color32 = egui::Color32::from_rgb(148, 158, 175);

fn main() {
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    if let Err(e) = run(initial) {
        eprintln!("{e:#}");
        std::process::exit(1);
    }
}

fn apply_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = PANEL_BG;
    visuals.window_fill = egui::Color32::from_rgb(32, 36, 46);
    visuals.extreme_bg_color = egui::Color32::from_rgb(18, 20, 26);
    visuals.faint_bg_color = egui::Color32::from_rgb(27, 31, 39);
    visuals.code_bg_color = egui::Color32::from_rgb(18, 20, 26);
    visuals.override_text_color = Some(egui::Color32::from_rgb(216, 222, 235));
    visuals.hyperlink_color = egui::Color32::from_rgb(110, 170, 255);
    visuals.selection.bg_fill = ACCENT_DARK;
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(140, 180, 255));

    let inactive = &mut visuals.widgets.inactive;
    inactive.weak_bg_fill = egui::Color32::from_rgb(38, 43, 56);
    inactive.bg_fill = egui::Color32::from_rgb(44, 50, 65);
    inactive.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(70, 78, 95));

    let hovered = &mut visuals.widgets.hovered;
    hovered.weak_bg_fill = egui::Color32::from_rgb(48, 55, 70);
    hovered.bg_fill = egui::Color32::from_rgb(56, 64, 82);
    hovered.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(96, 108, 132));
    hovered.fg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);

    let active = &mut visuals.widgets.active;
    active.weak_bg_fill = ACCENT_DARK;
    active.bg_fill = ACCENT;
    active.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(140, 180, 255));
    active.fg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);

    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);

    visuals.widgets.open = visuals.widgets.hovered.clone();

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(10.0, 7.0);
    style.spacing.button_padding = egui::vec2(16.0, 8.0);
    style.spacing.indent = 14.0;
    style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(21.0));
    style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(14.5));
    style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(14.5));
    style.text_styles.insert(egui::TextStyle::Monospace, egui::FontId::proportional(13.5));
    style.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(12.0));
    ctx.set_style(style);
    ctx.set_visuals(visuals);
}

fn window_icon() -> Option<std::sync::Arc<egui::IconData>> {
    let dyn_img = image::load_from_memory(LOGO_PNG).ok()?;
    let small = dyn_img.resize_exact(64, 64, image::imageops::FilterType::Lanczos3);
    let rgba = small.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some(std::sync::Arc::new(egui::IconData {
        rgba: rgba.into_raw(),
        width: w,
        height: h,
    }))
}

fn run(initial: Option<PathBuf>) -> Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([880.0, 620.0])
        .with_min_inner_size([560.0, 380.0])
        .with_title("pbocraft");
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let app = PboGuiApp::new(initial);
    eframe::run_native("pbocraft", options, Box::new(|cc| {
        apply_theme(&cc.egui_ctx);
        Ok(Box::new(app))
    }))
    .map_err(|e| anyhow::anyhow!("failed to start GUI: {e}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Size,
    Type,
}

#[derive(Clone, PartialEq, Eq)]
struct RowsCacheKey {
    opened_path: PathBuf,
    entry_count: usize,
    filter: String,
    sort_key: SortKey,
    sort_asc: bool,
}

struct ExtractResult {
    out: PathBuf,
    result: Result<pbocraft::pbo::reader::UnpackReport, String>,
}

struct PackResult {
    out: PathBuf,
    result: Result<PackReport, String>,
}

const LOGO_PNG: &[u8] = include_bytes!("../../assets/logo.png");

struct PboGuiApp {
    status: String,
    status_is_error: bool,
    opened: Option<OpenedPbo>,
    selected: Option<usize>,
    filter: String,
    filter_focus: bool,
    sort_key: SortKey,
    sort_asc: bool,
    extract_rx: Option<mpsc::Receiver<ExtractResult>>,
    pack_rx: Option<mpsc::Receiver<PackResult>>,
    rows_cache_key: Option<RowsCacheKey>,
    rows_cache: Vec<Row>,
    window_title: String,
    logo: Option<egui::TextureHandle>,
}

struct OpenedPbo {
    path: PathBuf,
    file: PboFile,
}

impl PboGuiApp {
    fn new(initial: Option<PathBuf>) -> Self {
        let mut app = Self {
            status: String::new(),
            status_is_error: false,
            opened: None,
            selected: None,
            filter: String::new(),
            filter_focus: false,
            sort_key: SortKey::Name,
            sort_asc: true,
            extract_rx: None,
            pack_rx: None,
            rows_cache_key: None,
            rows_cache: Vec::new(),
            window_title: "pbocraft".to_string(),
            logo: None,
        };
        if let Some(p) = initial {
            app.open_pbo(p);
        }
        app
    }

    fn set_status(&mut self, msg: impl Into<String>, err: bool) {
        self.status = msg.into();
        self.status_is_error = err;
    }

    fn open_pbo(&mut self, path: PathBuf) {
        // Browsing verifies structure only; the SHA1 is checked on unpack.
        match PboFile::open_unverified(&path) {
            Ok(file) => {
                self.status.clear();
                self.status_is_error = false;
                self.selected = None;
                self.filter.clear();
                self.opened = Some(OpenedPbo { path, file });
                self.invalidate_rows_cache();
            }
            Err(e) => self.set_status(format!("Open error: {e}"), true),
        }
    }

    fn open_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Arma 3 PBO", &["pbo"])
            .set_title("Open PBO")
            .pick_file()
        {
            self.open_pbo(path);
        }
    }

    fn invalidate_rows_cache(&mut self) {
        self.rows_cache_key = None;
        self.rows_cache.clear();
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect()
        });
        let mut dropped = dropped.into_iter();
        if let Some(path) = dropped.clone().find(|p| is_pbo_path(p)) {
            self.open_pbo(path);
        } else if let Some(dir) = dropped.find(|p| p.is_dir()) {
            self.pack_folder(dir);
        }
    }

    fn extract_all(&mut self) {
        if self.extract_rx.is_some() {
            self.set_status("Unpacking already in progress...", false);
            return;
        }
        let Some(opened) = self.opened.as_ref() else {
            self.set_status("Open a PBO file first.", true);
            return;
        };
        let pbo_path = opened.path.clone();
        let stem = pbo_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "unpacked".to_string());
        let parent = pbo_path.parent().map(|p| p.to_path_buf());
        // rfd's Windows folder picker ignores set_file_name (build_pick_folder
        // never calls it), so use a save dialog to prefill the destination
        // folder name with the PBO file stem. The returned path is treated
        // as a folder: unpack_pbo creates it when missing.
        let mut dlg = rfd::FileDialog::new()
            .set_title("Select destination folder")
            .set_file_name(stem);
        if let Some(parent) = parent {
            dlg = dlg.set_directory(parent);
        }
        let Some(out) = dlg.save_file() else { return; };
        if out.is_file() {
            self.set_status(format!("Destination is a file: {}", out.display()), true);
            return;
        }

        let out_dir = out.clone();
        let use_prefix = false;
        let (tx, rx) = mpsc::channel();
        self.extract_rx = Some(rx);
        self.set_status(format!("Unpacking... -> {}", out.display()), false);
        thread::spawn(move || {
            let result = unpack_pbo(&pbo_path, &out_dir, use_prefix).map_err(|e| format!("{e:#}"));
            let _ = tx.send(ExtractResult { out: out_dir, result });
        });
    }

    fn pack_folder_dialog(&mut self) {
        if self.pack_rx.is_some() {
            self.set_status("Packing already in progress...", false);
            return;
        }
        let Some(src) = rfd::FileDialog::new()
            .set_title("Select folder to pack")
            .pick_folder()
        else {
            return;
        };
        self.pack_folder(src);
    }

    fn pack_folder(&mut self, src: PathBuf) {
        if self.pack_rx.is_some() {
            self.set_status("Packing already in progress...", false);
            return;
        }
        if !src.is_dir() {
            self.set_status(format!("Not a folder: {}", src.display()), true);
            return;
        }
        let folder_name = src
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "addon".to_string());
        let mut dlg = rfd::FileDialog::new()
            .set_title("Save PBO file")
            .add_filter("Arma 3 PBO", &["pbo"])
            .set_file_name(format!("{folder_name}.pbo"));
        if let Some(parent) = src.parent() {
            dlg = dlg.set_directory(parent);
        }
        let Some(out) = dlg.save_file() else { return; };
        let out = if out
            .extension()
            .map(|e| e.to_string_lossy().eq_ignore_ascii_case("pbo"))
            .unwrap_or(false)
        {
            out
        } else {
            out.with_extension("pbo")
        };

        let (tx, rx) = mpsc::channel();
        self.pack_rx = Some(rx);
        self.set_status(format!("Packing... -> {}", out.display()), false);
        thread::spawn(move || {
            let result = pack_dir(&src, &out, &PackOptions::default()).map_err(|e| format!("{e:#}"));
            let _ = tx.send(PackResult { out, result });
        });
    }

    fn poll_pack(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.pack_rx.as_ref() else { return; };
        match rx.try_recv() {
            Ok(done) => {
                self.pack_rx = None;
                match done.result {
                    Ok(report) => self.set_status(
                        format!(
                            "Packed {} files ({} -> {} bytes) -> {}",
                            report.files,
                            fmt_bytes(report.original_bytes),
                            fmt_bytes(report.stored_bytes),
                            done.out.display()
                        ),
                        false,
                    ),
                    Err(e) => self.set_status(format!("Pack error: {e}"), true),
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint();
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pack_rx = None;
                self.set_status("Pack error: worker thread finished without a result".to_string(), true);
            }
        }
    }

    fn poll_extract(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.extract_rx.as_ref() else { return; };
        match rx.try_recv() {
            Ok(done) => {
                self.extract_rx = None;
                match done.result {
                    Ok(report) => self.set_status(
                        format!("Unpacked {} files ({} bytes) -> {}", report.files_extracted, report.bytes_written, done.out.display()),
                        false,
                    ),
                    Err(e) => self.set_status(format!("Unpack error: {e}"), true),
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint();
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.extract_rx = None;
                self.set_status("Unpack error: worker thread finished without a result".to_string(), true);
            }
        }
    }

    fn extract_one(&mut self, idx: usize) {
        let Some(opened) = self.opened.as_ref() else { return; };
        let Some(entry) = opened.file.entries.get(idx) else { return; };
        let name = entry.filename().to_string();
        let default_name = Path::new(&name)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "file.bin".to_string());

        let mut dlg = rfd::FileDialog::new()
            .set_title("Save file")
            .set_file_name(&default_name);
        if let Some(parent) = opened.path.parent() {
            dlg = dlg.set_directory(parent);
        }
        let Some(out) = dlg.save_file() else { return; };

        match opened.file.entry_bytes(entry) {
            Ok(bytes) => {
                if let Some(parent) = out.parent() {
                    if let Err(e) = fs::create_dir_all(parent) {
                        self.set_status(format!("Failed to create folder {}: {e}", parent.display()), true);
                        return;
                    }
                }
                match fs::write(&out, bytes.as_ref()) {
                    Ok(()) => self.set_status(format!("Extracted: {} -> {}", name, out.display()), false),
                    Err(e) => self.set_status(format!("Write error {}: {e}", out.display()), true),
                }
            }
            Err(e) => self.set_status(format!("Read error {}: {e}", name), true),
        }
    }

    fn toggle_sort(&mut self, key: SortKey) {
        if self.sort_key == key {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort_key = key;
            self.sort_asc = true;
        }
    }

    fn rows_cache_key(&self) -> Option<RowsCacheKey> {
        let opened = self.opened.as_ref()?;
        Some(RowsCacheKey {
            opened_path: opened.path.clone(),
            entry_count: opened.file.entries.len(),
            filter: self.filter.to_lowercase(),
            sort_key: self.sort_key,
            sort_asc: self.sort_asc,
        })
    }

    fn rebuild_rows_cache(&mut self) {
        let key = self.rows_cache_key();
        if key.is_none() {
            self.rows_cache_key = None;
            self.rows_cache.clear();
            return;
        }
        if self.rows_cache_key.as_ref() == key.as_ref() {
            return;
        }

        let filter = key.as_ref().map(|k| k.filter.as_str()).unwrap_or("");
        let mut rows: Vec<Row> = if let Some(opened) = &self.opened {
            opened
                .file
                .entries
                .iter()
                .enumerate()
                .filter_map(|(idx, entry)| {
                    let name = entry.filename().to_string();
                    if !filter.is_empty() && !name.to_lowercase().contains(filter) {
                        return None;
                    }
                    let ext = file_ext(&name);
                    Some(Row {
                        idx,
                        name_lower: name.to_lowercase(),
                        name,
                        size: entry.effective_size() as u64,
                        ext_lower: ext.to_lowercase(),
                        ext,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        match self.sort_key {
            SortKey::Name => rows.sort_by(|a, b| a.name_lower.cmp(&b.name_lower).then(a.idx.cmp(&b.idx))),
            SortKey::Size => rows.sort_by(|a, b| a.size.cmp(&b.size).then(a.name_lower.cmp(&b.name_lower))),
            SortKey::Type => rows.sort_by(|a, b| a.ext_lower.cmp(&b.ext_lower).then(a.name_lower.cmp(&b.name_lower))),
        }
        if !self.sort_asc {
            rows.reverse();
        }

        self.rows_cache = rows;
        self.rows_cache_key = key;
    }

    fn sort_indicator(&self, key: SortKey) -> &'static str {
        if self.sort_key != key {
            ""
        } else if self.sort_asc {
            " ^"
        } else {
            " v"
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let (ctrl_o, ctrl_f, esc) = ctx.input(|i| {
            let mod_ = i.modifiers.ctrl || i.modifiers.command;
            (
                mod_ && i.key_pressed(egui::Key::O),
                mod_ && i.key_pressed(egui::Key::F),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if ctrl_o {
            self.open_dialog();
        }
        if ctrl_f && self.opened.is_some() {
            self.filter_focus = true;
        }
        if esc && !self.filter.is_empty() {
            self.filter.clear();
            self.invalidate_rows_cache();
        }
    }

    fn sync_window_title(&mut self, ctx: &egui::Context) {
        let desired = match &self.opened {
            Some(opened) => format!("{} — pbocraft", file_name(&opened.path)),
            None => "pbocraft".to_string(),
        };
        if desired != self.window_title {
            self.window_title = desired;
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(self.window_title.clone()));
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context) {
        // On the start (empty) screen the central panel already offers
        // Open / Pack actions; don't duplicate them in the top bar.
        if self.opened.is_none() {
            return;
        }
        let frame = egui::Frame::new()
            .fill(BAR_BG)
            .inner_margin(egui::Margin::symmetric(14, 10));
        egui::TopBottomPanel::top("topbar").frame(frame).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(egui::RichText::new("Open").strong()).fill(ACCENT_DARK)).clicked() {
                    self.open_dialog();
                }
                let can_extract = self.opened.is_some() && self.extract_rx.is_none();
                let extract_btn = egui::Button::new("Extract all…");
                if ui.add_enabled(can_extract, extract_btn).clicked() {
                    self.extract_all();
                }
                if ui.add_enabled(self.pack_rx.is_none(), egui::Button::new("Pack folder…")).clicked() {
                    self.pack_folder_dialog();
                }
                if self.extract_rx.is_some() {
                    ui.spinner();
                    ui.label(egui::RichText::new("Unpacking…").color(MUTED));
                }
                if self.pack_rx.is_some() {
                    ui.spinner();
                    ui.label(egui::RichText::new("Packing…").color(MUTED));
                }
            });
            if let Some(opened) = &self.opened {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(file_name(&opened.path)).strong());
                    if let Some(parent) = opened.path.parent() {
                        ui.label(egui::RichText::new(parent.display().to_string()).color(MUTED).monospace());
                    }
                    for key in ["prefix", "product", "version"] {
                        if let Some(v) = opened.file.properties.get(key) {
                            egui::Frame::new()
                                .fill(egui::Color32::from_rgb(38, 43, 56))
                                .inner_margin(egui::Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.label(egui::RichText::new(format!("{key}: {v}")).monospace().size(12.0));
                                });
                        }
                    }
                });
            }
        });
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::new()
            .fill(BAR_BG)
            .inner_margin(egui::Margin::symmetric(14, 8));
        egui::TopBottomPanel::bottom("statusbar").frame(frame).show(ctx, |ui| {
            ui.horizontal(|ui| {
                if self.extract_rx.is_some() || self.pack_rx.is_some() {
                    ui.spinner();
                } else if !self.status.is_empty() {
                    let color = if self.status_is_error { ERR_RED } else { OK_GREEN };
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.0, color);
                }
                let text = if self.status.is_empty() {
                    if let Some(opened) = &self.opened {
                        let total_size: u64 = opened.file.entries.iter().map(|e| e.effective_size() as u64).sum();
                        format!("Showing: {} / {} · total {}", self.rows_cache.len(), opened.file.entries.len(), fmt_bytes(total_size))
                    } else {
                        "Drag a .pbo file into this window or click Open (Ctrl+O)".to_string()
                    }
                } else {
                    self.status.clone()
                };
                let color = if self.status_is_error {
                    ERR_RED
                } else if self.status.is_empty() {
                    MUTED
                } else {
                    egui::Color32::from_rgb(190, 200, 218)
                };
                ui.label(egui::RichText::new(text).color(color));
                if let (Some(sel_idx), Some(opened)) = (self.selected, &self.opened) {
                    if let Some(entry) = opened.file.entries.get(sel_idx) {
                        ui.label(egui::RichText::new("\u{00B7}").color(MUTED));
                        ui.label(egui::RichText::new(entry.filename()).strong());
                        let packed_note = if entry.is_compressed() {
                            format!(" -> in PBO {} (LZSS)", fmt_bytes(entry.header.data_size as u64))
                        } else {
                            " \u{00B7} uncompressed".to_string()
                        };
                        ui.label(
                            egui::RichText::new(format!("\u{00B7} {}{}", fmt_bytes(entry.effective_size() as u64), packed_note))
                                .color(MUTED),
                        );
                    }
                }
            });
        });
    }

    fn draw_drop_overlay(&self, ctx: &egui::Context) {
        let (hovering, has_dir) = ctx.input(|i| {
            let n = i.raw.hovered_files.len();
            let dir = i
                .raw
                .hovered_files
                .iter()
                .filter_map(|f| f.path.as_deref())
                .any(|p| p.is_dir());
            (n, dir)
        });
        if hovering == 0 {
            return;
        }
        let rect = ctx.input(|i| i.screen_rect());
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop_overlay")));
        painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgba_unmultiplied(14, 18, 26, 200));
        painter.rect_stroke(
            rect.shrink(10.0),
            egui::CornerRadius::same(12),
            egui::Stroke::new(2.0_f32, ACCENT),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            if has_dir { "Drop folder to pack it into a PBO" } else { "Drop to open the PBO" },
            egui::FontId::proportional(26.0),
            egui::Color32::WHITE,
        );
    }
}

impl eframe::App for PboGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.logo.is_none() {
            if let Some(dyn_img) = image::load_from_memory(LOGO_PNG).ok() {
                let rgba = dyn_img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let color = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
                self.logo = Some(ctx.load_texture("pbocraft-logo", color, egui::TextureOptions::default()));
            }
        }
        self.handle_shortcuts(ctx);
        self.handle_dropped_files(ctx);
        self.poll_extract(ctx);
        self.poll_pack(ctx);
        self.sync_window_title(ctx);

        self.top_bar(ctx);
        self.status_bar(ctx);

        let mut open_clicked = false;
        let mut pack_clicked = false;

        egui::CentralPanel::default().frame(egui::Frame::new().fill(PANEL_BG).inner_margin(egui::Margin::symmetric(10, 8))).show(ctx, |ui| {
            if self.opened.is_none() {
                // Empty state with its own Open button (handled after the panel
                // closes because the dialog needs &mut self outside ui closures).
                let avail_h = ui.available_height();
                ui.add_space((avail_h / 2.0 - 150.0).max(8.0));
                ui.vertical_centered(|ui| {
                    if let Some(tex) = &self.logo {
                        ui.add(
                            egui::Image::new(egui::ImageSource::Texture(egui::load::SizedTexture::new(
                                tex.id(),
                                tex.size_vec2(),
                            )))
                            .max_height(190.0)
                            .max_width(190.0),
                        );
                    }
                    ui.add_space(16.0);
                    ui.label(egui::RichText::new("Open a PBO file").strong().size(21.0));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Drag a .pbo file into this window — or pick one with the button below.").color(MUTED));
                    ui.add_space(14.0);
                    if ui.add(egui::Button::new(egui::RichText::new("Open file…").strong()).fill(ACCENT_DARK)).clicked() {
                        open_clicked = true;
                    }
                    ui.add_space(8.0);
                    if ui.button("Pack folder…").clicked() {
                        pack_clicked = true;
                    }
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new("Ctrl+O — open · Ctrl+F — search entries").color(MUTED).size(12.0));
                });
                return;
            }

            // Filter row.
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Search").color(MUTED));
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .hint_text("file name or path…")
                        .desired_width(ui.available_width()),
                );
                if self.filter_focus {
                    resp.request_focus();
                    self.filter_focus = false;
                }
                if resp.changed() {
                    self.invalidate_rows_cache();
                }
                if !self.filter.is_empty() && ui.small_button("Reset").clicked() {
                    self.filter.clear();
                    self.invalidate_rows_cache();
                }
            });
            ui.separator();

            let mut clicked: Option<usize> = None;
            let mut extract_idx: Option<usize> = None;
            let mut sort_name = false;
            let mut sort_size = false;
            let mut sort_type = false;

            self.rebuild_rows_cache();

            let table_h = ui.available_height().max(80.0);

            let table = TableBuilder::new(ui)
                .max_scroll_height(table_h)
                .striped(true)
                .resizable(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::remainder().at_least(180.0).clip(true))
                .column(Column::initial(104.0).at_least(70.0).clip(true))
                .column(Column::remainder().at_least(60.0).clip(true))
                .min_scrolled_height(0.0);

            table
                .header(32.0, |mut header| {
                    header.col(|ui| {
                        ui.style_mut().spacing.button_padding = egui::vec2(8.0, 3.0);
                        if ui.small_button(format!("Name{}", self.sort_indicator(SortKey::Name))).clicked() { sort_name = true; }
                    });
                    header.col(|ui| {
                        ui.add_space(10.0);
                        ui.style_mut().spacing.button_padding = egui::vec2(8.0, 3.0);
                        if ui.small_button(format!("Size{}", self.sort_indicator(SortKey::Size))).clicked() { sort_size = true; }
                    });
                    header.col(|ui| {
                        ui.add_space(10.0);
                        ui.style_mut().spacing.button_padding = egui::vec2(8.0, 3.0);
                        if ui.small_button(format!("Type{}", self.sort_indicator(SortKey::Type))).clicked() { sort_type = true; }
                    });
                })
                .body(|body| {
                    body.rows(26.0, self.rows_cache.len(), |mut row| {
                        let r = &self.rows_cache[row.index()];
                        let selected = self.selected == Some(r.idx);
                        let dot = ext_color(&r.ext_lower);
                        row.col(|ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                                ui.painter().circle_filled(rect.center(), 4.5, dot);
                                ui.style_mut().spacing.button_padding = egui::vec2(10.0, 1.0);
                                let resp = ui.selectable_label(selected, &r.name);
                                if resp.clicked() {
                                    clicked = Some(r.idx);
                                }
                                if resp.double_clicked() {
                                    extract_idx = Some(r.idx);
                                }
                                resp.context_menu(|ui| {
                                    if ui.button("Extract file…").clicked() {
                                        extract_idx = Some(r.idx);
                                        ui.close_menu();
                                    }
                                });
                                // Whole cell is clickable, not just the text.
                                let cell_resp = ui.interact(ui.available_rect_before_wrap(), resp.id.with("cell"), egui::Sense::click());
                                if cell_resp.clicked() {
                                    clicked = Some(r.idx);
                                }
                                if cell_resp.double_clicked() {
                                    extract_idx = Some(r.idx);
                                }
                                cell_resp.context_menu(|ui| {
                                    if ui.button("Extract file…").clicked() {
                                        extract_idx = Some(r.idx);
                                        ui.close_menu();
                                    }
                                });
                            });
                        });
                        row.col(|ui| {
                            ui.add_space(10.0);
                            let resp = ui.add(egui::Label::new(fmt_bytes(r.size)).sense(egui::Sense::click()));
                            if resp.clicked() { clicked = Some(r.idx); }
                            if resp.double_clicked() { extract_idx = Some(r.idx); }
                            resp.context_menu(|ui| {
                                if ui.button("Extract file…").clicked() {
                                    extract_idx = Some(r.idx);
                                    ui.close_menu();
                                }
                            });
                            let cell_resp = ui.interact(ui.available_rect_before_wrap(), resp.id.with("cell"), egui::Sense::click());
                            if cell_resp.clicked() { clicked = Some(r.idx); }
                            if cell_resp.double_clicked() { extract_idx = Some(r.idx); }
                        });
                        row.col(|ui| {
                            ui.add_space(10.0);
                            let resp = ui.add(egui::Label::new(&r.ext).sense(egui::Sense::click()));
                            if resp.clicked() { clicked = Some(r.idx); }
                            if resp.double_clicked() { extract_idx = Some(r.idx); }
                            let cell_resp = ui.interact(ui.available_rect_before_wrap(), resp.id.with("cell"), egui::Sense::click());
                            if cell_resp.clicked() { clicked = Some(r.idx); }
                            if cell_resp.double_clicked() { extract_idx = Some(r.idx); }
                        });
                    });
                });

            if sort_name {
                self.toggle_sort(SortKey::Name);
                self.invalidate_rows_cache();
            }
            if sort_size {
                self.toggle_sort(SortKey::Size);
                self.invalidate_rows_cache();
            }
            if sort_type {
                self.toggle_sort(SortKey::Type);
                self.invalidate_rows_cache();
            }
            if let Some(idx) = clicked {
                self.selected = Some(idx);
            }
            if let Some(idx) = extract_idx {
                self.selected = Some(idx);
                self.extract_one(idx);
            }
        });

        if open_clicked {
            self.open_dialog();
        }
        if pack_clicked {
            self.pack_folder_dialog();
        }

        self.draw_drop_overlay(ctx);
    }
}

struct Row {
    idx: usize,
    name: String,
    name_lower: String,
    size: u64,
    ext: String,
    ext_lower: String,
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string())
}

fn file_ext(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn is_pbo_path(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("pbo"))
        .unwrap_or(false)
}

fn ext_color(ext_lower: &str) -> egui::Color32 {
    match ext_lower {
        "sqf" | "cpp" | "hpp" | "cfg" | "txt" | "ext" | "sqe" => egui::Color32::from_rgb(96, 190, 120),
        "ogg" | "wav" | "wss" => egui::Color32::from_rgb(176, 124, 232),
        "png" | "jpg" | "jpeg" | "tga" | "paa" | "edds" => egui::Color32::from_rgb(232, 172, 84),
        "p3d" | "rtm" | "anim" | "model" => egui::Color32::from_rgb(92, 152, 235),
        "bisurf" | "bisurfdb" | "rvmat" => egui::Color32::from_rgb(84, 196, 188),
        "json" | "xml" | "csv" => egui::Color32::from_rgb(220, 130, 160),
        _ => egui::Color32::from_rgb(140, 150, 165),
    }
}

fn fmt_bytes(n: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut i = 0usize;
    let mut x = n as f64;
    while x >= 1024.0 && i < U.len() - 1 { x /= 1024.0; i += 1; }
    if i == 0 { format!("{} {}", n, U[i]) } else { format!("{:.2} {}", x, U[i]) }
}
