//! High-resolution rasterizer: flattens the scene graph with `tiny-skia` (+ `ab_glyph` for
//! text) at the *native* pixel density of the source images, then encodes PNG/JPEG/WebP.
//!
//! The same renderer produces the live blur previews in the editor, so what you see is
//! what gets exported.

use std::io::Cursor;
use std::sync::LazyLock;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use anyhow::{Context, Result};
use egui::{Color32, Pos2, Rect, Vec2, vec2};
use image::RgbaImage;
use tiny_skia::{
    FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pattern, Pixmap,
    PremultipliedColorU8, SpreadMode, Stroke, Transform,
};

use super::board::{CanvasItem, arrow_geometry, content_bounds};
use crate::config::ExportFormat;

/// Largest exported side in pixels (keeps memory bounded on huge boards).
pub const MAX_EXPORT_SIDE: f32 = 16_384.0;

/// The proportional font egui uses for UI text, so editor text and exported text match.
static FONT: LazyLock<FontArc> = LazyLock::new(|| {
    let defs = egui::FontDefinitions::default();
    let name = defs
        .families
        .get(&egui::FontFamily::Proportional)
        .and_then(|f| f.first())
        .cloned()
        .unwrap_or_else(|| "Ubuntu-Light".to_owned());
    let data = defs
        .font_data
        .get(&name)
        .expect("egui ships a default font");
    FontArc::try_from_vec(data.font.to_vec()).expect("egui default font parses")
});

fn line_height(font_size: f32) -> f32 {
    let s = FONT.as_scaled(PxScale::from(font_size));
    s.ascent() - s.descent() + s.line_gap()
}

/// Size of a text block in world units (same metrics as egui's `FontId::proportional`).
pub fn measure_text(content: &str, font_size: f32) -> Vec2 {
    let scaled = FONT.as_scaled(PxScale::from(font_size));
    let mut width: f32 = 0.0;
    let mut lines = 0;
    for line in content.split('\n') {
        lines += 1;
        let mut w = 0.0;
        let mut prev = None;
        for c in line.chars() {
            let g = scaled.glyph_id(c);
            if let Some(p) = prev {
                w += scaled.kern(p, g);
            }
            w += scaled.h_advance(g);
            prev = Some(g);
        }
        width = width.max(w);
    }
    vec2(
        width.max(font_size * 0.4),
        lines as f32 * line_height(font_size),
    )
}

/// Pixel density to export at: the highest image density on the board, so screenshots
/// keep every physical pixel. Boards without images use `fallback`.
pub fn native_scale(items: &[CanvasItem], fallback: f32) -> f32 {
    items
        .iter()
        .filter_map(|i| match i {
            CanvasItem::Image { raw, rect, .. } if rect.width() > 0.0 => {
                Some(raw.width() as f32 / rect.width())
            }
            _ => None,
        })
        .reduce(f32::max)
        .unwrap_or(fallback)
        .clamp(0.05, 16.0)
}

/// World → pixmap mapping.
#[derive(Clone, Copy, Debug)]
struct Mapping {
    origin: Pos2,
    scale: f32,
    pad: f32,
}

impl Mapping {
    fn pt(&self, p: Pos2) -> (f32, f32) {
        (
            (p.x - self.origin.x) * self.scale + self.pad,
            (p.y - self.origin.y) * self.scale + self.pad,
        )
    }
    fn rect(&self, r: Rect) -> Option<tiny_skia::Rect> {
        let (x0, y0) = self.pt(r.min);
        let (x1, y1) = self.pt(r.max);
        tiny_skia::Rect::from_ltrb(x0, y0, x1, y1)
    }
}

