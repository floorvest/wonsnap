//! A single on-demand OS window rendered with `egui` on `wgpu`.
//!
//! Every UI surface (capture overlay, editor, settings) owns one of these. Dropping it
//! releases the window, the wgpu surface, device and all textures, so the tray-resident
//! idle state holds no GPU resources.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use egui::ViewportId;
use egui_wgpu::WgpuConfiguration;
use egui_wgpu::winit::Painter;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowAttributes, WindowId};

pub struct EguiWindow {
    // Field order matters: the painter (and its surface) must drop before the window.
    painter: Painter,
    state: egui_winit::State,
    pub ctx: egui::Context,
    pub window: Arc<Window>,
    next_repaint: Option<Instant>,
    clear_color: [f32; 4],
    max_texture_side: usize,
}

impl EguiWindow {
    pub fn new(
        el: &ActiveEventLoop,
        attrs: WindowAttributes,
        clear_color: [f32; 4],
    ) -> Result<Self> {
        let window = Arc::new(el.create_window(attrs).context("creating window")?);
        let ctx = egui::Context::default();
        egui_extras_install(&ctx);

        let mut painter = pollster::block_on(Painter::new(
            ctx.clone(),
            WgpuConfiguration::default(),
            1,
            None,
            false,
            true,
        ));
        pollster::block_on(painter.set_window(ViewportId::ROOT, Some(window.clone())))
            .context("initializing wgpu surface")?;
        let max_texture_side = painter.max_texture_side().unwrap_or(2048);

        let state = egui_winit::State::new(
            ctx.clone(),
            ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(max_texture_side),
        );

        Ok(Self {
            painter,
            state,
            ctx,
            window,
            next_repaint: Some(Instant::now()),
            clear_color,
            max_texture_side,
        })
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    pub fn max_texture_side(&self) -> usize {
        self.max_texture_side
    }

    /// Feed a window event to egui. Returns `true` if egui consumed it.
    pub fn on_event(&mut self, event: &WindowEvent) -> bool {
        if let WindowEvent::Resized(size) = event
            && let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        {
            self.painter.on_window_resized(ViewportId::ROOT, w, h);
        }
        let resp = self.state.on_window_event(&self.window, event);
        if resp.repaint {
            self.window.request_redraw();
        }
        resp.consumed
    }

    /// Run one egui frame and present it.
    pub fn redraw(&mut self, run_ui: impl FnMut(&egui::Context)) {
        let raw = self.state.take_egui_input(&self.window);
        let out = self.ctx.run(raw, run_ui);
        self.state
            .handle_platform_output(&self.window, out.platform_output);
        let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        self.painter.paint_and_update_textures(
            ViewportId::ROOT,
            out.pixels_per_point,
            self.clear_color,
            &prims,
            &out.textures_delta,
            Vec::new(),
        );

        let delay = out
            .viewport_output
            .get(&ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        self.next_repaint = if delay.is_zero() {
            self.window.request_redraw();
            None
        } else {
            Instant::now().checked_add(delay)
        };
    }

    /// Earliest time this window wants another frame (for `ControlFlow::WaitUntil`).
    pub fn next_repaint(&self) -> Option<Instant> {
        self.next_repaint
    }

    /// Request a redraw if the scheduled repaint time has passed.
    pub fn poll_repaint(&mut self, now: Instant) {
        if self.next_repaint.is_some_and(|t| t <= now) {
            self.next_repaint = None;
            self.window.request_redraw();
        }
    }
}

impl Drop for EguiWindow {
    fn drop(&mut self) {
        self.painter.destroy();
    }
}

/// Global egui style tweaks shared by every Wonsnap window.
fn egui_extras_install(ctx: &egui::Context) {
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    ctx.style_mut(|s| {
        s.spacing.button_padding = egui::vec2(8.0, 4.0);
        s.interaction.tooltip_delay = 0.3;
    });
}

/// Combine the deadlines of several windows.
pub fn earliest(deadlines: impl IntoIterator<Item = Option<Instant>>) -> Option<Instant> {
    deadlines.into_iter().flatten().min()
}

/// Convert an `RgbaImage` to egui's `ColorImage`, downscaling so neither side exceeds
/// `max_side` (GPU limit). The full-resolution source is never modified.
pub fn to_color_image(img: &image::RgbaImage, max_side: usize) -> egui::ColorImage {
    let (w, h) = img.dimensions();
    let longest = w.max(h) as usize;
    if longest <= max_side {
        return egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
    }
    let s = max_side as f32 / longest as f32;
    let nw = ((w as f32 * s).round() as u32).max(1);
    let nh = ((h as f32 * s).round() as u32).max(1);
    let small = image::imageops::resize(img, nw, nh, image::imageops::FilterType::Triangle);
    egui::ColorImage::from_rgba_unmultiplied([nw as usize, nh as usize], small.as_raw())
}
