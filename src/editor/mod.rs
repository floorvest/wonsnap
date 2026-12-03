//! On-demand editor window: freeform board + annotation tools.
//!
//! The editor never performs network or disk I/O itself; it emits `EditorAction`s that the
//! app runs on the background tokio runtime.

pub mod board;
pub mod export;
pub mod tools;
pub mod ui;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use egui::{
    Align2, Color32, Event, FontId, Key, KeyboardShortcut, Modifiers, MouseWheelUnit, Pos2, Rect,
    Sense, Shape, Stroke, StrokeKind, TextureHandle, Vec2, pos2, vec2,
};
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Window, WindowId};

use self::board::{Board, CanvasItem, Handle, ItemId, arrow_geometry};
use self::tools::{Tool, ToolState};
use self::ui::{UiAction, UploadUi};
use crate::config::ExportFormat;
use crate::events::ProviderId;
use crate::gfx::{EguiWindow, to_color_image};

const ACCENT: Color32 = Color32::from_rgb(0x3d, 0x8b, 0xff);
const CANVAS_BG: Color32 = Color32::from_gray(38);
const STATUS_TTL: Duration = Duration::from_secs(6);
/// Largest side of a blur preview texture.
const BLUR_PREVIEW_MAX: f32 = 2048.0;

pub enum ExportTarget {
    Save(PathBuf),
    Upload(ProviderId),
}

pub enum EditorAction {
    Export {
        target: ExportTarget,
        format: ExportFormat,
    },
    LoadFiles(Vec<PathBuf>),
    CaptureRegion,
    OpenSettings,
    SelectUploader(ProviderId),
}

/// Export preferences mirrored from the app config.
#[derive(Clone, Debug)]
pub struct ExportPrefs {
    pub folder: PathBuf,
    pub format: ExportFormat,
    pub padding: u32,
}

struct BlurPreview {
    revision: u64,
    tex: Option<TextureHandle>,
}

pub struct Editor {
    win: EguiWindow,
    pub board: Board,
    tools: ToolState,
    pub upload: UploadUi,
    pub prefs: ExportPrefs,
    textures: HashMap<usize, TextureHandle>,
    blur_cache: HashMap<ItemId, BlurPreview>,
    canvas_rect: Rect,
    modifiers: ModifiersState,
    hovering_files: bool,
    pending_frame: Option<ItemId>,
    status: Option<(String, Instant)>,
    actions: Vec<EditorAction>,
    clipboard: Option<arboard::Clipboard>,
}

