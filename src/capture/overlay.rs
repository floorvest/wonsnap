//! Borderless, always-on-top "freeze & select" overlay.
//!
//! One window per monitor shows that monitor's frozen frame dimmed by 40%; the dragged
//! selection is shown at full brightness with a live `W × H` badge (physical pixels).
//! Releasing the mouse crops the physical-resolution capture. `Esc` / right-click cancels;
//! a plain click (no drag) captures the whole monitor under the cursor.

use anyhow::Result;
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle};
use image::RgbaImage;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId, WindowLevel};

use super::{MonitorShot, crop_view_selection, view_rect_to_pixels};
use crate::gfx::{EguiWindow, to_color_image};

const DIM: Color32 = Color32::from_black_alpha(102); // 40% black
const ACCENT: Color32 = Color32::from_rgb(0x3d, 0x8b, 0xff);

pub enum OverlayOutcome {
    Completed(RgbaImage),
    Cancelled,
}

struct Screen {
    win: EguiWindow,
    shot: MonitorShot,
    texture: Option<TextureHandle>,
    shown: bool,
}

/// An active selection: which screen it's on and its two corners (in that window's points).
#[derive(Clone, Copy)]
struct Selection {
    screen: usize,
    a: Pos2,
    b: Pos2,
}

impl Selection {
    fn rect(&self) -> Rect {
        Rect::from_two_pos(self.a, self.b)
    }
}

pub struct Overlay {
    screens: Vec<Screen>,
    selection: Option<Selection>,
    outcome: Option<OverlayOutcome>,
}

impl Overlay {
    pub fn open(el: &ActiveEventLoop, shots: Vec<MonitorShot>) -> Result<Self> {
        let mut screens = Vec::with_capacity(shots.len());
        for shot in shots {
            let (lw, lh) = shot.logical_size();
            let mut attrs = Window::default_attributes()
                .with_title(format!("Wonsnap Capture — {}", shot.name))
                .with_decorations(false)
                .with_resizable(false)
                .with_visible(false)
                .with_window_level(WindowLevel::AlwaysOnTop);

            #[cfg(target_os = "macos")]
            {
                // Native fullscreen would animate into a new Space; instead cover the
                // display exactly (CG points == winit logical units on macOS) and raise the
                // window level above the menu bar afterwards.
                attrs = attrs
                    .with_position(LogicalPosition::new(
                        shot.logical_origin.0 as f64,
                        shot.logical_origin.1 as f64,
                    ))
                    .with_inner_size(LogicalSize::new(lw as f64, lh as f64));
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (
                    LogicalPosition::<f64>::new(0.0, 0.0),
                    LogicalSize::new(lw, lh),
                );
                let monitor = nearest_monitor(el, shot.physical_origin);
                attrs = attrs.with_fullscreen(Some(winit::window::Fullscreen::Borderless(monitor)));
                #[cfg(target_os = "windows")]
                {
                    use winit::platform::windows::WindowAttributesExtWindows;
                    attrs = attrs.with_skip_taskbar(true);
                }
            }

            let win = EguiWindow::new(el, attrs, [0.0, 0.0, 0.0, 1.0])?;
            win.window.request_redraw();
            screens.push(Screen {
                win,
                shot,
                texture: None,
                shown: false,
            });
        }
        Ok(Self {
            screens,
            selection: None,
            outcome: None,
        })
    }

    pub fn owns(&self, id: WindowId) -> bool {
        self.screens.iter().any(|s| s.win.id() == id)
    }

    pub fn next_repaint(&self) -> Option<std::time::Instant> {
        crate::gfx::earliest(self.screens.iter().map(|s| s.win.next_repaint()))
    }

    pub fn poll_repaint(&mut self, now: std::time::Instant) {
        for s in &mut self.screens {
            s.win.poll_repaint(now);
        }
    }

