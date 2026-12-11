//! The egui application: QR code until the first page arrives, then the editor.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Color32, ColorImage, CursorIcon, Key, Mesh, Pos2, Rect, Sense, Shape, Stroke, TextureHandle, TextureId,
    TextureOptions, Vec2, pos2, vec2,
};
use eframe::epaint::Vertex;

use imageproc::geometric_transformations::Projection;

use crate::geom::{self, FULL, Quad, is_valid, output_size, to_px};
use crate::net::NetEvent;
use crate::process::Preset;
use crate::scan::{self, ExportItem, Prepared, Scan};

/// Fraction of the view reserved on *each* side for the photo around the crop (20 % in total).
const MARGIN: f32 = 0.10;
/// Mesh subdivisions used to draw the perspective-warped photo.
const GRID: usize = 48;
const HANDLE_R: f32 = 7.0;
const GRAB_R: f32 = 24.0;
const LOUPE: f32 = 180.0;
const LOUPE_ZOOM: f32 = 3.0;

pub enum Incoming {
    Net(NetEvent),
    Loaded(PathBuf, anyhow::Result<Prepared>),
}

pub struct Options {
    pub phone_url: Option<String>,
    pub export_dir: PathBuf,
    pub preset: Preset,
    pub rx: Receiver<Incoming>,
    pub tx: Sender<Incoming>,
}

#[derive(Clone, Copy, PartialEq)]
struct CropKey {
    quad: Quad,
    preset: Preset,
}

#[derive(Default)]
struct Cache {
    photo: Option<TextureHandle>,
    crop: Option<(TextureHandle, CropKey, [u32; 2])>,
    thumb: Option<(TextureHandle, CropKey)>,
}

#[derive(Clone, Copy)]
struct Layout {
    /// Preview-pixel coordinates → view points.
    h: Projection,
    inv: Projection,
    crop: [Pos2; 4],
}

struct Drag {
    corner: usize,
    layout: Layout,
    pos: Pos2,
    grab_offset: Vec2,
}

enum Export {
    Running { done: usize, total: usize },
    Finished(Result<PathBuf, String>),
}

pub struct App {
    scans: Vec<Scan>,
    caches: HashMap<u32, Cache>,
    selected: usize,
    rx: Receiver<Incoming>,
    tx: Sender<Incoming>,
    qr: Option<TextureHandle>,
    show_qr: bool,
    status: String,
    drag: Option<Drag>,
    next_file_id: u32,
    preset: Preset,
    export_dir: PathBuf,
    export: Option<Arc<Mutex<Export>>>,
    pending_loads: usize,
    page_warning: Option<String>,
}

pub fn mismatch_text(phone: Option<u64>) -> String {
    let phone = phone.map_or("an older one".to_string(), |v| v.to_string());
    format!(
        "Phone page protocol {phone}, this app {}. Deploy docs/ to GitHub Pages and reload the page on the phone.",
        crate::net::PROTOCOL
    )
}