impl Editor {
    pub fn open(el: &ActiveEventLoop, prefs: ExportPrefs, upload: UploadUi) -> Result<Self> {
        let (icon_rgba, icon_size) = crate::platform::tray::render_icon(64);
        let attrs = Window::default_attributes()
            .with_title("Wonsnap")
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 820.0))
            .with_min_inner_size(winit::dpi::LogicalSize::new(720.0, 420.0))
            .with_window_icon(winit::window::Icon::from_rgba(icon_rgba, icon_size, icon_size).ok());
        let win = EguiWindow::new(el, attrs, [0.15, 0.15, 0.15, 1.0])?;
        win.ctx.set_visuals(egui::Visuals::dark());
        let editor = Self {
            win,
            board: Board::new(),
            tools: ToolState::default(),
            upload,
            prefs,
            textures: HashMap::new(),
            blur_cache: HashMap::new(),
            canvas_rect: Rect::NOTHING,
            modifiers: ModifiersState::empty(),
            hovering_files: false,
            pending_frame: None,
            status: None,
            actions: Vec::new(),
            clipboard: None,
        };
        editor.focus();
        Ok(editor)
    }

    pub fn id(&self) -> WindowId {
        self.win.id()
    }

    pub fn focus(&self) {
        self.win.window.set_visible(true);
        self.win.window.set_minimized(false);
        crate::platform::activate_app();
        self.win.window.focus_window();
        self.win.window.request_redraw();
    }

    pub fn set_visible(&self, visible: bool) {
        self.win.window.set_visible(visible);
    }

    pub fn is_visible(&self) -> bool {
        self.win.window.is_visible().unwrap_or(true)
    }

    pub fn next_repaint(&self) -> Option<Instant> {
        self.win.next_repaint()
    }

    pub fn poll_repaint(&mut self, now: Instant) {
        self.win.poll_repaint(now);
    }

    pub fn request_redraw(&self) {
        self.win.window.request_redraw();
    }

    pub fn take_actions(&mut self) -> Vec<EditorAction> {
        std::mem::take(&mut self.actions)
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
        self.request_redraw();
    }

    /// Pixels per world unit of this window (used when the board has no images).
    pub fn pixels_per_point(&self) -> f32 {
        self.win.window.scale_factor() as f32
    }

    /// A cheap clone of the scene graph for background export.
    pub fn snapshot(&self) -> Vec<CanvasItem> {
        self.board.items.clone()
    }

    /// Add an image at its natural on-screen size and bring it into view.
    pub fn add_image(&mut self, img: image::RgbaImage) {
        let ppp = self.pixels_per_point();
        let id = self.board.add_image(img, 1.0 / ppp, None);
        self.tools.set_tool(&mut self.board, Tool::Select);
        self.board.selected = Some(id);
        self.pending_frame = Some(id);
        self.request_redraw();
    }

    /// Returns `true` when the window should be closed.
    pub fn window_event(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CloseRequested => return true,
            WindowEvent::RedrawRequested => {
                self.redraw();
                return false;
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event: k, .. } => {
                // egui turns Cmd/Ctrl+V into a *text* paste event only; catch images here.
                let cmd = if cfg!(target_os = "macos") {
                    self.modifiers.super_key()
                } else {
                    self.modifiers.control_key()
                };
                if k.state.is_pressed()
                    && cmd
                    && k.physical_key == PhysicalKey::Code(KeyCode::KeyV)
                    && !self.win.ctx.wants_keyboard_input()
                {
                    self.paste_image();
                }
            }
            WindowEvent::HoveredFile(_) => {
                self.hovering_files = true;
                self.request_redraw();
            }
            WindowEvent::HoveredFileCancelled => {
                self.hovering_files = false;
                self.request_redraw();
            }
            WindowEvent::DroppedFile(path) => {
                self.hovering_files = false;
                self.actions
                    .push(EditorAction::LoadFiles(vec![path.clone()]));
            }
            _ => {}
        }
        self.win.on_event(event);
        false
    }

    fn paste_image(&mut self) {
        let Some(cb) = self.clipboard() else { return };
        match cb.get_image() {
            Ok(data) => {
                let img = image::RgbaImage::from_raw(
                    data.width as u32,
                    data.height as u32,
                    data.bytes.into_owned(),
                );
                match img {
                    Some(img) => {
                        self.add_image(img);
                        self.set_status("Pasted image from clipboard");
                    }
                    None => self.set_status("Clipboard image has an unexpected format"),
                }
            }
            Err(arboard::Error::ContentNotAvailable) => {
                self.set_status("No image on the clipboard");
            }
            Err(e) => self.set_status(format!("Paste failed: {e}")),
        }
    }

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }

    // -----------------------------------------------------------------------------------
    // Frame
    // -----------------------------------------------------------------------------------

    fn redraw(&mut self) {
        if self
            .status
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed() > STATUS_TTL)
        {
            self.status = None;
        }
        self.refresh_blur_previews();

        let mut ui_actions = Vec::new();
        let Self {
            win,
            board,
            tools,
            upload,
            textures,
            blur_cache,
            canvas_rect,
            hovering_files,
            pending_frame,
            status,
            ..
        } = self;
        let max_side = win.max_texture_side();

        win.redraw(|ctx| {
            egui::TopBottomPanel::top("toolbar")
                .frame(egui::Frame::side_top_panel(&ctx.style()).inner_margin(6.0))
                .show(ctx, |ui| {
                    ui_actions.extend(ui::toolbar(ui, board, tools, upload));
                });
            egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
                ui::status_bar(ui, status.as_ref().map(|(s, _)| s.as_str()), board);
            });
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(CANVAS_BG))
                .show(ctx, |ui| {
                    let (rect, resp) =
                        ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
                    *canvas_rect = rect;
                    board.camera.screen_origin = rect.min;

                    if let Some(id) = pending_frame.take()
                        && let Some(item) = board.get(id) {
                            let r = item.geom_rect();
                            board.camera.fit(r, rect.size(), 40.0);
                        }

                    let typing = ctx.wants_keyboard_input();
                    let space_down = !typing && ctx.input(|i| i.key_down(Key::Space));
                    handle_zoom_and_scroll(ctx, &resp, board, rect);
                    tools.handle_canvas(board, ui, &resp, space_down);

                    // Sync GPU textures for images (keyed by pixel buffer identity).
                    for item in &mut board.items {
                        if let CanvasItem::Image { raw, texture, .. } = item {
                            let key = Arc::as_ptr(raw) as usize;
                            let tex = textures.entry(key).or_insert_with(|| {
                                ctx.load_texture(
                                    format!("img-{key:x}"),
                                    to_color_image(raw, max_side),
                                    egui::TextureOptions::LINEAR,
                                )
                            });
                            if texture.is_none() {
                                *texture = Some(tex.clone());
                            }
                        }
                    }
                    textures.retain(|k, _| {
                        board.items.iter().any(|i| {
                            matches!(i, CanvasItem::Image { raw, .. } if Arc::as_ptr(raw) as usize == *k)
                        })
                    });

                    let painter = ui.painter_at(rect);
                    paint_grid(&painter, rect, &board.camera);
                    paint_items(&painter, board, tools, blur_cache);
                    paint_selection(&painter, board, tools);

                    if board.items.is_empty() {
                        painter.text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            "Paste an image (Ctrl/Cmd+V), drop files here,\n\
                             or use 📷 Capture to grab a region of the screen",
                            FontId::proportional(16.0),
                            Color32::from_gray(140),
                        );
                    }
                    if *hovering_files {
                        painter.rect_filled(rect.shrink(8.0), 12.0, ACCENT.gamma_multiply(0.15));
                        painter.rect_stroke(
                            rect.shrink(8.0),
                            12.0,
                            Stroke::new(2.0, ACCENT),
                            StrokeKind::Inside,
                        );
                        painter.text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            "Drop images to add them to the board",
                            FontId::proportional(20.0),
                            Color32::WHITE,
                        );
                    }
                });

            text_editor(ctx, board, tools);
            if !ctx.wants_keyboard_input() {
                ui_actions.extend(shortcuts(ctx, board, tools));
            }
        });

        if !ui_actions.is_empty() {
            for a in ui_actions {
                self.process(a);
            }
            self.request_redraw();
        }
    }

    fn refresh_blur_previews(&mut self) {
        let ids: Vec<ItemId> = self
            .board
            .items
            .iter()
            .filter(|i| matches!(i, CanvasItem::Blur { .. }))
            .map(CanvasItem::id)
            .collect();
        self.blur_cache.retain(|id, _| ids.contains(id));
        if self.tools.is_dragging() {
            return; // recompute once the interaction ends
        }
        let rev = self.board.revision();
        let ppp = self.pixels_per_point();
        for (idx, item) in self.board.items.iter().enumerate() {
            let CanvasItem::Blur {
                id,
                rect,
                pixel_size,
            } = item
            else {
                continue;
            };
            if self.blur_cache.get(id).is_some_and(|c| c.revision == rev) {
                continue;
            }
            let below = &self.board.items[..idx];
            let mut scale = export::native_scale(below, ppp);
            let longest = rect.width().max(rect.height()) * scale;
            if longest > BLUR_PREVIEW_MAX {
                scale *= BLUR_PREVIEW_MAX / longest;
            }
            let tex = export::blur_preview(below, *rect, *pixel_size, scale).map(|img| {
                self.win.ctx.load_texture(
                    format!("blur-{id}"),
                    egui::ColorImage::from_rgba_unmultiplied(
                        [img.width() as usize, img.height() as usize],
                        img.as_raw(),
                    ),
                    egui::TextureOptions::NEAREST,
                )
            });
            self.blur_cache
                .insert(*id, BlurPreview { revision: rev, tex });
        }
    }

    fn process(&mut self, action: UiAction) {
        match action {
            UiAction::Undo => {
                self.tools.finish_text(&mut self.board);
                self.board.undo();
            }
            UiAction::Redo => {
                self.tools.finish_text(&mut self.board);
                self.board.redo();
            }
            UiAction::Delete => {
                self.tools.editing_text = None;
                self.board.delete_selected();
            }
            UiAction::BringForward => self.with_selected(Board::bring_forward),
            UiAction::SendBackward => self.with_selected(Board::send_backward),
            UiAction::BringToFront => self.with_selected(Board::bring_to_front),
            UiAction::SendToBack => self.with_selected(Board::send_to_back),
            UiAction::ZoomFit => {
                if let Some(b) = self.board.content_bounds() {
                    self.board.camera.fit(b, self.canvas_rect.size(), 40.0);
                }
            }
            UiAction::Zoom100 => {
                let c = self.canvas_rect.center();
                let z = self.board.camera.zoom;
                self.board.camera.zoom_at(c, 1.0 / z);
            }
            UiAction::Copy => self.copy_to_clipboard(),
            UiAction::Save => self.save_dialog(),
            UiAction::Upload => {
                if self.upload.busy {
                    return;
                }
                match self.upload.selected_info() {
                    Some(p) if p.ready => {
                        let id = p.id;
                        self.tools.finish_text(&mut self.board);
                        self.actions.push(EditorAction::Export {
                            target: ExportTarget::Upload(id),
                            format: self.prefs.format,
                        });
                    }
                    _ => self.set_status("Connect a cloud provider in Settings first"),
                }
            }
            UiAction::SelectUploader(id) => {
                self.upload.selected = Some(id);
                self.actions.push(EditorAction::SelectUploader(id));
            }
            UiAction::AddImage => {
                let files = rfd::FileDialog::new()
                    .set_title("Add images to board")
                    .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                    .pick_files();
                if let Some(files) = files {
                    self.actions.push(EditorAction::LoadFiles(files));
                }
                self.focus();
            }
            UiAction::NewCapture => self.actions.push(EditorAction::CaptureRegion),
            UiAction::Settings => self.actions.push(EditorAction::OpenSettings),
        }
    }

    fn with_selected(&mut self, f: impl FnOnce(&mut Board, ItemId)) {
        if let Some(id) = self.board.selected {
            f(&mut self.board, id);
        }
    }

    fn copy_to_clipboard(&mut self) {
        self.tools.finish_text(&mut self.board);
        let ppp = self.pixels_per_point();
        let Some(img) = export::flatten(&self.board.items, self.prefs.padding, ppp) else {
            return;
        };
        let (w, h) = img.dimensions();
        let data = arboard::ImageData {
            width: w as usize,
            height: h as usize,
            bytes: img.into_raw().into(),
        };
        let result = self.clipboard().map(|cb| cb.set_image(data));
        match result {
            Some(Ok(())) => self.set_status(format!("Copied {w}×{h} image to clipboard")),
            Some(Err(e)) => self.set_status(format!("Copy failed: {e}")),
            None => self.set_status("Clipboard unavailable"),
        }
    }

    fn save_dialog(&mut self) {
        self.tools.finish_text(&mut self.board);
        let default = self.prefs.format;
        let name = format!(
            "wonsnap-{}.{}",
            chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"),
            default.extension()
        );
        let _ = std::fs::create_dir_all(&self.prefs.folder);
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save image")
            .set_directory(&self.prefs.folder)
            .set_file_name(&name);
        // Default format first so it's preselected.
        let mut formats = ExportFormat::ALL.to_vec();
        formats.sort_by_key(|f| *f != default);
        for f in formats {
            let exts: &[&str] = match f {
                ExportFormat::Jpeg => &["jpg", "jpeg"],
                other => &[other.extension()],
            };
            dialog = dialog.add_filter(f.label(), exts);
        }
        let picked = dialog.save_file();
        self.focus();
        let Some(mut path) = picked else { return };
        let format = match path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("png") => ExportFormat::Png,
            Some("jpg" | "jpeg") => ExportFormat::Jpeg,
            Some("webp") => ExportFormat::Webp,
            _ => {
                path.set_extension(default.extension());
                default
            }
        };
        self.actions.push(EditorAction::Export {
            target: ExportTarget::Save(path),
            format,
        });
    }
}