    /// Handle an event for one of our windows. Returns the outcome once the user finishes.
    pub fn window_event(&mut self, id: WindowId, event: &WindowEvent) -> Option<OverlayOutcome> {
        let idx = self.screens.iter().position(|s| s.win.id() == id)?;

        match event {
            WindowEvent::KeyboardInput { event: k, .. }
                if k.state == ElementState::Pressed
                    && k.logical_key == Key::Named(NamedKey::Escape) =>
            {
                return Some(OverlayOutcome::Cancelled);
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => return Some(OverlayOutcome::Cancelled),
            WindowEvent::CloseRequested => return Some(OverlayOutcome::Cancelled),
            WindowEvent::RedrawRequested => {
                self.redraw(idx);
                return self.outcome.take();
            }
            _ => {}
        }
        self.screens[idx].win.on_event(event);
        None
    }

    fn redraw(&mut self, idx: usize) {
        let Self {
            screens,
            selection,
            outcome,
        } = self;
        let screen = &mut screens[idx];
        let max_side = screen.win.max_texture_side();
        let Screen {
            win, shot, texture, ..
        } = screen;

        win.redraw(|ctx| {
            let tex = texture.get_or_insert_with(|| {
                ctx.load_texture(
                    "frozen",
                    to_color_image(&shot.image, max_side),
                    egui::TextureOptions::LINEAR,
                )
            });
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let full = ctx.screen_rect();
                    let painter = ui.painter();
                    painter.image(
                        tex.id(),
                        full,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );

                    let resp = ui.interact(full, ui.id().with("select"), Sense::click_and_drag());
                    let pointer = ctx.input(|i| i.pointer.latest_pos());

                    if resp.drag_started()
                        && let Some(p) = resp.interact_pointer_pos()
                    {
                        *selection = Some(Selection {
                            screen: idx,
                            a: p,
                            b: p,
                        });
                    }
                    if resp.dragged()
                        && let (Some(sel), Some(p)) = (selection.as_mut(), pointer)
                        && sel.screen == idx
                    {
                        sel.b = p.clamp(full.min, full.max);
                    }

                    let active = selection.filter(|s| s.screen == idx).map(|s| s.rect());
                    match active {
                        Some(sel) => paint_selection(painter, full, sel, shot),
                        None => {
                            painter.rect_filled(full, 0.0, DIM);
                            if let Some(p) = pointer {
                                paint_crosshair(painter, full, p);
                            }
                        }
                    }

                    if resp.drag_stopped() {
                        if let Some(sel) = active {
                            *outcome = crop_view_selection(&shot.image, full.size(), sel)
                                .map(OverlayOutcome::Completed);
                        }
                        *selection = None;
                    } else if resp.clicked() {
                        // Click without drag = whole monitor.
                        *outcome = Some(OverlayOutcome::Completed(shot.image.clone()));
                    }
                });

            // Continuous repaint while hovering for the crosshair.
            ctx.request_repaint();
        });

        if !screen.shown {
            screen.shown = true;
            screen.win.window.set_visible(true);
            crate::platform::raise_overlay(&screen.win.window);
            screen.win.window.focus_window();
        }
    }
}

fn paint_selection(painter: &egui::Painter, full: Rect, sel: Rect, shot: &MonitorShot) {
    // Dim the four regions around the selection, leaving it at 100% brightness.
    for r in [
        Rect::from_min_max(full.min, Pos2::new(full.max.x, sel.min.y)),
        Rect::from_min_max(Pos2::new(full.min.x, sel.max.y), full.max),
        Rect::from_min_max(
            Pos2::new(full.min.x, sel.min.y),
            Pos2::new(sel.min.x, sel.max.y),
        ),
        Rect::from_min_max(
            Pos2::new(sel.max.x, sel.min.y),
            Pos2::new(full.max.x, sel.max.y),
        ),
    ] {
        if r.is_positive() {
            painter.rect_filled(r, 0.0, DIM);
        }
    }
    painter.rect_stroke(sel, 0.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
    for c in [
        sel.left_top(),
        sel.right_top(),
        sel.left_bottom(),
        sel.right_bottom(),
    ] {
        painter.circle_filled(c, 3.5, ACCENT);
    }

    let px = view_rect_to_pixels(shot.image.dimensions(), full.size(), sel);
    let label = px.map_or_else(|| "0 × 0".to_owned(), |p| format!("{} × {}", p.w, p.h));
    let font = FontId::monospace(13.0);
    let galley = painter.layout_no_wrap(label, font, Color32::WHITE);
    let pad = egui::vec2(6.0, 3.0);
    let size = galley.size() + pad * 2.0;
    // Above the selection if there's room, otherwise inside its top-left corner.
    let mut pos = sel.left_top() - egui::vec2(0.0, size.y + 4.0);
    if pos.y < full.min.y {
        pos = sel.left_top() + egui::vec2(4.0, 4.0);
    }
    pos.x = pos
        .x
        .clamp(full.min.x, (full.max.x - size.x).max(full.min.x));
    let badge = Rect::from_min_size(pos, size);
    painter.rect_filled(badge, 4.0, Color32::from_black_alpha(200));
    painter.galley(badge.min + pad, galley, Color32::WHITE);
}

fn paint_crosshair(painter: &egui::Painter, full: Rect, p: Pos2) {
    let s = Stroke::new(1.0, Color32::from_white_alpha(90));
    painter.hline(full.x_range(), p.y, s);
    painter.vline(p.x, full.y_range(), s);
    painter.text(
        p + egui::vec2(12.0, 12.0),
        Align2::LEFT_TOP,
        "Drag to select · Click for full screen · Esc to cancel",
        FontId::proportional(12.0),
        Color32::from_white_alpha(200),
    );
}

#[cfg(not(target_os = "macos"))]
fn nearest_monitor(
    el: &ActiveEventLoop,
    physical_origin: (i32, i32),
) -> Option<winit::monitor::MonitorHandle> {
    el.available_monitors().min_by_key(|m| {
        let p = m.position();
        let dx = i64::from(p.x - physical_origin.0);
        let dy = i64::from(p.y - physical_origin.1);
        dx * dx + dy * dy
    })
}