fn warning_banner(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new().fill(Color32::from_rgb(150, 30, 30)).inner_margin(8.0).corner_radius(4.0).show(ui, |ui| {
        ui.colored_label(Color32::WHITE, text);
    });
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: Options, pending_loads: usize) -> Self {
        let qr = opts.phone_url.as_deref().map(|url| qr_texture(&cc.egui_ctx, url));
        Self {
            scans: Vec::new(),
            caches: HashMap::new(),
            selected: 0,
            rx: opts.rx,
            tx: opts.tx,
            status: if opts.phone_url.is_some() { "connecting to relay…".into() } else { String::new() },
            qr,
            show_qr: false,
            drag: None,
            next_file_id: 100_000,
            preset: opts.preset,
            export_dir: opts.export_dir,
            export: None,
            pending_loads,
            page_warning: None,
        }
    }

    fn add_scan(&mut self, id: u32, name: String, path: PathBuf, prepared: Prepared) {
        let follow = self.scans.is_empty() || self.selected + 1 == self.scans.len();
        self.scans.push(Scan::new(id, name, path, prepared, self.preset));
        if follow {
            self.selected = self.scans.len() - 1;
        }
    }

    fn remove_scan(&mut self, idx: usize) {
        let s = self.scans.remove(idx);
        self.caches.remove(&s.id);
        if self.selected >= self.scans.len() && self.selected > 0 {
            self.selected -= 1;
        }
        self.drag = None;
    }

    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Incoming::Net(NetEvent::Status(s)) => self.status = s,
                Incoming::Net(NetEvent::Page { seq, path, prepared }) => {
                    self.status = format!("received page {seq}");
                    self.add_scan(seq, format!("Page {seq}"), path, prepared);
                }
                Incoming::Net(NetEvent::Deleted { seq }) => {
                    if let Some(i) = self.scans.iter().position(|s| s.id == seq) {
                        self.remove_scan(i);
                    }
                }
                Incoming::Net(NetEvent::PhoneDone) => self.status = "phone finished".into(),
                Incoming::Net(NetEvent::PageMismatch { phone }) => self.page_warning = Some(mismatch_text(phone)),
                Incoming::Loaded(path, result) => {
                    self.pending_loads = self.pending_loads.saturating_sub(1);
                    match result {
                        Ok(p) => {
                            let id = self.next_file_id;
                            self.next_file_id += 1;
                            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            self.add_scan(id, name, path, p);
                        }
                        Err(e) => self.status = format!("{e:#}"),
                    }
                }
            }
        }
    }

    pub fn load_files(tx: Sender<Incoming>, ctx: egui::Context, paths: Vec<PathBuf>) {
        std::thread::spawn(move || {
            use rayon::prelude::*;
            let results: Vec<_> = paths.into_par_iter().map(|p| {
                let r = scan::load_file(&p);
                (p, r)
            }).collect();
            for (p, r) in results {
                let _ = tx.send(Incoming::Loaded(p, r));
            }
            ctx.request_repaint();
        });
    }

    // ------------------------------------------------------------------ textures

    fn photo_texture(&mut self, ctx: &egui::Context, idx: usize) -> TextureId {
        let scan = &self.scans[idx];
        let cache = self.caches.entry(scan.id).or_default();
        cache
            .photo
            .get_or_insert_with(|| {
                let mut opts = TextureOptions::LINEAR;
                opts.mipmap_mode = Some(egui::TextureFilter::Linear);
                ctx.load_texture(format!("photo-{}", scan.id), rgb_image(&scan.preview), opts)
            })
            .id()
    }

    /// The processed, dewarped crop at (roughly) the size it is displayed.
    fn crop_texture(&mut self, ctx: &egui::Context, idx: usize, size_px: Vec2) -> TextureId {
        let scan = &self.scans[idx];
        let key = CropKey { quad: scan.quad, preset: scan.preset };
        let want = [size_px.x.max(1.0) as u32, size_px.y.max(1.0) as u32];
        let cache = self.caches.entry(scan.id).or_default();
        let stale = match &cache.crop {
            Some((_, k, have)) => {
                *k != key || (want[0] as f32 / have[0] as f32 - 1.0).abs() > 0.2 && have[0] < scan.preview.width().max(scan.preview.height())
            }
            None => true,
        };
        if stale {
            let img = scan.render_from(&scan.preview, want[0].max(want[1]) as f64);
            let tex = ctx.load_texture(format!("crop-{}", scan.id), rgb_image(&img), TextureOptions::LINEAR);
            cache.crop = Some((tex, key, want));
        }
        cache.crop.as_ref().unwrap().0.id()
    }

    fn thumb_texture(&mut self, ctx: &egui::Context, idx: usize) -> TextureHandle {
        let scan = &self.scans[idx];
        let key = CropKey { quad: scan.quad, preset: scan.preset };
        let cache = self.caches.entry(scan.id).or_default();
        if cache.thumb.as_ref().is_none_or(|(_, k)| *k != key) {
            let img = scan.render_from(&scan.small, 160.0);
            cache.thumb = Some((ctx.load_texture(format!("thumb-{}", scan.id), rgb_image(&img), TextureOptions::LINEAR), key));
        }
        cache.thumb.as_ref().unwrap().0.clone()
    }

    // ------------------------------------------------------------------ screens

    fn waiting_ui(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                let avail = ui.available_size();
                let side = (avail.y - 160.0).min(avail.x - 40.0).clamp(120.0, 520.0);
                ui.add_space(((avail.y - side - 120.0) / 2.0).max(10.0));
                if let Some(w) = &self.page_warning {
                    warning_banner(ui, w);
                }
                if let Some(qr) = &self.qr {
                    ui.heading("Scan with your phone");
                    ui.add_space(12.0);
                    ui.add(egui::Image::new(qr).fit_to_exact_size(vec2(side, side)));
                    ui.add_space(12.0);
                    ui.label(&self.status);
                } else if self.pending_loads > 0 {
                    ui.spinner();
                    ui.label("Loading…");
                } else {
                    ui.heading("Drop photos here");
                    if !self.status.is_empty() {
                        ui.label(&self.status);
                    }
                }
                ui.add_space(8.0);
                ui.weak("You can also drop photos onto this window.");
            });
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            let scan = &mut self.scans[self.selected];
            if ui.button("Rotate left").on_hover_text("Rotate left (Shift+R)").clicked() {
                scan.quad = geom::rotate(&scan.quad, false);
            }
            if ui.button("Rotate right").on_hover_text("Rotate right (R)").clicked() {
                scan.quad = geom::rotate(&scan.quad, true);
            }
            ui.separator();
            for (n, p) in Preset::ALL.into_iter().enumerate() {
                if ui.selectable_label(scan.preset == p, p.label()).on_hover_text(format!("Key {}", n + 1)).clicked() {
                    scan.preset = p;
                    self.preset = p;
                }
            }
            if ui.button("Apply to all").on_hover_text("Use this preset for every page").clicked() {
                let p = scan.preset;
                self.scans.iter_mut().for_each(|s| s.preset = p);
            }
            ui.separator();
            let scan = &mut self.scans[self.selected];
            if ui.button("Auto crop").on_hover_text("Detect the page again").clicked() {
                scan.quad = scan.auto_quad.unwrap_or(FULL);
            }
            if ui.button("Whole photo").clicked() {
                scan.quad = FULL;
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.export_ui(ui, &ctx);
                ui.separator();
                if self.qr.is_some() && ui.button("Phone QR").on_hover_text("Show the QR code again").clicked() {
                    self.show_qr = !self.show_qr;
                }
                ui.weak(&self.status);
            });
        });
    }

    fn export_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let state = self.export.as_ref().map(|e| match &*e.lock().unwrap() {
            Export::Running { done, total } => Err((*done, *total)),
            Export::Finished(r) => Ok(r.clone()),
        });
        match state {
            Some(Err((done, total))) => {
                ui.label(format!("Exporting {}/{}…", done + 1, total));
                ui.spinner();
                return;
            }
            Some(Ok(Ok(path))) => {
                if ui.button("Open").clicked() {
                    let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
                }
                ui.label(format!("Saved {}", path.display()));
            }
            Some(Ok(Err(e))) => {
                ui.colored_label(Color32::LIGHT_RED, format!("Export failed: {e}"));
            }
            None => {}
        }
        if ui.button("Export PDF").clicked() {
            let items: Vec<ExportItem> = self.scans.iter().map(ExportItem::from).collect();
            let out = self.export_dir.join(format!("scan-{}.pdf", chrono::Local::now().format("%Y-%m-%d_%H%M%S")));
            let state = Arc::new(Mutex::new(Export::Running { done: 0, total: items.len() }));
            self.export = Some(state.clone());
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let total = items.len();
                let progress = |done| {
                    *state.lock().unwrap() = Export::Running { done, total };
                    ctx.request_repaint();
                };
                let result = scan::export_pdf(&items, &out, progress).map(|_| out).map_err(|e| format!("{e:#}"));
                *state.lock().unwrap() = Export::Finished(result);
                ctx.request_repaint();
            });
        }
    }

    fn list_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            let n = self.scans.len();
            if ui.add_enabled(self.selected > 0, egui::Button::new("Up")).on_hover_text("Move up").clicked() {
                self.scans.swap(self.selected, self.selected - 1);
                self.selected -= 1;
            }
            if ui.add_enabled(self.selected + 1 < n, egui::Button::new("Down")).on_hover_text("Move down").clicked() {
                self.scans.swap(self.selected, self.selected + 1);
                self.selected += 1;
            }
            if ui.button("Remove").on_hover_text("Remove from the document (Del)").clicked() {
                self.remove_scan(self.selected);
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().show(ui, |ui| {
            for idx in 0..self.scans.len() {
                let thumb = self.thumb_texture(&ctx, idx);
                let selected = idx == self.selected;
                let label = format!("{}  {}", idx + 1, self.scans[idx].name);
                let button = egui::Button::image_and_text(egui::Image::new(&thumb).max_size(vec2(72.0, 96.0)), label).selected(selected);
                let resp = ui.add_sized([ui.available_width(), 100.0], button);
                if resp.clicked() {
                    self.selected = idx;
                    self.drag = None;
                }
                if selected && resp.changed() {
                    resp.scroll_to_me(None);
                }
            }
        });
    }

    fn keyboard(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.scans.is_empty() {
            return;
        }
        let n = self.scans.len();
        ctx.input(|i| {
            if i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::PageDown) {
                self.selected = (self.selected + 1).min(n - 1);
            }
            if i.key_pressed(Key::ArrowUp) || i.key_pressed(Key::PageUp) {
                self.selected = self.selected.saturating_sub(1);
            }
            let scan = &mut self.scans[self.selected];
            if i.key_pressed(Key::R) {
                scan.quad = geom::rotate(&scan.quad, !i.modifiers.shift);
            }
            for (k, p) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4].into_iter().zip(Preset::ALL) {
                if i.key_pressed(k) {
                    scan.preset = p;
                    self.preset = p;
                }
            }
        });
        if ctx.input(|i| i.key_pressed(Key::Delete)) {
            self.remove_scan(self.selected);
        }
    }

    // ------------------------------------------------------------------ editor

    fn layout(&self, rect: Rect) -> Option<Layout> {
        let scan = &self.scans[self.selected];
        let (pw, ph) = (scan.preview.width() as f64, scan.preview.height() as f64);
        let q = to_px(&scan.quad, pw, ph);
        let (ow, oh) = output_size(&q);
        let inner = rect.shrink2(vec2(rect.width() * MARGIN, rect.height() * MARGIN));
        let s = (inner.width() as f64 / ow).min(inner.height() as f64 / oh);
        let crop = Rect::from_center_size(inner.center(), vec2((ow * s) as f32, (oh * s) as f32));
        let dst = [crop.left_top(), crop.right_top(), crop.right_bottom(), crop.left_bottom()];
        let h = geom::projection(&q, &dst.map(|p| [p.x as f64, p.y as f64]))?;
        Some(Layout { inv: h.invert(), h, crop: dst })
    }

    fn editor_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::from_gray(22));
        if self.scans.is_empty() {
            return;
        }
        let idx = self.selected;
        let photo = self.photo_texture(&ctx, idx);
        let Some(layout) = self.drag.as_ref().map(|d| d.layout).or_else(|| self.layout(rect)) else { return };
        let (pw, ph) = (self.scans[idx].preview.width() as f64, self.scans[idx].preview.height() as f64);

        // The whole photo, warped with the same perspective as the crop.
        painter.add(Shape::mesh(photo_mesh(photo, &layout.h, pw, ph, |p| p)));

        let pointer = resp.interact_pointer_pos().or_else(|| resp.hover_pos());
        let mut corners = layout.crop;
        if let Some(d) = &self.drag {
            corners[d.corner] = d.pos;
        } else {
            // Dim the surroundings and show the processed crop on top.
            let c = Rect::from_min_max(layout.crop[0], layout.crop[2]);
            let dim = Color32::from_black_alpha(150);
            for r in [
                Rect::from_min_max(rect.min, pos2(rect.max.x, c.min.y)),
                Rect::from_min_max(pos2(rect.min.x, c.max.y), rect.max),
                Rect::from_min_max(pos2(rect.min.x, c.min.y), pos2(c.min.x, c.max.y)),
                Rect::from_min_max(pos2(c.max.x, c.min.y), pos2(rect.max.x, c.max.y)),
            ] {
                painter.rect_filled(r, 0.0, dim);
            }
            let tex = self.crop_texture(&ctx, idx, c.size() * ctx.pixels_per_point());
            painter.image(tex, c, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }

        // Dashed outline (dark underlay keeps it visible on light paper).
        let mut ring: Vec<Pos2> = corners.to_vec();
        ring.push(corners[0]);
        painter.add(Shape::line(ring.clone(), Stroke::new(3.0, Color32::from_black_alpha(120))));
        painter.extend(Shape::dashed_line(&ring, Stroke::new(1.5, Color32::WHITE), 8.0, 6.0));

        let hovered = if self.drag.is_none() { pointer.and_then(|p| nearest_corner(&corners, p)) } else { None };
        for (i, c) in corners.iter().enumerate() {
            let active = hovered == Some(i) || self.drag.as_ref().is_some_and(|d| d.corner == i);
            let r = if active { HANDLE_R + 3.0 } else { HANDLE_R };
            painter.circle(*c, r, Color32::from_rgba_unmultiplied(255, 255, 255, 60), Stroke::new(2.0, Color32::WHITE));
        }
        if hovered.is_some() {
            ctx.set_cursor_icon(CursorIcon::Grab);
        }

        // Interaction: drag a corner; the view stays frozen until release.
        if resp.drag_started() {
            if let Some(p) = pointer {
                if let Some(i) = nearest_corner(&layout.crop, p) {
                    self.drag = Some(Drag { corner: i, layout, pos: layout.crop[i], grab_offset: layout.crop[i] - p });
                }
            }
        }
        if let Some(d) = &mut self.drag {
            ctx.set_cursor_icon(CursorIcon::Grabbing);
            if let Some(p) = resp.interact_pointer_pos() {
                d.pos = rect.clamp(p + d.grab_offset);
            }
            draw_loupe(&painter, rect, photo, d, pw, ph);
        }
        if resp.drag_stopped() {
            if let Some(d) = self.drag.take() {
                let scan = &mut self.scans[idx];
                let (x, y) = d.layout.inv * (d.pos.x, d.pos.y);
                let mut q = scan.quad;
                q[d.corner] = [(x as f64 / pw).clamp(0.0, 1.0), (y as f64 / ph).clamp(0.0, 1.0)];
                if is_valid(&q) {
                    scan.quad = q;
                }
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() {
            self.pending_loads += dropped.len();
            App::load_files(self.tx.clone(), ctx.clone(), dropped);
        }

        if self.scans.is_empty() {
            self.waiting_ui(ui);
            return;
        }
        self.keyboard(&ctx);
        if self.scans.is_empty() {
            self.waiting_ui(ui);
            return;
        }
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            if let Some(w) = &self.page_warning {
                warning_banner(ui, w);
                ui.add_space(2.0);
            }
            self.toolbar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::left("scans").resizable(true).default_size(190.0).show(ui, |ui| self.list_ui(ui));
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| self.editor_ui(ui));

        if self.show_qr {
            if let Some(qr) = &self.qr {
                let mut open = true;
                egui::Window::new("Connect a phone").open(&mut open).resizable(false).show(&ctx, |ui| {
                    ui.add(egui::Image::new(qr).fit_to_exact_size(vec2(320.0, 320.0)));
                });
                self.show_qr = open;
            }
        }
    }
}