// ---------------------------------------------------------------------------------------
// Input helpers
// ---------------------------------------------------------------------------------------

fn handle_zoom_and_scroll(
    ctx: &egui::Context,
    resp: &egui::Response,
    board: &mut Board,
    rect: Rect,
) {
    if !resp.hovered() && !resp.dragged() {
        return;
    }
    let (zoom, wheels, pointer) = ctx.input(|i| {
        let wheels: Vec<(MouseWheelUnit, Vec2)> = i
            .events
            .iter()
            .filter_map(|e| match e {
                Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if !modifiers.ctrl && !modifiers.command => Some((*unit, *delta)),
                _ => None,
            })
            .collect();
        (i.zoom_delta(), wheels, i.pointer.hover_pos())
    });
    let anchor = pointer.unwrap_or(rect.center());
    if zoom != 1.0 {
        board.camera.zoom_at(anchor, zoom);
    }
    for (unit, delta) in wheels {
        match unit {
            // Classic mouse wheel: zoom toward the cursor.
            MouseWheelUnit::Line => board.camera.zoom_at(anchor, 1.15f32.powf(delta.y)),
            // Trackpad two-finger scroll: pan.
            MouseWheelUnit::Point => board.camera.pan(delta),
            MouseWheelUnit::Page => board.camera.pan(delta * rect.height()),
        }
    }
}

