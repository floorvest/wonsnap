//! Non-destructive freeform 2D scene graph: a Z-ordered list of `CanvasItem`s on an
//! infinite world plane, viewed through a `Camera`, with snapshot-based undo/redo.
//!
//! World units are logical points: an image captured on a 2x display is placed at half its
//! pixel size so it looks 1:1 on screen, while the full-resolution pixels are kept in `raw`
//! and used at export time.

use std::sync::Arc;

use egui::{Color32, Pos2, Rect, Vec2, pos2, vec2};

pub type ItemId = u64;

pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 8.0;
const UNDO_LIMIT: usize = 100;

// ---------------------------------------------------------------------------------------
// Camera
// ---------------------------------------------------------------------------------------

/// `screen = screen_origin + (world - offset) * zoom`
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// World-space point shown at the top-left corner of the viewport.
    pub offset: Vec2,
    pub zoom: f32,
    /// Screen position of the viewport's top-left corner (set every frame).
    pub screen_origin: Pos2,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            zoom: 1.0,
            screen_origin: Pos2::ZERO,
        }
    }
}

impl Camera {
    pub fn world_to_screen(&self, p: Pos2) -> Pos2 {
        self.screen_origin + (p.to_vec2() - self.offset) * self.zoom
    }

    pub fn screen_to_world(&self, p: Pos2) -> Pos2 {
        (self.offset + (p - self.screen_origin) / self.zoom).to_pos2()
    }

    pub fn rect_to_screen(&self, r: Rect) -> Rect {
        Rect::from_min_max(self.world_to_screen(r.min), self.world_to_screen(r.max))
    }

    /// Multiply zoom by `factor`, keeping the world point under `screen_pos` fixed.
    pub fn zoom_at(&mut self, screen_pos: Pos2, factor: f32) {
        let anchor = self.screen_to_world(screen_pos);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.offset = anchor.to_vec2() - (screen_pos - self.screen_origin) / self.zoom;
    }

    /// Pan by a screen-space delta.
    pub fn pan(&mut self, screen_delta: Vec2) {
        self.offset -= screen_delta / self.zoom;
    }

    /// Fit `world` into a viewport of `viewport_size`, never zooming in beyond 100%.
    pub fn fit(&mut self, world: Rect, viewport_size: Vec2, margin: f32) {
        let avail = (viewport_size - Vec2::splat(margin * 2.0)).max(Vec2::splat(1.0));
        let z = (avail.x / world.width().max(1.0))
            .min(avail.y / world.height().max(1.0))
            .clamp(MIN_ZOOM, 1.0);
        self.zoom = z;
        self.offset = world.center().to_vec2() - viewport_size / (2.0 * z);
    }
}

// ---------------------------------------------------------------------------------------
// Items
// ---------------------------------------------------------------------------------------

#[derive(Clone)]
pub enum CanvasItem {
    Image {
        id: ItemId,
        raw: Arc<image::RgbaImage>,
        texture: Option<egui::TextureHandle>,
        rect: Rect,
        aspect_ratio: f32,
    },
    Arrow {
        id: ItemId,
        start: Pos2,
        end: Pos2,
        color: Color32,
        stroke_width: f32,
    },
    Rect {
        id: ItemId,
        rect: Rect,
        color: Color32,
        stroke_width: f32,
        filled: bool,
    },
    Ellipse {
        id: ItemId,
        rect: Rect,
        color: Color32,
        stroke_width: f32,
        filled: bool,
    },
    Freehand {
        id: ItemId,
        points: Vec<Pos2>,
        color: Color32,
        stroke_width: f32,
    },
    Text {
        id: ItemId,
        pos: Pos2,
        content: String,
        font_size: f32,
        color: Color32,
    },
    Blur {
        id: ItemId,
        rect: Rect,
        pixel_size: u32,
    },
}

