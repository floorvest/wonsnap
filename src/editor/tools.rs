//! Tool state machine: turns pointer input on the canvas into board mutations.

use egui::{Color32, CursorIcon, Key, PointerButton, Pos2, Rect, Response, Ui, vec2};

use super::board::{Board, CanvasItem, Handle, ItemId, resize_rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Arrow,
    Rect,
    Ellipse,
    Pen,
    Text,
    Blur,
}

impl Tool {
    pub const ALL: [Tool; 7] = [
        Tool::Select,
        Tool::Arrow,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Pen,
        Tool::Text,
        Tool::Blur,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Arrow => "Arrow",
            Self::Rect => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Pen => "Pen",
            Self::Text => "Text",
            Self::Blur => "Blur / Pixelate",
        }
    }

    pub fn shortcut(self) -> Key {
        match self {
            Self::Select => Key::V,
            Self::Arrow => Key::A,
            Self::Rect => Key::R,
            Self::Ellipse => Key::E,
            Self::Pen => Key::P,
            Self::Text => Key::T,
            Self::Blur => Key::B,
        }
    }

    fn cursor(self) -> CursorIcon {
        match self {
            Self::Select => CursorIcon::Default,
            Self::Text => CursorIcon::Text,
            _ => CursorIcon::Crosshair,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Drag {
    Pan,
    Move {
        id: ItemId,
        last: Pos2,
    },
    Resize {
        id: ItemId,
        handle: Handle,
        orig: Rect,
    },
    Create {
        id: ItemId,
        origin: Pos2,
    },
}

pub struct ToolState {
    pub tool: Tool,
    pub color: Color32,
    pub stroke_width: f32,
    pub filled: bool,
    pub font_size: f32,
    pub pixel_size: u32,
    /// Text item currently being edited inline.
    pub editing_text: Option<ItemId>,
    /// Request keyboard focus for the inline text editor on the next frame.
    pub focus_text: bool,
    drag: Option<Drag>,
}

impl Default for ToolState {
    fn default() -> Self {
        Self {
            tool: Tool::Arrow,
            color: Color32::from_rgb(0xff, 0x3b, 0x30),
            stroke_width: 4.0,
            filled: false,
            font_size: 24.0,
            pixel_size: 10,
            editing_text: None,
            focus_text: false,
            drag: None,
        }
    }
}

/// Screen-space radius for grabbing a resize handle.
pub const HANDLE_GRAB: f32 = 8.0;
/// Screen-space hit tolerance for thin shapes.
const HIT_TOL: f32 = 6.0;

impl ToolState {
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn is_panning(&self) -> bool {
        matches!(self.drag, Some(Drag::Pan))
    }

    pub fn set_tool(&mut self, board: &mut Board, tool: Tool) {
        self.finish_text(board);
        self.tool = tool;
        if tool != Tool::Select {
            board.selected = None;
        }
    }

    /// Commit inline text editing; empty text items are discarded.
    pub fn finish_text(&mut self, board: &mut Board) {
        if let Some(id) = self.editing_text.take()
            && let Some(CanvasItem::Text { content, .. }) = board.get(id)
            && content.trim().is_empty()
        {
            board.remove_silently(id);
        }
    }

    pub fn start_text_edit(&mut self, board: &mut Board, id: ItemId) {
        self.finish_text(board);
        board.checkpoint();
        board.selected = Some(id);
        self.editing_text = Some(id);
        self.focus_text = true;
    }

    /// Which resize handle of the selected item (if any) is under `screen_pos`.
    fn handle_at(&self, board: &Board, screen_pos: Pos2) -> Option<(ItemId, Handle, Rect)> {
        let item = board.selected_item()?;
        let r = item.geom_rect();
        let sr = board.camera.rect_to_screen(r);
        Handle::ALL
            .into_iter()
            .find(|h| h.pos(sr).distance(screen_pos) <= HANDLE_GRAB)
            .map(|h| (item.id(), h, r))
    }

    /// Process pointer interaction with the canvas.
    pub fn handle_canvas(&mut self, board: &mut Board, ui: &Ui, resp: &Response, space_down: bool) {
        let ctx = ui.ctx();
        let (shift, press_origin, pointer) = ctx.input(|i| {
            (
                i.modifiers.shift,
                i.pointer.press_origin(),
                i.pointer.interact_pos().or(i.pointer.hover_pos()),
            )
        });
        let tol = HIT_TOL / board.camera.zoom;

        // ---- cursor feedback -----------------------------------------------------------
        if resp.hovered() {
            let icon = if self.is_panning() {
                CursorIcon::Grabbing
            } else if space_down {
                CursorIcon::Grab
            } else if let Some(h) = pointer.and_then(|p| {
                (self.tool == Tool::Select)
                    .then(|| self.handle_at(board, p))
                    .flatten()
            }) {
                h.1.cursor()
            } else if self.tool == Tool::Select
                && pointer.is_some_and(|p| {
                    board
                        .hit_test(board.camera.screen_to_world(p), tol)
                        .is_some()
                })
            {
                CursorIcon::Move
            } else {
                self.tool.cursor()
            };
            ctx.set_cursor_icon(icon);
        }

        // ---- drag start ----------------------------------------------------------------
        if resp.drag_started_by(PointerButton::Middle)
            || (space_down && resp.drag_started_by(PointerButton::Primary))
        {
            self.finish_text(board);
            self.drag = Some(Drag::Pan);
        } else if resp.drag_started_by(PointerButton::Primary) {
            self.finish_text(board);
            if let Some(origin_screen) = press_origin {
                self.begin_drag(board, origin_screen, tol, shift);
            }
        }

        // ---- drag update ---------------------------------------------------------------
        if let Some(drag) = self.drag {
            if let Drag::Pan = drag {
                board.camera.pan(resp.drag_delta());
            } else if let Some(p) = pointer.map(|p| board.camera.screen_to_world(p)) {
                self.update_drag(board, drag, p, shift);
            }
        }

        // ---- drag end ------------------------------------------------------------------
        if resp.drag_stopped()
            && let Some(drag) = self.drag.take()
        {
            self.end_drag(board, drag);
        }

        // ---- clicks --------------------------------------------------------------------
        if resp.clicked()
            && !space_down
            && let Some(p) = pointer.map(|p| board.camera.screen_to_world(p))
        {
            self.click(board, p, tol);
        }
        if resp.double_clicked()
            && self.tool == Tool::Select
            && let Some(p) = pointer.map(|p| board.camera.screen_to_world(p))
            && let Some(id) = board.hit_test(p, tol)
            && matches!(board.get(id), Some(CanvasItem::Text { .. }))
        {
            self.start_text_edit(board, id);
        }
    }

    fn begin_drag(&mut self, board: &mut Board, origin_screen: Pos2, tol: f32, _shift: bool) {
        let origin = board.camera.screen_to_world(origin_screen);
        match self.tool {
            Tool::Select => {
                if let Some((id, handle, orig)) = self.handle_at(board, origin_screen) {
                    board.begin_change();
                    self.drag = Some(Drag::Resize { id, handle, orig });
                } else if let Some(id) = board.hit_test(origin, tol) {
                    board.selected = Some(id);
                    board.begin_change();
                    self.drag = Some(Drag::Move { id, last: origin });
                } else {
                    // Dragging empty canvas with the select tool pans.
                    board.selected = None;
                    self.drag = Some(Drag::Pan);
                }
            }
            Tool::Text => {}
            tool => {
                board.begin_change();
                let id = board.alloc_id();
                let item = match tool {
                    Tool::Arrow => CanvasItem::Arrow {
                        id,
                        start: origin,
                        end: origin,
                        color: self.color,
                        stroke_width: self.stroke_width,
                    },
                    Tool::Rect => CanvasItem::Rect {
                        id,
                        rect: Rect::from_min_max(origin, origin),
                        color: self.color,
                        stroke_width: self.stroke_width,
                        filled: self.filled,
                    },
                    Tool::Ellipse => CanvasItem::Ellipse {
                        id,
                        rect: Rect::from_min_max(origin, origin),
                        color: self.color,
                        stroke_width: self.stroke_width,
                        filled: self.filled,
                    },
                    Tool::Pen => CanvasItem::Freehand {
                        id,
                        points: vec![origin],
                        color: self.color,
                        stroke_width: self.stroke_width,
                    },
                    Tool::Blur => CanvasItem::Blur {
                        id,
                        rect: Rect::from_min_max(origin, origin),
                        pixel_size: self.pixel_size,
                    },
                    Tool::Select | Tool::Text => unreachable!(),
                };
                board.push(item);
                board.selected = None;
                self.drag = Some(Drag::Create { id, origin });
            }
        }
    }

    fn update_drag(&mut self, board: &mut Board, drag: Drag, p: egui::Pos2, shift: bool) {
        let zoom = board.camera.zoom;
        match drag {
            Drag::Pan => {}
            Drag::Move { id, last } => {
                let d = p - last;
                if d != egui::Vec2::ZERO {
                    if let Some(item) = board.get_mut(id) {
                        item.translate(d);
                    }
                    board.commit_change();
                    self.drag = Some(Drag::Move { id, last: p });
                }
            }
            Drag::Resize { id, handle, orig } => {
                let aspect = shift
                    .then(|| board.get(id).and_then(CanvasItem::aspect_ratio))
                    .flatten();
                let mut r = resize_rect(orig, handle, p, aspect);
                // Keep a minimum size so items can't collapse to nothing.
                let min = 4.0 / zoom;
                if r.width() < min && orig.width() >= min {
                    r.max.x = r.min.x + min;
                }
                if r.height() < min && orig.height() >= min {
                    r.max.y = r.min.y + min;
                }
                if let Some(item) = board.get_mut(id) {
                    item.set_geom_rect(r);
                }
                board.commit_change();
            }
            Drag::Create { id, origin } => {
                // Shift constrains shapes to squares/circles and arrows to 45° steps.
                let constrained = if shift { constrain(origin, p) } else { p };
                let Some(item) = board.get_mut(id) else {
                    return;
                };
                match item {
                    CanvasItem::Arrow { end, .. } => *end = constrained,
                    CanvasItem::Rect { rect, .. }
                    | CanvasItem::Ellipse { rect, .. }
                    | CanvasItem::Blur { rect, .. } => {
                        let q = if shift { square(origin, p) } else { p };
                        *rect = Rect::from_two_pos(origin, q);
                    }
                    CanvasItem::Freehand { points, .. } => {
                        if points.last().is_none_or(|l| l.distance(p) * zoom >= 1.5) {
                            points.push(p);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn end_drag(&mut self, board: &mut Board, drag: Drag) {
        match drag {
            Drag::Pan => {}
            Drag::Move { .. } | Drag::Resize { .. } => board.cancel_change(), // no-op if committed
            Drag::Create { id, .. } => {
                let min = 3.0 / board.camera.zoom;
                let keep = board.get(id).is_some_and(|item| {
                    let r = item.geom_rect();
                    match item {
                        CanvasItem::Freehand { .. } => true,
                        CanvasItem::Arrow { start, end, .. } => start.distance(*end) >= min,
                        _ => r.width() >= min && r.height() >= min,
                    }
                });
                if keep {
                    board.commit_change();
                } else {
                    board.remove_silently(id);
                    board.cancel_change();
                }
            }
        }
    }

    fn click(&mut self, board: &mut Board, p: Pos2, tol: f32) {
        match self.tool {
            Tool::Select => {
                self.finish_text(board);
                board.selected = board.hit_test(p, tol);
            }
            Tool::Text => {
                if self.editing_text.is_some() {
                    // Clicking away ends the current edit.
                    self.finish_text(board);
                    return;
                }
                let hit_text = board
                    .hit_test(p, tol)
                    .filter(|id| matches!(board.get(*id), Some(CanvasItem::Text { .. })));
                if let Some(id) = hit_text {
                    self.start_text_edit(board, id);
                } else {
                    let id = board.alloc_id();
                    self.finish_text(board);
                    board.checkpoint();
                    board.push(CanvasItem::Text {
                        id,
                        // Click point is roughly the middle of the first line.
                        pos: p - vec2(2.0, self.font_size * 0.6),
                        content: String::new(),
                        font_size: self.font_size,
                        color: self.color,
                    });
                    board.selected = Some(id);
                    self.editing_text = Some(id);
                    self.focus_text = true;
                }
            }
            Tool::Pen => {
                // A click with the pen leaves a dot.
                board.checkpoint();
                let id = board.alloc_id();
                board.push(CanvasItem::Freehand {
                    id,
                    points: vec![p],
                    color: self.color,
                    stroke_width: self.stroke_width,
                });
            }
            _ => {}
        }
    }
}

/// Snap the vector `origin → p` to the nearest 45° direction.
fn constrain(origin: Pos2, p: Pos2) -> Pos2 {
    let v = p - origin;
    let len = v.length();
    if len == 0.0 {
        return p;
    }
    let step = std::f32::consts::FRAC_PI_4;
    let angle = (v.y.atan2(v.x) / step).round() * step;
    origin + vec2(angle.cos(), angle.sin()) * len
}

fn square(origin: Pos2, p: Pos2) -> Pos2 {
    let v = p - origin;
    let s = v.x.abs().max(v.y.abs());
    origin + vec2(s * v.x.signum(), s * v.y.signum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    #[test]
    fn constrain_snaps_to_45_degrees() {
        let p = constrain(pos2(0.0, 0.0), pos2(10.0, 1.0));
        assert!((p.y).abs() < 1e-4);
        let d = constrain(pos2(0.0, 0.0), pos2(10.0, 9.0));
        assert!((d.x - d.y).abs() < 1e-3);
    }

    #[test]
    fn square_keeps_direction() {
        assert_eq!(square(pos2(0.0, 0.0), pos2(-10.0, 4.0)), pos2(-10.0, 10.0));
    }
}