fn nearest_corner(corners: &[Pos2; 4], p: Pos2) -> Option<usize> {
    (0..4).filter(|&i| corners[i].distance(p) <= GRAB_R).min_by(|&a, &b| corners[a].distance(p).total_cmp(&corners[b].distance(p)))
}

/// A grid mesh of the photo mapped through `h`; `transform` is applied afterwards (used by the loupe).
///
/// Cells whose orientation flips lie beyond the horizon of the perspective and are skipped.
fn photo_mesh(tex: TextureId, h: &Projection, pw: f64, ph: f64, transform: impl Fn(Pos2) -> Pos2) -> Mesh {
    let mut mesh = Mesh::with_texture(tex);
    let n = GRID;
    let mut pos = Vec::with_capacity((n + 1) * (n + 1));
    for j in 0..=n {
        for i in 0..=n {
            let (u, v) = (i as f32 / n as f32, j as f32 / n as f32);
            let (x, y) = *h * (u * pw as f32, v * ph as f32);
            let ok = x.is_finite() && y.is_finite() && x.abs() < 1e5 && y.abs() < 1e5;
            pos.push(ok.then(|| pos2(x, y)));
            mesh.vertices.push(Vertex { pos: transform(pos2(x, y)), uv: pos2(u, v), color: Color32::WHITE });
        }
    }
    // The photo is mapped with positive orientation in front of the horizon (y points down,
    // corners go clockwise), so a cell with negative signed area is behind it.
    let cross = |a: Pos2, b: Pos2, c: Pos2| (b - a).x * (c - a).y - (b - a).y * (c - a).x;
    for j in 0..n {
        for i in 0..n {
            let id = |di: usize, dj: usize| (j + dj) * (n + 1) + i + di;
            let [a, b, c, d] = [id(0, 0), id(1, 0), id(1, 1), id(0, 1)];
            if let (Some(pa), Some(pb), Some(pc), Some(pd)) = (pos[a], pos[b], pos[c], pos[d]) {
                if cross(pa, pb, pc) > 0.0 && cross(pa, pc, pd) > 0.0 {
                    mesh.add_triangle(a as u32, b as u32, c as u32);
                    mesh.add_triangle(a as u32, c as u32, d as u32);
                }
            }
        }
    }
    mesh
}