impl CanvasItem {
    pub fn id(&self) -> ItemId {
        match self {
            Self::Image { id, .. }
            | Self::Arrow { id, .. }
            | Self::Rect { id, .. }
            | Self::Ellipse { id, .. }
            | Self::Freehand { id, .. }
            | Self::Text { id, .. }
            | Self::Blur { id, .. } => *id,
        }
    }

    fn stroke_width(&self) -> f32 {
        match self {
            Self::Arrow { stroke_width, .. }
            | Self::Rect { stroke_width, .. }
            | Self::Ellipse { stroke_width, .. }
            | Self::Freehand { stroke_width, .. } => *stroke_width,
            _ => 0.0,
        }
    }

    /// Geometric extent (what the selection handles wrap), without stroke padding.
    pub fn geom_rect(&self) -> Rect {
        match self {
            Self::Image { rect, .. }
            | Self::Rect { rect, .. }
            | Self::Ellipse { rect, .. }
            | Self::Blur { rect, .. } => *rect,
            Self::Arrow { start, end, .. } => Rect::from_two_pos(*start, *end),
            Self::Freehand { points, .. } => Rect::from_points(points),
            Self::Text {
                pos,
                content,
                font_size,
                ..
            } => Rect::from_min_size(*pos, super::export::measure_text(content, *font_size)),
        }
    }

    /// Full visual extent including stroke width and arrowheads (used for export bounds).
    pub fn bounds(&self) -> Rect {
        let pad = match self {
            Self::Arrow { stroke_width, .. } => arrow_head_len(*stroke_width),
            _ => self.stroke_width() / 2.0,
        };
        self.geom_rect().expand(pad)
    }

    pub fn translate(&mut self, d: Vec2) {
        match self {
            Self::Image { rect, .. }
            | Self::Rect { rect, .. }
            | Self::Ellipse { rect, .. }
            | Self::Blur { rect, .. } => *rect = rect.translate(d),
            Self::Arrow { start, end, .. } => {
                *start += d;
                *end += d;
            }
            Self::Freehand { points, .. } => points.iter_mut().for_each(|p| *p += d),
            Self::Text { pos, .. } => *pos += d,
        }
    }

    /// Map the item's geometry from its current `geom_rect` onto `new`.
    pub fn set_geom_rect(&mut self, new: Rect) {
        let old = self.geom_rect();
        let map = |p: Pos2| remap(p, old, new);
        match self {
            Self::Image { rect, .. }
            | Self::Rect { rect, .. }
            | Self::Ellipse { rect, .. }
            | Self::Blur { rect, .. } => *rect = new,
            Self::Arrow { start, end, .. } => {
                *start = map(*start);
                *end = map(*end);
            }
            Self::Freehand { points, .. } => points.iter_mut().for_each(|p| *p = map(*p)),
            Self::Text { pos, font_size, .. } => {
                if old.height() > 0.0 {
                    *font_size = (*font_size * new.height() / old.height()).clamp(4.0, 512.0);
                }
                *pos = new.min;
            }
        }
    }

    /// Hit test in world space with tolerance `tol` (world units).
    pub fn hit(&self, p: Pos2, tol: f32) -> bool {
        match self {
            Self::Image { rect, .. } | Self::Blur { rect, .. } => rect.expand(tol).contains(p),
            Self::Text { .. } => self.geom_rect().expand(tol).contains(p),
            Self::Rect {
                rect,
                filled,
                stroke_width,
                ..
            } => {
                let t = tol + stroke_width / 2.0;
                if *filled || rect.width() < 3.0 * t || rect.height() < 3.0 * t {
                    rect.expand(t).contains(p)
                } else {
                    rect.expand(t).contains(p) && !rect.shrink(t).contains(p)
                }
            }
            Self::Ellipse {
                rect,
                filled,
                stroke_width,
                ..
            } => {
                let t = tol + stroke_width / 2.0;
                let r = rect.size() / 2.0;
                if r.x <= t || r.y <= t {
                    return rect.expand(t).contains(p);
                }
                let d = (p - rect.center()) / r;
                let n = d.length();
                if *filled {
                    n <= 1.0 + t / r.min_elem()
                } else {
                    (n - 1.0).abs() * r.min_elem() <= t
                }
            }
            Self::Arrow {
                start,
                end,
                stroke_width,
                ..
            } => dist_to_segment(p, *start, *end) <= tol + stroke_width.max(6.0) / 2.0,
            Self::Freehand {
                points,
                stroke_width,
                ..
            } => {
                let t = tol + stroke_width / 2.0;
                match points.as_slice() {
                    [] => false,
                    [one] => one.distance(p) <= t,
                    pts => pts.windows(2).any(|w| dist_to_segment(p, w[0], w[1]) <= t),
                }
            }
        }
    }