fn shortcuts(ctx: &egui::Context, board: &mut Board, tools: &mut ToolState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let cmd = Modifiers::COMMAND;
    let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;
    ctx.input_mut(|i| {
        let mut sc = |m: Modifiers, k: Key| i.consume_shortcut(&KeyboardShortcut::new(m, k));
        if sc(cmd_shift, Key::Z) || sc(cmd, Key::Y) {
            out.push(UiAction::Redo);
        } else if sc(cmd, Key::Z) {
            out.push(UiAction::Undo);
        }
        for (k, a) in [
            (Key::S, UiAction::Save),
            (Key::U, UiAction::Upload),
            (Key::O, UiAction::AddImage),
            (Key::Num0, UiAction::Zoom100),
            (Key::Num1, UiAction::ZoomFit),
        ] {
            if sc(cmd, k) {
                out.push(a);
            }
        }
        if sc(Modifiers::NONE, Key::Delete) || sc(Modifiers::NONE, Key::Backspace) {
            out.push(UiAction::Delete);
        }
        if sc(Modifiers::NONE, Key::Escape) {
            board.selected = None;
        }
        for t in Tool::ALL {
            if sc(Modifiers::NONE, t.shortcut()) {
                tools.set_tool(board, t);
            }
        }
        if i.events.iter().any(|e| matches!(e, Event::Copy)) {
            out.push(UiAction::Copy);
        }
    });

    // Arrow keys nudge the selection (Shift = 10 units).
    if let Some(id) = board.selected {
        let (d, shift) = ctx.input(|i| {
            let mut d = Vec2::ZERO;
            for (k, v) in [
                (Key::ArrowLeft, vec2(-1.0, 0.0)),
                (Key::ArrowRight, vec2(1.0, 0.0)),
                (Key::ArrowUp, vec2(0.0, -1.0)),
                (Key::ArrowDown, vec2(0.0, 1.0)),
            ] {
                if i.key_pressed(k) {
                    d += v;
                }
            }
            (d, i.modifiers.shift)
        });
        if d != Vec2::ZERO {
            board.checkpoint();
            if let Some(item) = board.get_mut(id) {
                item.translate(d * if shift { 10.0 } else { 1.0 });
            }
        }
    }
    out
}

