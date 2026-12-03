//! Editor chrome: top toolbar (tools, style, layers, export) and bottom status bar.

use egui::{Color32, Pos2, Rect, Sense, Shape, Stroke, Ui, color_picker::Alpha, pos2, vec2};

use super::board::{Board, CanvasItem};
use super::tools::{Tool, ToolState};
use crate::events::ProviderId;

pub const PALETTE: [Color32; 8] = [
    Color32::from_rgb(0xff, 0x3b, 0x30),
    Color32::from_rgb(0xff, 0x95, 0x00),
    Color32::from_rgb(0xff, 0xd6, 0x0a),
    Color32::from_rgb(0x34, 0xc7, 0x59),
    Color32::from_rgb(0x0a, 0x84, 0xff),
    Color32::from_rgb(0xbf, 0x5a, 0xf2),
    Color32::from_rgb(0x1c, 0x1c, 0x1e),
    Color32::WHITE,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    NewCapture,
    AddImage,
    Undo,
    Redo,
    Delete,
    BringForward,
    SendBackward,
    BringToFront,
    SendToBack,
    ZoomFit,
    Zoom100,
    Copy,
    Save,
    Upload,
    SelectUploader(ProviderId),
    Settings,
}

#[derive(Debug, Clone)]
pub struct ProviderInfo {
    pub id: ProviderId,
    pub name: &'static str,
    pub ready: bool,
}

/// Upload-related state the app pushes into the editor.
#[derive(Debug, Clone, Default)]
pub struct UploadUi {
    pub providers: Vec<ProviderInfo>,
    pub selected: Option<ProviderId>,
    pub busy: bool,
}

impl UploadUi {
    pub fn selected_info(&self) -> Option<&ProviderInfo> {
        self.selected
            .and_then(|id| self.providers.iter().find(|p| p.id == id))
    }
}