    /// Recolor/restyle (no-op for properties the item doesn't have).
    pub fn set_color(&mut self, c: Color32) {
        match self {
            Self::Arrow { color, .. }
            | Self::Rect { color, .. }
            | Self::Ellipse { color, .. }
            | Self::Freehand { color, .. }
            | Self::Text { color, .. } => *color = c,
            _ => {}
        }
    }

    pub fn set_stroke_width(&mut self, w: f32) {
        match self {
            Self::Arrow { stroke_width, .. }
            | Self::Rect { stroke_width, .. }
            | Self::Ellipse { stroke_width, .. }
            | Self::Freehand { stroke_width, .. } => *stroke_width = w,
            _ => {}
        }
    }

    /// Whether resizing should keep the aspect ratio when Shift is held on a corner.
    pub fn aspect_ratio(&self) -> Option<f32> {
        match self {
            Self::Image { aspect_ratio, .. } => Some(*aspect_ratio),
            _ => {
                let r = self.geom_rect();
                (r.height() > 0.0).then(|| r.width() / r.height())
            }
        }
    }
}

fn remap(p: Pos2, old: Rect, new: Rect) -> Pos2 {
    let axis = |v: f32, o0: f32, o1: f32, n0: f32, n1: f32| {
        if (o1 - o0).abs() < f32::EPSILON {
            n0 + (v - o0)
        } else {
            n0 + (v - o0) * (n1 - n0) / (o1 - o0)
        }
    };
    pos2(
        axis(p.x, old.min.x, old.max.x, new.min.x, new.max.x),
        axis(p.y, old.min.y, old.max.y, new.min.y, new.max.y),
    )
}