/// Flatten every item into a single image covering their union bounding box plus
/// `padding_px` transparent pixels on each side.
pub fn flatten(items: &[CanvasItem], padding_px: u32, fallback_scale: f32) -> Option<RgbaImage> {
    let bounds = content_bounds(items)?;
    let mut scale = native_scale(items, fallback_scale);
    let longest = bounds.width().max(bounds.height()) * scale;
    if longest > MAX_EXPORT_SIDE {
        scale *= MAX_EXPORT_SIDE / longest;
    }
    let pad = padding_px as f32;
    let w = (bounds.width() * scale + 2.0 * pad).ceil().max(1.0) as u32;
    let h = (bounds.height() * scale + 2.0 * pad).ceil().max(1.0) as u32;
    let mut pixmap = Pixmap::new(w, h)?;
    render(
        &mut pixmap,
        items,
        Mapping {
            origin: bounds.min,
            scale,
            pad,
        },
    );
    Some(pixmap_to_rgba(&pixmap))
}

fn render(pixmap: &mut Pixmap, items: &[CanvasItem], m: Mapping) {
    for item in items {
        match item {
            CanvasItem::Image { raw, rect, .. } => draw_image(pixmap, raw, *rect, m),
            CanvasItem::Rect {
                rect,
                color,
                stroke_width,
                filled,
                ..
            } => {
                if let Some(r) = m.rect(*rect) {
                    let path = PathBuilder::from_rect(r);
                    shape(pixmap, path, *color, *stroke_width * m.scale, *filled);
                }
            }
            CanvasItem::Ellipse {
                rect,
                color,
                stroke_width,
                filled,
                ..
            } => {
                if let Some(path) = m.rect(*rect).and_then(PathBuilder::from_oval) {
                    shape(pixmap, path, *color, *stroke_width * m.scale, *filled);
                }
            }
            CanvasItem::Arrow {
                start,
                end,
                color,
                stroke_width,
                ..
            } => {
                let (shaft_end, head) = arrow_geometry(*start, *end, *stroke_width);
                let mut pb = PathBuilder::new();
                let (x, y) = m.pt(*start);
                pb.move_to(x, y);
                let (x, y) = m.pt(shaft_end);
                pb.line_to(x, y);
                if let Some(p) = pb.finish() {
                    stroke_path(pixmap, &p, *color, *stroke_width * m.scale);
                }
                let mut pb = PathBuilder::new();
                for (i, p) in head.iter().enumerate() {
                    let (x, y) = m.pt(*p);
                    if i == 0 {
                        pb.move_to(x, y);
                    } else {
                        pb.line_to(x, y);
                    }
                }
                pb.close();
                if let Some(p) = pb.finish() {
                    fill_path(pixmap, &p, *color);
                }
            }
            CanvasItem::Freehand {
                points,
                color,
                stroke_width,
                ..
            } => draw_polyline(pixmap, points, *color, *stroke_width * m.scale, m),
            CanvasItem::Text {
                pos,
                content,
                font_size,
                color,
                ..
            } => draw_text(pixmap, *pos, content, *font_size, *color, m),
            CanvasItem::Blur {
                rect, pixel_size, ..
            } => {
                let (x0, y0) = m.pt(rect.min);
                let (x1, y1) = m.pt(rect.max);
                let block = ((*pixel_size as f32) * m.scale).round().max(2.0) as u32;
                pixelate(pixmap, x0, y0, x1, y1, block);
            }
        }
    }
}

fn paint_for(color: Color32) -> Paint<'static> {
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, a);
    paint.anti_alias = true;
    paint
}

fn shape(pixmap: &mut Pixmap, path: tiny_skia::Path, color: Color32, width: f32, filled: bool) {
    if filled {
        fill_path(pixmap, &path, color);
    } else {
        stroke_path(pixmap, &path, color, width);
    }
}