pub fn toolbar(
    ui: &mut Ui,
    board: &mut Board,
    tools: &mut ToolState,
    upload: &UploadUi,
) -> Vec<UiAction> {
    let mut actions = Vec::new();
    let has_sel = board.selected.is_some();
    let has_content = !board.items.is_empty();

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;

        if ui
            .button("📷 Capture")
            .on_hover_text("Capture a new region and add it to this board")
            .clicked()
        {
            actions.push(UiAction::NewCapture);
        }
        if ui
            .button("🖼 Add Image")
            .on_hover_text("Add images from disk (or drag & drop / paste)")
            .clicked()
        {
            actions.push(UiAction::AddImage);
        }
        ui.separator();

        // ---- tools ----------------------------------------------------------------------
        for tool in Tool::ALL {
            let selected = tools.tool == tool;
            let resp = tool_button(ui, tool, selected).on_hover_text(format!(
                "{} ({:?})",
                tool.label(),
                tool.shortcut()
            ));
            if resp.clicked() {
                tools.set_tool(board, tool);
            }
        }
        ui.separator();

        // ---- style ----------------------------------------------------------------------
        let sel_kind = board.selected_item().map(kind_of);
        let mut color = tools.color;
        for c in PALETTE {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
            let stroke = if color == c {
                egui::Stroke::new(2.0, ui.visuals().strong_text_color())
            } else {
                egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
            };
            ui.painter().circle(rect.center(), 7.5, c, stroke);
            if resp
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                color = c;
            }
        }
        egui::widgets::color_picker::color_edit_button_srgba(ui, &mut color, Alpha::OnlyBlend);
        if color != tools.color {
            tools.color = color;
            apply_to_selection(board, |item| item.set_color(color));
        }

        let show_stroke = matches!(
            sel_kind.unwrap_or(Kind::from(tools.tool)),
            Kind::Stroke | Kind::Shape
        );
        if show_stroke {
            let mut w = tools.stroke_width;
            let resp = ui
                .add(
                    egui::Slider::new(&mut w, 1.0..=32.0)
                        .step_by(1.0)
                        .suffix(" px"),
                )
                .on_hover_text("Stroke width");
            if resp.changed() {
                tools.stroke_width = w;
                apply_slider(board, &resp, |item| item.set_stroke_width(w));
            }
        }
        if matches!(sel_kind.unwrap_or(Kind::from(tools.tool)), Kind::Shape) {
            let mut filled = tools.filled;
            if ui.checkbox(&mut filled, "Fill").changed() {
                tools.filled = filled;
                apply_to_selection(board, |item| {
                    if let CanvasItem::Rect { filled: f, .. }
                    | CanvasItem::Ellipse { filled: f, .. } = item
                    {
                        *f = filled;
                    }
                });
            }
        }
        if matches!(sel_kind.unwrap_or(Kind::from(tools.tool)), Kind::Text) {
            let mut size = tools.font_size;
            let resp = ui
                .add(
                    egui::Slider::new(&mut size, 8.0..=128.0)
                        .step_by(1.0)
                        .suffix(" pt"),
                )
                .on_hover_text("Font size");
            if resp.changed() {
                tools.font_size = size;
                apply_slider(board, &resp, |item| {
                    if let CanvasItem::Text { font_size, .. } = item {
                        *font_size = size;
                    }
                });
            }
        }
        if matches!(sel_kind.unwrap_or(Kind::from(tools.tool)), Kind::Blur) {
            let mut px = tools.pixel_size;
            let resp = ui
                .add(egui::Slider::new(&mut px, 2..=64).suffix(" px"))
                .on_hover_text("Pixelation block size");
            if resp.changed() {
                tools.pixel_size = px;
                apply_slider(board, &resp, |item| {
                    if let CanvasItem::Blur { pixel_size, .. } = item {
                        *pixel_size = px;
                    }
                });
            }
        }
        ui.separator();

        // ---- history & layers -----------------------------------------------------------
        if ui
            .add_enabled(board.can_undo(), egui::Button::new("Undo"))
            .on_hover_text("Undo (Ctrl/Cmd+Z)")
            .clicked()
        {
            actions.push(UiAction::Undo);
        }
        if ui
            .add_enabled(board.can_redo(), egui::Button::new("Redo"))
            .on_hover_text("Redo (Ctrl/Cmd+Shift+Z)")
            .clicked()
        {
            actions.push(UiAction::Redo);
        }
        for (label, tip, action) in [
            ("⏫", "Bring to front", UiAction::BringToFront),
            ("⬆", "Bring forward", UiAction::BringForward),
            ("⬇", "Send backward", UiAction::SendBackward),
            ("⏬", "Send to back", UiAction::SendToBack),
            ("🗑", "Delete (Del/Backspace)", UiAction::Delete),
        ] {
            if ui
                .add_enabled(has_sel, egui::Button::new(label))
                .on_hover_text(tip)
                .clicked()
            {
                actions.push(action);
            }
        }
        ui.separator();

        // ---- zoom -----------------------------------------------------------------------
        let zoom_label = format!("{:.0}%", board.camera.zoom * 100.0);
        ui.menu_button(zoom_label, |ui| {
            if ui.button("Zoom to fit  (Ctrl/Cmd+1)").clicked() {
                actions.push(UiAction::ZoomFit);
                ui.close_menu();
            }
            if ui.button("Actual size  (Ctrl/Cmd+0)").clicked() {
                actions.push(UiAction::Zoom100);
                ui.close_menu();
            }
        });
        ui.separator();

        // ---- export ---------------------------------------------------------------------
        if ui
            .add_enabled(has_content, egui::Button::new("📋 Copy"))
            .on_hover_text("Copy image to clipboard (Ctrl/Cmd+C)")
            .clicked()
        {
            actions.push(UiAction::Copy);
        }
        if ui
            .add_enabled(has_content, egui::Button::new("💾 Save"))
            .on_hover_text("Save to disk (Ctrl/Cmd+S)")
            .clicked()
        {
            actions.push(UiAction::Save);
        }

        let ready = upload.selected_info().is_some_and(|p| p.ready);
        if upload.busy {
            ui.add(egui::Spinner::new());
            ui.label("Uploading…");
        } else {
            let tip = match upload.selected_info() {
                Some(p) if p.ready => {
                    format!("Upload to {} and copy the link (Ctrl/Cmd+U)", p.name)
                }
                Some(p) => format!("{} is not connected yet — open Settings", p.name),
                None => "Choose a cloud provider in Settings".to_owned(),
            };
            if ui
                .add_enabled(
                    has_content && ready,
                    egui::Button::new("☁ Upload & Copy Link"),
                )
                .on_hover_text(tip)
                .on_disabled_hover_text(if has_content {
                    "Connect a cloud provider in Settings first"
                } else {
                    "Nothing to upload yet"
                })
                .clicked()
            {
                actions.push(UiAction::Upload);
            }
        }
        let current = upload.selected_info().map_or("No provider", |p| p.name);
        egui::ComboBox::from_id_salt("uploader")
            .selected_text(current)
            .width(120.0)
            .show_ui(ui, |ui| {
                for p in &upload.providers {
                    let label = if p.ready {
                        p.name.to_owned()
                    } else {
                        format!("{} (not connected)", p.name)
                    };
                    if ui
                        .selectable_label(upload.selected == Some(p.id), label)
                        .clicked()
                    {
                        actions.push(UiAction::SelectUploader(p.id));
                    }
                }
            });
        if ui.button("⚙").on_hover_text("Settings").clicked() {
            actions.push(UiAction::Settings);
        }
    });
    actions
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Image,
    Stroke,
    Shape,
    Text,
    Blur,
    None,
}