pub fn dist_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len2 = ab.length_sq();
    if len2 == 0.0 {
        return p.distance(a);
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

pub fn arrow_head_len(stroke_width: f32) -> f32 {
    (stroke_width * 4.0).max(12.0)
}

/// Arrow geometry shared by the editor painter and the exporter:
/// returns the end of the shaft and the three corners of the head triangle.
pub fn arrow_geometry(start: Pos2, end: Pos2, stroke_width: f32) -> (Pos2, [Pos2; 3]) {
    let v = end - start;
    let len = v.length();
    if len < 0.01 {
        return (end, [end, end, end]);
    }
    let dir = v / len;
    let head = arrow_head_len(stroke_width).min(len * 0.6);
    let half_w = head * 0.5;
    let base = end - dir * head;
    let n = vec2(-dir.y, dir.x);
    // Stop the shaft inside the head so the butt end doesn't poke past the tip.
    let shaft_end = end - dir * (head * 0.6);
    (shaft_end, [end, base + n * half_w, base - n * half_w])
}

// ---------------------------------------------------------------------------------------
// Resize handles
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

impl Handle {
    pub const ALL: [Handle; 8] = [
        Handle::NW,
        Handle::N,
        Handle::NE,
        Handle::E,
        Handle::SE,
        Handle::S,
        Handle::SW,
        Handle::W,
    ];

    pub fn pos(self, r: Rect) -> Pos2 {
        let c = r.center();
        match self {
            Self::NW => r.left_top(),
            Self::N => pos2(c.x, r.min.y),
            Self::NE => r.right_top(),
            Self::E => pos2(r.max.x, c.y),
            Self::SE => r.right_bottom(),
            Self::S => pos2(c.x, r.max.y),
            Self::SW => r.left_bottom(),
            Self::W => pos2(r.min.x, c.y),
        }
    }

    pub fn is_corner(self) -> bool {
        matches!(self, Self::NW | Self::NE | Self::SE | Self::SW)
    }

    pub fn cursor(self) -> egui::CursorIcon {
        use egui::CursorIcon as C;
        match self {
            Self::NW | Self::SE => C::ResizeNwSe,
            Self::NE | Self::SW => C::ResizeNeSw,
            Self::N | Self::S => C::ResizeVertical,
            Self::E | Self::W => C::ResizeHorizontal,
        }
    }
}

/// Compute the new rect when dragging `handle` of `orig` to world point `p`.
/// With `keep_aspect` (and a corner handle) the original aspect ratio is preserved.
pub fn resize_rect(orig: Rect, handle: Handle, p: Pos2, keep_aspect: Option<f32>) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (orig.min.x, orig.min.y, orig.max.x, orig.max.y);
    match handle {
        Handle::NW => (x0, y0) = (p.x, p.y),
        Handle::N => y0 = p.y,
        Handle::NE => (x1, y0) = (p.x, p.y),
        Handle::E => x1 = p.x,
        Handle::SE => (x1, y1) = (p.x, p.y),
        Handle::S => y1 = p.y,
        Handle::SW => (x0, y1) = (p.x, p.y),
        Handle::W => x0 = p.x,
    }
    if let (Some(aspect), true) = (keep_aspect, handle.is_corner())
        && aspect > 0.0
        && aspect.is_finite()
    {
        // Anchor is the opposite corner.
        let anchor = Handle::pos(opposite(handle), orig);
        let moving = pos2(
            if matches!(handle, Handle::NW | Handle::SW) {
                x0
            } else {
                x1
            },
            if matches!(handle, Handle::NW | Handle::NE) {
                y0
            } else {
                y1
            },
        );
        let mut d = moving - anchor;
        let (w, h) = (d.x.abs(), d.y.abs());
        if w / aspect > h {
            d.y = d.y.signum_or_one() * w / aspect;
        } else {
            d.x = d.x.signum_or_one() * h * aspect;
        }
        return Rect::from_two_pos(anchor, anchor + d);
    }
    Rect::from_two_pos(pos2(x0, y0), pos2(x1, y1))
}

fn opposite(h: Handle) -> Handle {
    match h {
        Handle::NW => Handle::SE,
        Handle::N => Handle::S,
        Handle::NE => Handle::SW,
        Handle::E => Handle::W,
        Handle::SE => Handle::NW,
        Handle::S => Handle::N,
        Handle::SW => Handle::NE,
        Handle::W => Handle::E,
    }
}

trait SignumOrOne {
    fn signum_or_one(self) -> f32;
}
impl SignumOrOne for f32 {
    fn signum_or_one(self) -> f32 {
        if self < 0.0 { -1.0 } else { 1.0 }
    }
}

// ---------------------------------------------------------------------------------------
// Board
// ---------------------------------------------------------------------------------------

#[derive(Default)]
pub struct Board {
    pub items: Vec<CanvasItem>,
    pub camera: Camera,
    pub selected: Option<ItemId>,
    next_id: ItemId,
    undo: Vec<Vec<CanvasItem>>,
    redo: Vec<Vec<CanvasItem>>,
    /// Snapshot taken at the start of an interactive change (drag), committed on first edit.
    pending: Option<Vec<CanvasItem>>,
    /// Incremented on every mutation; used to invalidate cached previews.
    revision: u64,
}

impl Board {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    pub fn alloc_id(&mut self) -> ItemId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    // ---- undo / redo -------------------------------------------------------------------

