//! Screen capture via `xcap`, normalized across platforms.
//!
//! `xcap` reports monitor geometry in *logical points* on macOS and in *physical pixels*
//! on Windows/X11. Everything leaving this module is expressed explicitly so callers never
//! have to care: images are always at physical resolution.

pub mod overlay;

use image::RgbaImage;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("no monitors found")]
    NoMonitors,
    #[error("screen recording permission has not been granted")]
    PermissionDenied,
    #[error("capture failed: {0}")]
    Backend(#[from] xcap::XCapError),
}

/// One monitor's frozen frame plus where it sits in the desktop.
pub struct MonitorShot {
    pub name: String,
    /// Physical-resolution pixels.
    pub image: RgbaImage,
    /// Monitor origin in the desktop's logical coordinate space (points).
    pub logical_origin: (f32, f32),
    /// Monitor origin in physical pixels, in the same space `winit` reports
    /// `MonitorHandle::position()` in.
    pub physical_origin: (i32, i32),
    pub scale: f32,
}

impl MonitorShot {
    pub fn logical_size(&self) -> (f32, f32) {
        (
            self.image.width() as f32 / self.scale,
            self.image.height() as f32 / self.scale,
        )
    }
}

/// Capture every monitor at physical resolution.
pub fn capture_all() -> Result<Vec<MonitorShot>, CaptureError> {
    if !crate::platform::ensure_capture_permission() {
        return Err(CaptureError::PermissionDenied);
    }
    let monitors = xcap::Monitor::all()?;
    if monitors.is_empty() {
        return Err(CaptureError::NoMonitors);
    }
    let mut shots = Vec::with_capacity(monitors.len());
    for m in monitors {
        let image = m.capture_image()?;
        let scale = m.scale_factor().unwrap_or(1.0).max(0.1);
        let (x, y) = (m.x()?, m.y()?);
        let (logical_origin, physical_origin) = if cfg!(target_os = "macos") {
            // CoreGraphics bounds are in points.
            (
                (x as f32, y as f32),
                (
                    (x as f32 * scale).round() as i32,
                    (y as f32 * scale).round() as i32,
                ),
            )
        } else {
            ((x as f32 / scale, y as f32 / scale), (x, y))
        };
        let name = m.name().unwrap_or_default();
        tracing::debug!(
            "captured {name}: {}x{} px, scale {scale}, origin {physical_origin:?}",
            image.width(),
            image.height()
        );
        shots.push(MonitorShot {
            name,
            image,
            logical_origin,
            physical_origin,
            scale,
        });
    }
    Ok(shots)
}

/// Placement of one monitor in a stitched multi-monitor image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Compute where each monitor goes in a stitched image.
///
/// * `logical_layout = true` (macOS): monitor origins are in points and may have different
///   scale factors, so everything is laid out at the *highest* scale (no detail is lost).
/// * `logical_layout = false` (Windows/X11): origins are already physical pixels; images are
///   placed 1:1.
pub fn stitch_layout(shots: &[MonitorShot], logical_layout: bool) -> (u32, u32, Vec<Placement>) {
    let max_scale = shots.iter().map(|s| s.scale).fold(1.0f32, f32::max);
    let rects: Vec<(f32, f32, f32, f32)> = shots
        .iter()
        .map(|s| {
            if logical_layout {
                let (lw, lh) = s.logical_size();
                (
                    s.logical_origin.0 * max_scale,
                    s.logical_origin.1 * max_scale,
                    lw * max_scale,
                    lh * max_scale,
                )
            } else {
                (
                    s.physical_origin.0 as f32,
                    s.physical_origin.1 as f32,
                    s.image.width() as f32,
                    s.image.height() as f32,
                )
            }
        })
        .collect();
    let min_x = rects.iter().map(|r| r.0).fold(f32::MAX, f32::min);
    let min_y = rects.iter().map(|r| r.1).fold(f32::MAX, f32::min);
    let max_x = rects.iter().map(|r| r.0 + r.2).fold(f32::MIN, f32::max);
    let max_y = rects.iter().map(|r| r.1 + r.3).fold(f32::MIN, f32::max);
    let placements = rects
        .iter()
        .map(|r| Placement {
            x: (r.0 - min_x).round() as u32,
            y: (r.1 - min_y).round() as u32,
            w: r.2.round().max(1.0) as u32,
            h: r.3.round().max(1.0) as u32,
        })
        .collect();
    (
        (max_x - min_x).round() as u32,
        (max_y - min_y).round() as u32,
        placements,
    )
}

/// Stitch all monitors into one image (a single monitor is returned unchanged).
pub fn stitch(mut shots: Vec<MonitorShot>) -> Option<RgbaImage> {
    if shots.len() == 1 {
        return shots.pop().map(|s| s.image);
    }
    if shots.is_empty() {
        return None;
    }
    let (w, h, placements) = stitch_layout(&shots, cfg!(target_os = "macos"));
    let mut out = RgbaImage::new(w, h);
    for (shot, p) in shots.iter().zip(placements) {
        if shot.image.dimensions() == (p.w, p.h) {
            image::imageops::overlay(&mut out, &shot.image, p.x.into(), p.y.into());
        } else {
            let scaled = image::imageops::resize(
                &shot.image,
                p.w,
                p.h,
                image::imageops::FilterType::Lanczos3,
            );
            image::imageops::overlay(&mut out, &scaled, p.x.into(), p.y.into());
        }
    }
    Some(out)
}