/// Inline text editing: a frameless `TextEdit` placed exactly over the text item.
fn text_editor(ctx: &egui::Context, board: &mut Board, tools: &mut ToolState) {
    let Some(id) = tools.editing_text else { return };
    let Some(CanvasItem::Text {
        pos,
        content,
        font_size,
        color,
        ..
    }) = board.get(id).cloned()
    else {
        tools.editing_text = None;
        return;
    };
    let zoom = board.camera.zoom;
    let screen_pos = board.camera.world_to_screen(pos);
    let mut text = content.clone();
    let width = (export::measure_text(&format!("{text}MM"), font_size).x * zoom).max(40.0);

    let resp = egui::Area::new(egui::Id::new(("text-edit", id)))
        .fixed_pos(screen_pos)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let r = ui.add(
                egui::TextEdit::multiline(&mut text)
                    .font(FontId::proportional(font_size * zoom))
                    .text_color(color)
                    .frame(false)
                    .margin(Vec2::ZERO)
                    .desired_rows(1)
                    .desired_width(width)
                    .hint_text("Type…"),
            );
            ui.painter().rect_stroke(
                r.rect.expand(3.0),
                2.0,
                Stroke::new(1.0, ACCENT),
                StrokeKind::Outside,
            );
            r
        })
        .inner;

    if tools.focus_text {
        resp.request_focus();
        tools.focus_text = false;
    }
    if text != content
        && let Some(CanvasItem::Text { content, .. }) = board.get_mut(id)
    {
        *content = text;
    }
    if resp.lost_focus() {
        tools.finish_text(board);
    }
}