    /// Record the current state as an undo step before an instantaneous change.
    pub fn checkpoint(&mut self) {
        self.pending = None;
        self.push_undo(self.items.clone());
    }

    /// Remember the state at the start of an interactive change (e.g. a drag).
    pub fn begin_change(&mut self) {
        if self.pending.is_none() {
            self.pending = Some(self.items.clone());
        }
    }

    /// The interactive change actually modified something: make it undoable.
    pub fn commit_change(&mut self) {
        if let Some(snapshot) = self.pending.take() {
            self.push_undo(snapshot);
        }
    }

    pub fn cancel_change(&mut self) {
        self.pending = None;
    }

    fn push_undo(&mut self, snapshot: Vec<CanvasItem>) {
        self.undo.push(snapshot);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.touch();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(prev) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.items, prev));
            self.after_history_jump();
        }
    }

    pub fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.items, next));
            self.after_history_jump();
        }
    }

    fn after_history_jump(&mut self) {
        self.pending = None;
        if let Some(sel) = self.selected
            && self.index_of(sel).is_none()
        {
            self.selected = None;
        }
        self.touch();
    }

    // ---- queries -----------------------------------------------------------------------

    pub fn index_of(&self, id: ItemId) -> Option<usize> {
        self.items.iter().position(|i| i.id() == id)
    }

    pub fn get(&self, id: ItemId) -> Option<&CanvasItem> {
        self.items.iter().find(|i| i.id() == id)
    }

    pub fn get_mut(&mut self, id: ItemId) -> Option<&mut CanvasItem> {
        self.touch();
        self.items.iter_mut().find(|i| i.id() == id)
    }

    pub fn selected_item(&self) -> Option<&CanvasItem> {
        self.selected.and_then(|id| self.get(id))
    }

    /// Topmost item under `p`.
    pub fn hit_test(&self, p: Pos2, tol: f32) -> Option<ItemId> {
        self.items
            .iter()
            .rev()
            .find(|i| i.hit(p, tol))
            .map(CanvasItem::id)
    }

    pub fn content_bounds(&self) -> Option<Rect> {
        content_bounds(&self.items)
    }

    // ---- mutations ---------------------------------------------------------------------

    pub fn push(&mut self, item: CanvasItem) -> ItemId {
        let id = item.id();
        self.items.push(item);
        self.touch();
        id
    }

    /// Add an image (checkpointed). `points_per_pixel` converts pixels to world units
    /// (1 / display scale). Placed centered on `at`, or to the right of existing content.
    pub fn add_image(
        &mut self,
        img: image::RgbaImage,
        points_per_pixel: f32,
        at: Option<Pos2>,
    ) -> ItemId {
        self.checkpoint();
        let (w, h) = img.dimensions();
        let size = vec2(w as f32, h as f32) * points_per_pixel;
        let min = match (at, self.content_bounds()) {
            (Some(c), _) => c - size / 2.0,
            (None, Some(b)) => pos2(b.max.x + 40.0, b.min.y),
            (None, None) => Pos2::ZERO,
        };
        let id = self.alloc_id();
        self.push(CanvasItem::Image {
            id,
            raw: Arc::new(img),
            texture: None,
            rect: Rect::from_min_size(min, size),
            aspect_ratio: w as f32 / h.max(1) as f32,
        });
        self.selected = Some(id);
        id
    }

    pub fn remove(&mut self, id: ItemId) {
        if let Some(i) = self.index_of(id) {
            self.checkpoint();
            self.items.remove(i);
            if self.selected == Some(id) {
                self.selected = None;
            }
            self.touch();
        }
    }

    /// Remove without creating an undo step (e.g. discarding a zero-size shape).
    pub fn remove_silently(&mut self, id: ItemId) {
        self.items.retain(|i| i.id() != id);
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.touch();
    }

    pub fn delete_selected(&mut self) {
        if let Some(id) = self.selected {
            self.remove(id);
        }
    }

    /// Move an item `delta` places in Z order (positive = towards the front).
    pub fn reorder(&mut self, id: ItemId, delta: isize) {
        let Some(i) = self.index_of(id) else { return };
        let last = self.items.len() as isize - 1;
        let j = (i as isize + delta).clamp(0, last.max(0)) as usize;
        if i != j {
            self.checkpoint();
            let item = self.items.remove(i);
            self.items.insert(j, item);
            self.touch();
        }
    }

    pub fn bring_forward(&mut self, id: ItemId) {
        self.reorder(id, 1);
    }
    pub fn send_backward(&mut self, id: ItemId) {
        self.reorder(id, -1);
    }
    pub fn bring_to_front(&mut self, id: ItemId) {
        self.reorder(id, isize::MAX / 2);
    }
    pub fn send_to_back(&mut self, id: ItemId) {
        self.reorder(id, -(isize::MAX / 2));
    }
}