impl From<Tool> for Kind {
    fn from(t: Tool) -> Self {
        match t {
            Tool::Arrow | Tool::Pen => Kind::Stroke,
            Tool::Rect | Tool::Ellipse => Kind::Shape,
            Tool::Text => Kind::Text,
            Tool::Blur => Kind::Blur,
            Tool::Select => Kind::None,
        }
    }
}

fn kind_of(item: &CanvasItem) -> Kind {
    match item {
        CanvasItem::Image { .. } => Kind::Image,
        CanvasItem::Arrow { .. } | CanvasItem::Freehand { .. } => Kind::Stroke,
        CanvasItem::Rect { .. } | CanvasItem::Ellipse { .. } => Kind::Shape,
        CanvasItem::Text { .. } => Kind::Text,
        CanvasItem::Blur { .. } => Kind::Blur,
    }
}

fn apply_to_selection(board: &mut Board, f: impl FnOnce(&mut CanvasItem)) {
    if let Some(id) = board.selected {
        board.checkpoint();
        if let Some(item) = board.get_mut(id) {
            f(item);
        }
    }
}

/// Like `apply_to_selection`, but a continuous slider drag produces one undo step.
fn apply_slider(board: &mut Board, resp: &egui::Response, f: impl FnOnce(&mut CanvasItem)) {
    let Some(id) = board.selected else { return };
    if resp.drag_started() || !resp.dragged() {
        board.checkpoint();
    }
    if let Some(item) = board.get_mut(id) {
        f(item);
    }
}

pub fn status_bar(ui: &mut Ui, status: Option<&str>, board: &Board) {
    ui.horizontal(|ui| {
        match status {
            Some(s) => ui.label(s),
            None => ui.weak(
                "Scroll/pinch to zoom · Middle-drag or Space+drag to pan · \
                 Shift constrains shapes / keeps aspect ratio",
            ),
        };
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.weak(format!("{} items", board.items.len()));
        });
    });
}

/// A selectable tool button with a vector icon painted directly (egui's bundled fonts lack
/// most drawing-tool glyphs, so text icons would render as empty boxes).
fn tool_button(ui: &mut Ui, tool: Tool, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(28.0, 24.0), Sense::click());
    let visuals = ui.style().interact_selectable(&resp, selected);
    if selected || resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, visuals.weak_bg_fill);
    }
    let color = visuals.fg_stroke.color;
    let stroke = Stroke::new(1.6, color);
    let r = Rect::from_center_size(rect.center(), vec2(14.0, 14.0));
    let p = ui.painter();
    let at = |x: f32, y: f32| pos2(r.left() + x * r.width(), r.top() + y * r.height());
    match tool {
        Tool::Select => {
            let pts = vec![
                at(0.15, 0.0),
                at(0.15, 0.85),
                at(0.38, 0.65),
                at(0.55, 1.0),
                at(0.68, 0.94),
                at(0.52, 0.6),
                at(0.85, 0.6),
            ];
            p.add(Shape::convex_polygon(pts, Color32::TRANSPARENT, stroke));
        }
        Tool::Arrow => {
            let (a, b) = (at(0.05, 0.95), at(0.95, 0.05));
            p.line_segment([a, b], stroke);
            p.add(Shape::convex_polygon(
                vec![b, at(0.45, 0.12), at(0.88, 0.55)],
                color,
                Stroke::NONE,
            ));
        }
        Tool::Rect => {
            p.rect_stroke(r.shrink(1.0), 1.0, stroke, egui::StrokeKind::Middle);
        }
        Tool::Ellipse => {
            p.add(Shape::ellipse_stroke(r.center(), vec2(7.0, 5.5), stroke));
        }
        Tool::Pen => {
            let pts: Vec<Pos2> = (0..=12)
                .map(|i| {
                    let t = i as f32 / 12.0;
                    at(t, 0.55 + 0.3 * (t * std::f32::consts::TAU).sin())
                })
                .collect();
            p.add(Shape::line(pts, stroke));
        }
        Tool::Text => {
            p.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                "T",
                egui::FontId::proportional(17.0),
                color,
            );
        }
        Tool::Blur => {
            for iy in 0..3 {
                for ix in 0..3 {
                    let cell = Rect::from_min_size(
                        at(ix as f32 / 3.0, iy as f32 / 3.0),
                        vec2(r.width() / 3.0, r.height() / 3.0),
                    )
                    .shrink(0.5);
                    let a = if (ix + iy) % 2 == 0 { 230 } else { 90 };
                    p.rect_filled(cell, 0.0, color.gamma_multiply(a as f32 / 255.0));
                }
            }
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