/// Magnified view around the dragged corner, placed in the corner of the view away from it.
fn draw_loupe(painter: &egui::Painter, rect: Rect, photo: TextureId, d: &Drag, pw: f64, ph: f64) {
    let left = d.pos.x > rect.center().x;
    let top = d.pos.y > rect.center().y;
    let x = if left { rect.min.x + 12.0 } else { rect.max.x - 12.0 - LOUPE };
    let y = if top { rect.min.y + 12.0 } else { rect.max.y - 12.0 - LOUPE };
    let area = Rect::from_min_size(pos2(x, y), vec2(LOUPE, LOUPE));
    let p = painter.with_clip_rect(area);
    p.rect_filled(area, 0.0, Color32::from_gray(10));
    let center = area.center();
    let map = |q: Pos2| center + (q - d.pos) * LOUPE_ZOOM;
    p.add(Shape::mesh(photo_mesh(photo, &d.layout.h, pw, ph, map)));
    let mut corners = d.layout.crop;
    corners[d.corner] = d.pos;
    let prev = corners[(d.corner + 3) % 4];
    let next = corners[(d.corner + 1) % 4];
    for other in [prev, next] {
        p.extend(Shape::dashed_line(&[map(d.pos), map(other)], Stroke::new(1.5, Color32::WHITE), 6.0, 4.0));
    }
    p.line_segment([center - vec2(10.0, 0.0), center + vec2(10.0, 0.0)], Stroke::new(1.0, Color32::YELLOW));
    p.line_segment([center - vec2(0.0, 10.0), center + vec2(0.0, 10.0)], Stroke::new(1.0, Color32::YELLOW));
    painter.rect_stroke(area, 4.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Outside);
}

fn rgb_image(img: &image::RgbImage) -> ColorImage {
    ColorImage::from_rgb([img.width() as usize, img.height() as usize], img.as_raw())
}

fn qr_texture(ctx: &egui::Context, url: &str) -> TextureHandle {
    let code = qrcode::QrCode::new(url.as_bytes()).expect("URL fits in a QR code");
    let n = code.width();
    let quiet = 4;
    let size = n + 2 * quiet;
    let colors = code.to_colors();
    let mut img = ColorImage::filled([size, size], Color32::WHITE);
    for y in 0..n {
        for x in 0..n {
            if colors[y * n + x] == qrcode::Color::Dark {
                img[(x + quiet, y + quiet)] = Color32::BLACK;
            }
        }
    }
    ctx.load_texture("qr", img, TextureOptions::NEAREST)
}