// ---------------------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------------------

fn paint_grid(painter: &egui::Painter, rect: Rect, cam: &board::Camera) {
    let mut spacing = 32.0;
    while spacing * cam.zoom < 16.0 {
        spacing *= 2.0;
    }
    let tl = cam.screen_to_world(rect.min);
    let br = cam.screen_to_world(rect.max);
    let color = Color32::from_gray(58);
    let r = (1.2 * cam.zoom.sqrt()).clamp(0.8, 1.6);
    let mut x = (tl.x / spacing).floor() * spacing;
    while x <= br.x {
        let mut y = (tl.y / spacing).floor() * spacing;
        while y <= br.y {
            painter.circle_filled(cam.world_to_screen(pos2(x, y)), r, color);
            y += spacing;
        }
        x += spacing;
    }
}

fn paint_items(
    painter: &egui::Painter,
    board: &Board,
    tools: &ToolState,
    blur_cache: &HashMap<ItemId, BlurPreview>,
) {
    let cam = &board.camera;
    let z = cam.zoom;
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    for item in &board.items {
        match item {
            CanvasItem::Image { texture, rect, .. } => {
                let r = cam.rect_to_screen(*rect);
                match texture {
                    Some(t) => painter.image(t.id(), r, uv, Color32::WHITE),
                    None => painter.rect_filled(r, 0.0, Color32::from_gray(60)),
                };
            }
            CanvasItem::Rect {
                rect,
                color,
                stroke_width,
                filled,
                ..
            } => {
                let r = cam.rect_to_screen(*rect);
                if *filled {
                    painter.rect_filled(r, 0.0, *color);
                } else {
                    painter.rect_stroke(
                        r,
                        0.0,
                        Stroke::new(stroke_width * z, *color),
                        StrokeKind::Middle,
                    );
                }
            }
            CanvasItem::Ellipse {
                rect,
                color,
                stroke_width,
                filled,
                ..
            } => {
                let r = cam.rect_to_screen(*rect);
                let radius = r.size() / 2.0;
                painter.add(if *filled {
                    Shape::ellipse_filled(r.center(), radius, *color)
                } else {
                    Shape::ellipse_stroke(r.center(), radius, Stroke::new(stroke_width * z, *color))
                });
            }
            CanvasItem::Arrow {
                start,
                end,
                color,
                stroke_width,
                ..
            } => {
                let (shaft_end, head) = arrow_geometry(*start, *end, *stroke_width);
                let s = cam.world_to_screen(*start);
                let e = cam.world_to_screen(shaft_end);
                let w = stroke_width * z;
                painter.line_segment([s, e], Stroke::new(w, *color));
                painter.circle_filled(s, w / 2.0, *color); // round cap
                painter.add(Shape::convex_polygon(
                    head.iter().map(|p| cam.world_to_screen(*p)).collect(),
                    *color,
                    Stroke::NONE,
                ));
            }
            CanvasItem::Freehand {
                points,
                color,
                stroke_width,
                ..
            } => {
                let w = stroke_width * z;
                let pts: Vec<Pos2> = points.iter().map(|p| cam.world_to_screen(*p)).collect();
                match pts.as_slice() {
                    [] => {}
                    [p] => {
                        painter.circle_filled(*p, w / 2.0, *color);
                    }
                    _ => {
                        // Round caps/joins approximation.
                        for p in [pts[0], *pts.last().expect("non-empty")] {
                            painter.circle_filled(p, w / 2.0, *color);
                        }
                        painter.add(Shape::line(pts, Stroke::new(w, *color)));
                    }
                }
            }
            CanvasItem::Text {
                id,
                pos,
                content,
                font_size,
                color,
            } => {
                if tools.editing_text != Some(*id) {
                    painter.text(
                        cam.world_to_screen(*pos),
                        Align2::LEFT_TOP,
                        content,
                        FontId::proportional(font_size * z),
                        *color,
                    );
                }
            }
            CanvasItem::Blur { id, rect, .. } => {
                let r = cam.rect_to_screen(*rect);
                match blur_cache.get(id).and_then(|c| c.tex.as_ref()) {
                    Some(t) if !tools.is_dragging() => {
                        painter.image(t.id(), r, uv, Color32::WHITE);
                    }
                    _ => {
                        painter.rect_filled(r, 0.0, Color32::from_black_alpha(120));
                        painter.rect_stroke(
                            r,
                            0.0,
                            Stroke::new(1.0, Color32::from_white_alpha(120)),
                            StrokeKind::Inside,
                        );
                        if r.width() > 60.0 && r.height() > 20.0 {
                            painter.text(
                                r.center(),
                                Align2::CENTER_CENTER,
                                "pixelate",
                                FontId::proportional(12.0),
                                Color32::from_white_alpha(160),
                            );
                        }
                    }
                }
            }
        }
    }
}

fn paint_selection(painter: &egui::Painter, board: &Board, tools: &ToolState) {
    let Some(item) = board.selected_item() else {
        return;
    };
    if tools.editing_text == Some(item.id()) {
        return;
    }
    let r = board.camera.rect_to_screen(item.geom_rect());
    painter.rect_stroke(
        r.expand(1.0),
        0.0,
        Stroke::new(1.0, ACCENT),
        StrokeKind::Outside,
    );
    if tools.tool == Tool::Select {
        for h in Handle::ALL {
            let hr = Rect::from_center_size(h.pos(r), Vec2::splat(8.0));
            painter.rect_filled(hr, 1.5, Color32::WHITE);
            painter.rect_stroke(hr, 1.5, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
        }
    }
}