pub fn content_bounds(items: &[CanvasItem]) -> Option<Rect> {
    items
        .iter()
        .map(CanvasItem::bounds)
        .reduce(|a, b| a.union(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_item(id: ItemId, r: Rect) -> CanvasItem {
        CanvasItem::Rect {
            id,
            rect: r,
            color: Color32::RED,
            stroke_width: 2.0,
            filled: false,
        }
    }

    #[test]
    fn camera_roundtrip() {
        let cam = Camera {
            offset: vec2(-120.0, 40.0),
            zoom: 2.5,
            screen_origin: pos2(10.0, 50.0),
        };
        for p in [pos2(0.0, 0.0), pos2(123.4, -56.7), pos2(-1000.0, 1e4)] {
            let s = cam.world_to_screen(p);
            let back = cam.screen_to_world(s);
            assert!((back - p).length() < 1e-2, "{p:?} -> {s:?} -> {back:?}");
        }
        // Origin of the viewport shows `offset`.
        assert_eq!(cam.screen_to_world(cam.screen_origin), cam.offset.to_pos2());
    }

    #[test]
    fn zoom_keeps_anchor_fixed_and_clamps() {
        let mut cam = Camera::default();
        let cursor = pos2(300.0, 200.0);
        let before = cam.screen_to_world(cursor);
        cam.zoom_at(cursor, 1.5);
        let after = cam.screen_to_world(cursor);
        assert!((before - after).length() < 1e-3);
        cam.zoom_at(cursor, 1000.0);
        assert_eq!(cam.zoom, MAX_ZOOM);
        cam.zoom_at(cursor, 1e-6);
        assert_eq!(cam.zoom, MIN_ZOOM);
    }

    #[test]
    fn pan_moves_world_with_cursor() {
        let mut cam = Camera {
            zoom: 2.0,
            ..Camera::default()
        };
        let p = pos2(5.0, 5.0);
        let s = cam.world_to_screen(p);
        cam.pan(vec2(10.0, 0.0));
        assert_eq!(cam.world_to_screen(p), s + vec2(10.0, 0.0));
    }

    #[test]
    fn resize_free_and_aspect_locked() {
        let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0));
        let free = resize_rect(r, Handle::SE, pos2(300.0, 300.0), None);
        assert_eq!(free, Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 300.0)));
        let locked = resize_rect(r, Handle::SE, pos2(400.0, 120.0), Some(2.0));
        assert_eq!(locked.size(), vec2(400.0, 200.0));
        assert_eq!(locked.min, pos2(0.0, 0.0));
        let locked_nw = resize_rect(r, Handle::NW, pos2(-200.0, 90.0), Some(2.0));
        assert_eq!(locked_nw.max, pos2(200.0, 100.0));
        assert_eq!(locked_nw.size(), vec2(400.0, 200.0));
        // Edge handles ignore aspect lock.
        let edge = resize_rect(r, Handle::E, pos2(50.0, 999.0), Some(2.0));
        assert_eq!(edge, Rect::from_min_max(pos2(0.0, 0.0), pos2(50.0, 100.0)));
    }

    #[test]
    fn hit_testing() {
        let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
        let outline = rect_item(1, r);
        assert!(outline.hit(pos2(0.0, 50.0), 2.0));
        assert!(!outline.hit(pos2(50.0, 50.0), 2.0));
        let arrow = CanvasItem::Arrow {
            id: 2,
            start: pos2(0.0, 0.0),
            end: pos2(100.0, 0.0),
            color: Color32::RED,
            stroke_width: 4.0,
        };
        assert!(arrow.hit(pos2(50.0, 3.0), 2.0));
        assert!(!arrow.hit(pos2(50.0, 30.0), 2.0));
        let ell = CanvasItem::Ellipse {
            id: 3,
            rect: r,
            color: Color32::RED,
            stroke_width: 2.0,
            filled: false,
        };
        assert!(ell.hit(pos2(100.0, 50.0), 2.0));
        assert!(!ell.hit(pos2(50.0, 50.0), 2.0));
    }

    #[test]
    fn undo_redo_and_zorder() {
        let mut b = Board::new();
        let a = b.alloc_id();
        b.checkpoint();
        b.push(rect_item(
            a,
            Rect::from_min_size(Pos2::ZERO, vec2(10.0, 10.0)),
        ));
        let c = b.alloc_id();
        b.checkpoint();
        b.push(rect_item(
            c,
            Rect::from_min_size(Pos2::ZERO, vec2(20.0, 20.0)),
        ));
        assert_eq!(b.items.len(), 2);

        b.send_to_back(c);
        assert_eq!(b.items[0].id(), c);
        b.undo();
        assert_eq!(b.items[0].id(), a);
        b.undo();
        assert_eq!(b.items.len(), 1);
        b.redo();
        b.redo();
        assert_eq!(b.items[0].id(), c);
        assert!(!b.can_redo());

        b.selected = Some(a);
        b.delete_selected();
        assert_eq!(b.items.len(), 1);
        assert!(b.selected.is_none());
        b.undo();
        assert_eq!(b.items.len(), 2);
    }

    #[test]
    fn interactive_change_only_recorded_when_committed() {
        let mut b = Board::new();
        let id = b.alloc_id();
        b.push(rect_item(
            id,
            Rect::from_min_size(Pos2::ZERO, vec2(10.0, 10.0)),
        ));
        b.begin_change();
        b.cancel_change();
        assert!(!b.can_undo());
        b.begin_change();
        b.get_mut(id).unwrap().translate(vec2(5.0, 0.0));
        b.commit_change();
        assert!(b.can_undo());
        b.undo();
        assert_eq!(b.get(id).unwrap().geom_rect().min, Pos2::ZERO);
    }

    #[test]
    fn geometry_remap_scales_children() {
        let mut f = CanvasItem::Freehand {
            id: 1,
            points: vec![pos2(0.0, 0.0), pos2(10.0, 10.0)],
            color: Color32::RED,
            stroke_width: 2.0,
        };
        f.set_geom_rect(Rect::from_min_max(pos2(100.0, 100.0), pos2(120.0, 140.0)));
        let CanvasItem::Freehand { points, .. } = &f else {
            unreachable!()
        };
        assert_eq!(points, &vec![pos2(100.0, 100.0), pos2(120.0, 140.0)]);
    }

    #[test]
    fn add_image_places_right_of_content() {
        let mut b = Board::new();
        b.add_image(image::RgbaImage::new(200, 100), 0.5, None);
        let second = b.add_image(image::RgbaImage::new(10, 10), 1.0, None);
        let r = b.get(second).unwrap().geom_rect();
        assert_eq!(r.min, pos2(140.0, 0.0));
        assert_eq!(b.content_bounds().unwrap().width(), 150.0);
    }
}
