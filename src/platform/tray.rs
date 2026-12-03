//! System tray / menu bar icon and its context menu.

use anyhow::Result;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::events::{AppEvent, Proxy, post};

const ID_REGION: &str = "capture_region";
const ID_FULLSCREEN: &str = "capture_fullscreen";
const ID_BOARD: &str = "open_board";
const ID_SETTINGS: &str = "settings";
const ID_QUIT: &str = "quit";

/// Owns the tray icon; dropping it removes the icon from the tray.
pub struct Tray {
    _icon: TrayIcon,
}

impl Tray {
    /// Must be called on the main thread after the event loop has started.
    pub fn new(proxy: Proxy, region_accel: &str, fullscreen_accel: &str) -> Result<Self> {
        let menu = Menu::new();
        menu.append_items(&[
            &MenuItem::with_id(
                ID_REGION,
                format!("Capture Region\t{region_accel}"),
                true,
                None,
            ),
            &MenuItem::with_id(
                ID_FULLSCREEN,
                format!("Capture Fullscreen\t{fullscreen_accel}"),
                true,
                None,
            ),
            &MenuItem::with_id(ID_BOARD, "Open Blank Board", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id(ID_SETTINGS, "Settings…", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id(ID_QUIT, "Quit Wonsnap", true, None),
        ])?;

        // Forward menu clicks into the winit loop. The handler runs on whatever thread
        // the platform delivers it on, so it only posts events.
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if let Some(ev) = map_menu_id(&event.id) {
                tracing::debug!("tray menu: {:?}", event.id);
                post(&proxy, ev);
            }
        }));

        let (rgba, size) = render_icon(64);
        let icon = Icon::from_rgba(rgba, size, size)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Wonsnap")
            .with_icon(icon)
            .with_icon_as_template(true)
            .build()?;
        Ok(Self { _icon: tray })
    }
}

fn map_menu_id(id: &MenuId) -> Option<AppEvent> {
    Some(match id.as_ref() {
        ID_REGION => AppEvent::TriggerCaptureRegion,
        ID_FULLSCREEN => AppEvent::TriggerCaptureFullscreen,
        ID_BOARD => AppEvent::OpenBlankBoard,
        ID_SETTINGS => AppEvent::OpenSettings,
        ID_QUIT => AppEvent::Quit,
        _ => return None,
    })
}

/// Procedurally draw a monochrome "viewfinder" glyph (template-style: black on transparent,
/// macOS recolors it for light/dark menu bars).
pub fn render_icon(size: u32) -> (Vec<u8>, u32) {
    use tiny_skia::{Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};

    let mut pixmap = Pixmap::new(size, size).expect("non-zero icon size");
    let s = size as f32;
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(0, 0, 0, 255));
    paint.anti_alias = true;

    let stroke = Stroke {
        width: s * 0.09,
        line_cap: LineCap::Round,
        ..Stroke::default()
    };
    let m = s * 0.12; // margin
    let l = s * 0.26; // corner arm length
    let mut pb = PathBuilder::new();
    for (cx, cy, dx, dy) in [
        (m, m, 1.0, 1.0),
        (s - m, m, -1.0, 1.0),
        (m, s - m, 1.0, -1.0),
        (s - m, s - m, -1.0, -1.0),
    ] {
        pb.move_to(cx + dx * l, cy);
        pb.line_to(cx, cy);
        pb.line_to(cx, cy + dy * l);
    }
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
    if let Some(circle) = PathBuilder::from_circle(s / 2.0, s / 2.0, s * 0.14) {
        pixmap.fill_path(
            &circle,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // tiny-skia stores premultiplied RGBA; convert to straight alpha for the tray APIs.
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    (rgba, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_opaque_and_transparent_pixels() {
        let (rgba, size) = render_icon(32);
        assert_eq!(rgba.len(), (size * size * 4) as usize);
        let alphas: Vec<u8> = rgba.chunks(4).map(|p| p[3]).collect();
        assert!(alphas.contains(&255));
        assert!(alphas.contains(&0));
    }

    #[test]
    fn menu_ids_map_to_events() {
        assert!(matches!(
            map_menu_id(&MenuId::new(ID_QUIT)),
            Some(AppEvent::Quit)
        ));
        assert!(map_menu_id(&MenuId::new("nope")).is_none());
    }
}