/// Crop a selection made on a view that displays `img` stretched over `view_size`
/// (in any unit, typically logical points). Returns `None` for an empty selection.
pub fn crop_view_selection(
    img: &RgbaImage,
    view_size: egui::Vec2,
    selection: egui::Rect,
) -> Option<RgbaImage> {
    let px = view_rect_to_pixels(img.dimensions(), view_size, selection)?;
    Some(image::imageops::crop_imm(img, px.x, px.y, px.w, px.h).to_image())
}

/// Map a rectangle in view coordinates to a clamped pixel rectangle of the source image.
pub fn view_rect_to_pixels(
    (img_w, img_h): (u32, u32),
    view_size: egui::Vec2,
    selection: egui::Rect,
) -> Option<Placement> {
    if view_size.x <= 0.0 || view_size.y <= 0.0 {
        return None;
    }
    let sx = img_w as f32 / view_size.x;
    let sy = img_h as f32 / view_size.y;
    let x0 = (selection.min.x * sx).round().clamp(0.0, img_w as f32) as u32;
    let y0 = (selection.min.y * sy).round().clamp(0.0, img_h as f32) as u32;
    let x1 = (selection.max.x * sx).round().clamp(0.0, img_w as f32) as u32;
    let y1 = (selection.max.y * sy).round().clamp(0.0, img_h as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(Placement {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Rect, pos2, vec2};

    fn shot(w: u32, h: u32, logical: (f32, f32), physical: (i32, i32), scale: f32) -> MonitorShot {
        MonitorShot {
            name: String::new(),
            image: RgbaImage::new(w, h),
            logical_origin: logical,
            physical_origin: physical,
            scale,
        }
    }

    #[test]
    fn hidpi_selection_maps_to_physical_pixels() {
        // 1440x900 pt view of a 2880x1800 px Retina capture.
        let px = view_rect_to_pixels(
            (2880, 1800),
            vec2(1440.0, 900.0),
            Rect::from_min_max(pos2(10.0, 20.0), pos2(110.0, 70.0)),
        )
        .unwrap();
        assert_eq!(
            px,
            Placement {
                x: 20,
                y: 40,
                w: 200,
                h: 100
            }
        );
    }

    #[test]
    fn selection_is_clamped_and_empty_rejected() {
        let px = view_rect_to_pixels(
            (100, 100),
            vec2(100.0, 100.0),
            Rect::from_min_max(pos2(-10.0, 90.0), pos2(50.0, 200.0)),
        )
        .unwrap();
        assert_eq!((px.x, px.y, px.w, px.h), (0, 90, 50, 10));
        assert!(
            view_rect_to_pixels(
                (100, 100),
                vec2(100.0, 100.0),
                Rect::from_min_max(pos2(5.0, 5.0), pos2(5.0, 50.0))
            )
            .is_none()
        );
    }

    #[test]
    fn crop_takes_correct_pixels() {
        let mut img = RgbaImage::new(4, 4);
        img.put_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        // View is 2x2 points (scale 2).
        let out = crop_view_selection(
            &img,
            vec2(2.0, 2.0),
            Rect::from_min_max(pos2(1.0, 1.0), pos2(2.0, 2.0)),
        )
        .unwrap();
        assert_eq!(out.dimensions(), (2, 2));
        assert_eq!(out.get_pixel(0, 0).0, [255, 0, 0, 255]);
    }

    #[test]
    fn stitch_physical_side_by_side() {
        let shots = vec![
            shot(1920, 1080, (0.0, 0.0), (0, 0), 1.0),
            shot(2560, 1440, (1920.0, 0.0), (1920, -200), 1.0),
        ];
        let (w, h, p) = stitch_layout(&shots, false);
        assert_eq!((w, h), (4480, 1440));
        assert_eq!((p[0].x, p[0].y), (0, 200));
        assert_eq!((p[1].x, p[1].y), (1920, 0));
    }

    #[test]
    fn stitch_mixed_dpi_logical_uses_max_scale() {
        // Retina laptop (1440x900 pt @2x) left of a 1920x1080 @1x external display.
        let shots = vec![
            shot(2880, 1800, (0.0, 0.0), (0, 0), 2.0),
            shot(1920, 1080, (1440.0, 0.0), (1440, 0), 1.0),
        ];
        let (w, h, p) = stitch_layout(&shots, true);
        assert_eq!((w, h), (2880 + 3840, 2160));
        assert_eq!(
            p[1],
            Placement {
                x: 2880,
                y: 0,
                w: 3840,
                h: 2160
            }
        );
        let img = stitch(shots).unwrap();
        assert_eq!(img.dimensions(), (6720, 2160));
    }
}