fn fill_path(pixmap: &mut Pixmap, path: &tiny_skia::Path, color: Color32) {
    pixmap.fill_path(
        path,
        &paint_for(color),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

fn stroke_path(pixmap: &mut Pixmap, path: &tiny_skia::Path, color: Color32, width: f32) {
    let stroke = Stroke {
        width: width.max(0.5),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(
        path,
        &paint_for(color),
        &stroke,
        Transform::identity(),
        None,
    );
}

fn draw_polyline(pixmap: &mut Pixmap, points: &[Pos2], color: Color32, width: f32, m: Mapping) {
    match points {
        [] => {}
        [p] => {
            let (x, y) = m.pt(*p);
            if let Some(c) = PathBuilder::from_circle(x, y, (width / 2.0).max(0.5)) {
                fill_path(pixmap, &c, color);
            }
        }
        pts => {
            let mut pb = PathBuilder::new();
            let (x, y) = m.pt(pts[0]);
            pb.move_to(x, y);
            for p in &pts[1..] {
                let (x, y) = m.pt(*p);
                pb.line_to(x, y);
            }
            if let Some(path) = pb.finish() {
                stroke_path(pixmap, &path, color, width);
            }
        }
    }
}

fn draw_image(pixmap: &mut Pixmap, raw: &RgbaImage, rect: Rect, m: Mapping) {
    let Some(dest) = m.rect(rect) else { return };
    let sx = dest.width() / raw.width() as f32;
    let sy = dest.height() / raw.height() as f32;

    // Only convert the part of the source that lands on the pixmap (+2px for filtering).
    let vis_x0 = dest.left().max(0.0);
    let vis_y0 = dest.top().max(0.0);
    let vis_x1 = dest.right().min(pixmap.width() as f32);
    let vis_y1 = dest.bottom().min(pixmap.height() as f32);
    if vis_x1 <= vis_x0 || vis_y1 <= vis_y0 {
        return;
    }
    let src_x0 =
        (((vis_x0 - dest.x()) / sx).floor() as i64 - 2).clamp(0, raw.width() as i64) as u32;
    let src_y0 =
        (((vis_y0 - dest.y()) / sy).floor() as i64 - 2).clamp(0, raw.height() as i64) as u32;
    let src_x1 = (((vis_x1 - dest.x()) / sx).ceil() as i64 + 2).clamp(0, raw.width() as i64) as u32;
    let src_y1 =
        (((vis_y1 - dest.y()) / sy).ceil() as i64 + 2).clamp(0, raw.height() as i64) as u32;
    if src_x1 <= src_x0 || src_y1 <= src_y0 {
        return;
    }
    let sub = image::imageops::crop_imm(raw, src_x0, src_y0, src_x1 - src_x0, src_y1 - src_y0);
    let Some(src) = rgba_to_pixmap(&sub.to_image()) else {
        return;
    };
    let tx = dest.x() + src_x0 as f32 * sx;
    let ty = dest.y() + src_y0 as f32 * sy;

    let pixel_aligned = (sx - 1.0).abs() < 1e-3
        && (sy - 1.0).abs() < 1e-3
        && tx.fract().abs() < 1e-3
        && ty.fract().abs() < 1e-3;
    let quality = if pixel_aligned {
        FilterQuality::Nearest
    } else {
        FilterQuality::Bicubic
    };
    let paint = Paint {
        shader: Pattern::new(
            src.as_ref(),
            SpreadMode::Pad,
            quality,
            1.0,
            Transform::from_row(sx, 0.0, 0.0, sy, tx, ty),
        ),
        anti_alias: false,
        ..Paint::default()
    };
    if let Some(clip) = tiny_skia::Rect::from_ltrb(vis_x0, vis_y0, vis_x1, vis_y1) {
        pixmap.fill_rect(clip, &paint, Transform::identity(), None);
    }
}

/// Live preview of a `Blur` item: what's below it, rendered and mosaicked exactly as the
/// exporter will do it. `items_below` must be the items under the blur in Z order.
pub fn blur_preview(
    items_below: &[CanvasItem],
    rect: Rect,
    pixel_size: u32,
    scale: f32,
) -> Option<RgbaImage> {
    let w = (rect.width() * scale).ceil() as u32;
    let h = (rect.height() * scale).ceil() as u32;
    let mut pixmap = Pixmap::new(w.max(1), h.max(1))?;
    let m = Mapping {
        origin: rect.min,
        scale,
        pad: 0.0,
    };
    render(&mut pixmap, items_below, m);
    let block = ((pixel_size as f32) * scale).round().max(2.0) as u32;
    let (pw, ph) = (pixmap.width() as f32, pixmap.height() as f32);
    pixelate(&mut pixmap, 0.0, 0.0, pw, ph, block);
    Some(pixmap_to_rgba(&pixmap))
}

fn draw_text(
    pixmap: &mut Pixmap,
    pos: Pos2,
    content: &str,
    font_size: f32,
    color: Color32,
    m: Mapping,
) {
    let px = font_size * m.scale;
    if px < 1.0 {
        return;
    }
    let scaled = FONT.as_scaled(PxScale::from(px));
    let lh = scaled.ascent() - scaled.descent() + scaled.line_gap();
    let (ox, oy) = m.pt(pos);
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let pixels = pixmap.pixels_mut();

    for (li, line) in content.split('\n').enumerate() {
        let baseline = oy + scaled.ascent() + li as f32 * lh;
        let mut x = ox;
        let mut prev = None;
        for c in line.chars() {
            let id = scaled.glyph_id(c);
            if let Some(p) = prev {
                x += scaled.kern(p, id);
            }
            let glyph = id.with_scale_and_position(PxScale::from(px), point(x, baseline));
            x += scaled.h_advance(id);
            prev = Some(id);
            let Some(outline) = FONT.outline_glyph(glyph) else {
                continue;
            };
            let bb = outline.px_bounds();
            outline.draw(|gx, gy, cov| {
                let x = bb.min.x as i32 + gx as i32;
                let y = bb.min.y as i32 + gy as i32;
                if x < 0 || y < 0 || x >= pw || y >= ph {
                    return;
                }
                let idx = (y * pw + x) as usize;
                pixels[idx] = blend(pixels[idx], [r, g, b], a as f32 / 255.0 * cov.min(1.0));
            });
        }
    }
}

/// Source-over blend of a straight-alpha color onto a premultiplied pixel.
fn blend(dst: PremultipliedColorU8, rgb: [u8; 3], alpha: f32) -> PremultipliedColorU8 {
    let inv = 1.0 - alpha;
    let ch = |s: u8, d: u8| {
        (s as f32 * alpha + d as f32 * inv)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    let a = (alpha * 255.0 + dst.alpha() as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    let (r, g, b) = (
        ch(rgb[0], dst.red()).min(a),
        ch(rgb[1], dst.green()).min(a),
        ch(rgb[2], dst.blue()).min(a),
    );
    PremultipliedColorU8::from_rgba(r, g, b, a).unwrap_or(dst)
}

/// Mosaic the pixmap region `[x0,x1)×[y0,y1)` in place with square blocks of `block` px.
/// Each block becomes the average (premultiplied) color of its pixels.
pub fn pixelate(pixmap: &mut Pixmap, x0: f32, y0: f32, x1: f32, y1: f32, block: u32) {
    let (w, h) = (pixmap.width() as i64, pixmap.height() as i64);
    let clamp = |v: f32, max: i64| (v.round() as i64).clamp(0, max);
    let (x0, x1) = (clamp(x0.min(x1), w), clamp(x0.max(x1), w));
    let (y0, y1) = (clamp(y0.min(y1), h), clamp(y0.max(y1), h));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let block = i64::from(block.max(1));
    let pixels = pixmap.pixels_mut();
    let mut by = y0;
    while by < y1 {
        let ey = (by + block).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let ex = (bx + block).min(x1);
            let mut sum = [0u64; 4];
            for y in by..ey {
                for x in bx..ex {
                    let p = pixels[(y * w + x) as usize];
                    sum[0] += u64::from(p.red());
                    sum[1] += u64::from(p.green());
                    sum[2] += u64::from(p.blue());
                    sum[3] += u64::from(p.alpha());
                }
            }
            let n = ((ey - by) * (ex - bx)) as u64;
            let avg = |v: u64| ((v + n / 2) / n) as u8;
            let a = avg(sum[3]);
            let c = PremultipliedColorU8::from_rgba(
                avg(sum[0]).min(a),
                avg(sum[1]).min(a),
                avg(sum[2]).min(a),
                a,
            )
            .expect("components clamped to alpha");
            for y in by..ey {
                for x in bx..ex {
                    pixels[(y * w + x) as usize] = c;
                }
            }
            bx = ex;
        }
        by = ey;
    }
}

fn rgba_to_pixmap(img: &RgbaImage) -> Option<Pixmap> {
    let mut pm = Pixmap::new(img.width(), img.height())?;
    for (dst, src) in pm
        .data_mut()
        .chunks_exact_mut(4)
        .zip(img.as_raw().chunks_exact(4))
    {
        let a = u16::from(src[3]);
        if a == 255 {
            dst.copy_from_slice(src);
        } else {
            for i in 0..3 {
                dst[i] = ((u16::from(src[i]) * a + 127) / 255) as u8;
            }
            dst[3] = src[3];
        }
    }
    Some(pm)
}

fn pixmap_to_rgba(pm: &Pixmap) -> RgbaImage {
    let mut out = Vec::with_capacity(pm.data().len());
    for p in pm.pixels() {
        let c = p.demultiply();
        out.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    RgbaImage::from_raw(pm.width(), pm.height(), out).expect("buffer size matches")
}

/// Flatten + encode in one go (runs on a blocking worker thread).
pub fn render_and_encode(
    items: &[CanvasItem],
    padding_px: u32,
    fallback_scale: f32,
    format: ExportFormat,
    jpeg_quality: u8,
) -> Result<Vec<u8>> {
    let img = flatten(items, padding_px, fallback_scale).context("the board is empty")?;
    encode(&img, format, jpeg_quality)
}

/// Encode to the requested format. JPEG has no alpha, so transparency is flattened on white.
pub fn encode(img: &RgbaImage, format: ExportFormat, jpeg_quality: u8) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    match format {
        ExportFormat::Png => img
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .context("PNG encoding")?,
        ExportFormat::Webp => img
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::WebP)
            .context("WebP encoding")?,
        ExportFormat::Jpeg => {
            let rgb = image::RgbImage::from_fn(img.width(), img.height(), |x, y| {
                let [r, g, b, a] = img.get_pixel(x, y).0;
                let a = u16::from(a);
                let over = |c: u8| ((u16::from(c) * a + 255 * (255 - a) + 127) / 255) as u8;
                image::Rgb([over(r), over(g), over(b)])
            });
            image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut buf,
                jpeg_quality.clamp(1, 100),
            )
            .encode_image(&rgb)
            .context("JPEG encoding")?;
        }
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;
    use std::sync::Arc;

    fn solid(w: u32, h: u32, c: [u8; 4]) -> RgbaImage {
        RgbaImage::from_pixel(w, h, image::Rgba(c))
    }

    fn image_item(id: u64, img: RgbaImage, rect: Rect) -> CanvasItem {
        let aspect = img.width() as f32 / img.height() as f32;
        CanvasItem::Image {
            id,
            raw: Arc::new(img),
            texture: None,
            rect,
            aspect_ratio: aspect,
        }
    }

    #[test]
    fn bounding_box_is_union_of_items() {
        let items = vec![
            image_item(
                1,
                solid(10, 10, [0; 4]),
                Rect::from_min_size(pos2(0.0, 0.0), vec2(10.0, 10.0)),
            ),
            CanvasItem::Rect {
                id: 2,
                rect: Rect::from_min_max(pos2(20.0, -5.0), pos2(30.0, 5.0)),
                color: Color32::RED,
                stroke_width: 2.0,
                filled: false,
            },
        ];
        let b = content_bounds(&items).unwrap();
        // Stroke adds half its width on each side.
        assert_eq!(b, Rect::from_min_max(pos2(0.0, -6.0), pos2(31.0, 10.0)));
        assert!(content_bounds(&[]).is_none());
    }

    #[test]
    fn export_preserves_native_resolution() {
        // A 400x200 px Retina capture shown at 200x100 world units.
        let img = solid(400, 200, [10, 20, 30, 255]);
        let items = vec![image_item(
            1,
            img,
            Rect::from_min_size(pos2(50.0, 50.0), vec2(200.0, 100.0)),
        )];
        assert_eq!(native_scale(&items, 1.0), 2.0);
        let out = flatten(&items, 0, 1.0).unwrap();
        assert_eq!(out.dimensions(), (400, 200));
        assert_eq!(out.get_pixel(0, 0).0, [10, 20, 30, 255]);
        assert_eq!(out.get_pixel(399, 199).0, [10, 20, 30, 255]);

        let padded = flatten(&items, 8, 1.0).unwrap();
        assert_eq!(padded.dimensions(), (416, 216));
        assert_eq!(padded.get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn pixelate_averages_blocks() {
        let mut pm = Pixmap::new(4, 2).unwrap();
        // Left 2x2 block: two white + two black pixels → mid grey.
        let white = PremultipliedColorU8::from_rgba(255, 255, 255, 255).unwrap();
        let black = PremultipliedColorU8::from_rgba(0, 0, 0, 255).unwrap();
        let px = pm.pixels_mut();
        px[0] = white;
        px[1] = black;
        px[4] = black;
        px[5] = white;
        px[2] = white;
        px[3] = white;
        px[6] = white;
        px[7] = white;
        pixelate(&mut pm, 0.0, 0.0, 4.0, 2.0, 2);
        let px = pm.pixels();
        assert_eq!(px[0].red(), 128);
        assert_eq!(px[0], px[5]);
        assert_eq!(px[2].red(), 255);
    }

    #[test]
    fn blur_item_mosaics_underlying_pixels_only_inside_its_rect() {
        // Vertical stripes 1px wide: pixelation with block 4 makes them uniform grey.
        let img = RgbaImage::from_fn(16, 8, |x, _| {
            if x % 2 == 0 {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([0, 0, 0, 255])
            }
        });
        let items = vec![
            image_item(1, img, Rect::from_min_size(Pos2::ZERO, vec2(16.0, 8.0))),
            CanvasItem::Blur {
                id: 2,
                rect: Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 8.0)),
                pixel_size: 4,
            },
        ];
        let out = flatten(&items, 0, 1.0).unwrap();
        let inside = out.get_pixel(1, 1).0;
        assert!((120..=135).contains(&inside[0]), "{inside:?}");
        assert_eq!(out.get_pixel(0, 0), out.get_pixel(3, 3));
        // Outside the blur the stripes are untouched.
        assert_eq!(out.get_pixel(12, 0).0, [255, 255, 255, 255]);
        assert_eq!(out.get_pixel(13, 0).0, [0, 0, 0, 255]);
    }

    #[test]
    fn text_renders_and_measures() {
        let size = measure_text("Hi\nthere", 20.0);
        assert!(size.x > 10.0 && size.y > 40.0);
        let items = vec![CanvasItem::Text {
            id: 1,
            pos: Pos2::ZERO,
            content: "Hello".into(),
            font_size: 24.0,
            color: Color32::BLACK,
        }];
        let out = flatten(&items, 0, 2.0).unwrap();
        assert!(out.pixels().any(|p| p.0[3] > 200), "glyphs were drawn");
    }

    #[test]
    fn encodes_all_formats() {
        let img = solid(8, 8, [200, 100, 50, 128]);
        for f in ExportFormat::ALL {
            let bytes = encode(&img, f, 85).unwrap();
            let back = image::load_from_memory(&bytes).unwrap();
            assert_eq!((back.width(), back.height()), (8, 8));
        }
    }
}
