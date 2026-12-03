//! Settings window: general preferences, hotkeys and cloud accounts.

use anyhow::Result;
use egui::{RichText, Ui};
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

use crate::config::{AppConfig, ExportFormat, secrets};
use crate::editor::ui::ProviderInfo;
use crate::events::ProviderId;
use crate::gfx::EguiWindow;
use crate::platform::hotkey;

pub enum SettingsAction {
    /// Persist config. `Some("")` for a secret means "delete it".
    Save {
        config: Box<AppConfig>,
        gdrive_secret: Option<String>,
        s3_secret: Option<String>,
    },
    Connect(ProviderId),
    Disconnect(ProviderId),
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    General,
    Cloud,
}

pub struct SettingsWindow {
    win: EguiWindow,
    draft: AppConfig,
    saved: AppConfig,
    gdrive_secret: String,
    s3_secret: String,
    has_gdrive_secret: bool,
    has_s3_secret: bool,
    providers: Vec<ProviderInfo>,
    busy: Option<ProviderId>,
    message: Option<(bool, String)>,
    tab: Tab,
    actions: Vec<SettingsAction>,
}

impl SettingsWindow {
    pub fn open(
        el: &ActiveEventLoop,
        config: &AppConfig,
        providers: Vec<ProviderInfo>,
    ) -> Result<Self> {
        let attrs = Window::default_attributes()
            .with_title("Wonsnap Settings")
            .with_inner_size(winit::dpi::LogicalSize::new(640.0, 620.0))
            .with_min_inner_size(winit::dpi::LogicalSize::new(520.0, 420.0));
        let win = EguiWindow::new(el, attrs, [0.12, 0.12, 0.12, 1.0])?;
        win.ctx.set_visuals(egui::Visuals::dark());
        let s = Self {
            win,
            draft: config.clone(),
            saved: config.clone(),
            gdrive_secret: String::new(),
            s3_secret: String::new(),
            has_gdrive_secret: secrets::get(secrets::GDRIVE_CLIENT_SECRET).is_some(),
            has_s3_secret: secrets::get(secrets::S3_SECRET_KEY).is_some(),
            providers,
            busy: None,
            message: None,
            tab: Tab::General,
            actions: Vec::new(),
        };
        s.focus();
        Ok(s)
    }

    pub fn id(&self) -> WindowId {
        self.win.id()
    }

    pub fn focus(&self) {
        crate::platform::activate_app();
        self.win.window.focus_window();
        self.win.window.request_redraw();
    }

    pub fn next_repaint(&self) -> Option<std::time::Instant> {
        self.win.next_repaint()
    }

    pub fn poll_repaint(&mut self, now: std::time::Instant) {
        self.win.poll_repaint(now);
    }

    pub fn take_actions(&mut self) -> Vec<SettingsAction> {
        std::mem::take(&mut self.actions)
    }

    /// Called by the app after config/providers changed.
    pub fn refresh(&mut self, config: &AppConfig, providers: Vec<ProviderInfo>) {
        self.saved = config.clone();
        self.providers = providers;
        self.has_gdrive_secret = secrets::get(secrets::GDRIVE_CLIENT_SECRET).is_some();
        self.has_s3_secret = secrets::get(secrets::S3_SECRET_KEY).is_some();
        self.win.window.request_redraw();
    }

    pub fn set_busy(&mut self, provider: Option<ProviderId>) {
        self.busy = provider;
        self.win.window.request_redraw();
    }

    pub fn set_message(&mut self, ok: bool, msg: impl Into<String>) {
        self.message = Some((ok, msg.into()));
        self.win.window.request_redraw();
    }

    /// Returns `true` when the window should close.
    pub fn window_event(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CloseRequested => return true,
            WindowEvent::RedrawRequested => {
                self.redraw();
                return false;
            }
            _ => {}
        }
        self.win.on_event(event);
        false
    }

    fn is_dirty(&self) -> bool {
        self.draft != self.saved || !self.gdrive_secret.is_empty() || !self.s3_secret.is_empty()
    }

    fn save_action(&mut self) -> SettingsAction {
        let a = SettingsAction::Save {
            config: Box::new(self.draft.clone()),
            gdrive_secret: (!self.gdrive_secret.is_empty())
                .then(|| std::mem::take(&mut self.gdrive_secret)),
            s3_secret: (!self.s3_secret.is_empty()).then(|| std::mem::take(&mut self.s3_secret)),
        };
        self.saved = self.draft.clone();
        a
    }

    fn redraw(&mut self) {
        let mut save = false;
        let mut connect = None;
        let mut disconnect = None;
        let mut clear_gdrive_secret = false;
        let mut clear_s3_secret = false;
        let dirty = self.is_dirty();

        let Self {
            win,
            draft,
            gdrive_secret,
            s3_secret,
            has_gdrive_secret,
            has_s3_secret,
            providers,
            busy,
            message,
            tab,
            ..
        } = self;

        win.redraw(|ctx| {
            egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(tab, Tab::General, "General");
                    ui.selectable_value(tab, Tab::Cloud, "Cloud accounts");
                });
            });
            egui::TopBottomPanel::bottom("buttons").show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(dirty, egui::Button::new("Save")).clicked() {
                        save = true;
                    }
                    if let Some((ok, m)) = message.as_ref() {
                        let color = if *ok {
                            egui::Color32::from_rgb(0x34, 0xc7, 0x59)
                        } else {
                            egui::Color32::from_rgb(0xff, 0x6b, 0x60)
                        };
                        ui.label(RichText::new(m).color(color));
                    } else if dirty {
                        ui.weak("Unsaved changes");
                    }
                });
                ui.add_space(4.0);
            });
            egui::CentralPanel::default().show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| match tab {
                    Tab::General => general_tab(ui, draft, providers),
                    Tab::Cloud => {
                        let r = cloud_tab(
                            ui,
                            draft,
                            gdrive_secret,
                            s3_secret,
                            *has_gdrive_secret,
                            *has_s3_secret,
                            providers,
                            *busy,
                        );
                        connect = r.connect;
                        disconnect = r.disconnect;
                        clear_gdrive_secret = r.clear_gdrive_secret;
                        clear_s3_secret = r.clear_s3_secret;
                    }
                });
            });
        });

        if clear_gdrive_secret || clear_s3_secret {
            let a = SettingsAction::Save {
                config: Box::new(self.draft.clone()),
                gdrive_secret: clear_gdrive_secret.then(String::new),
                s3_secret: clear_s3_secret.then(String::new),
            };
            self.saved = self.draft.clone();
            self.actions.push(a);
        }
        if save || (connect.is_some() && self.is_dirty()) {
            let a = self.save_action();
            self.actions.push(a);
        }
        if let Some(id) = connect {
            self.actions.push(SettingsAction::Connect(id));
        }
        if let Some(id) = disconnect {
            self.actions.push(SettingsAction::Disconnect(id));
        }
        if !self.actions.is_empty() {
            self.win.window.request_redraw();
        }
    }
}

fn general_tab(ui: &mut Ui, cfg: &mut AppConfig, providers: &[ProviderInfo]) {
    ui.heading("Hotkeys");
    ui.weak(
        "Examples: CmdOrCtrl+Shift+4, Alt+Shift+S, Ctrl+PrintScreen. On macOS, \
             Cmd+Shift+3/4 are taken by the system unless you disable them in Keyboard settings.",
    );
    egui::Grid::new("hotkeys").num_columns(3).show(ui, |ui| {
        for (label, value) in [
            ("Capture region", &mut cfg.hotkeys.region),
            ("Capture fullscreen", &mut cfg.hotkeys.fullscreen),
        ] {
            ui.label(label);
            ui.add(egui::TextEdit::singleline(value).desired_width(220.0));
            if value.trim().is_empty() || hotkey::parse(value).is_ok() {
                ui.label("");
            } else {
                ui.colored_label(egui::Color32::from_rgb(0xff, 0x6b, 0x60), "invalid");
            }
            ui.end_row();
        }
    });

    ui.separator();
    ui.heading("After capture");
    ui.checkbox(
        &mut cfg.open_editor_after_capture,
        "Open the editor (otherwise copy straight to the clipboard)",
    );

    ui.separator();
    ui.heading("Export");
    egui::Grid::new("export").num_columns(2).show(ui, |ui| {
        ui.label("Save folder");
        ui.horizontal(|ui| {
            let mut folder = cfg
                .save_folder
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let hint = cfg.effective_save_folder().display().to_string();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut folder)
                        .hint_text(hint)
                        .desired_width(300.0),
                )
                .changed()
            {
                cfg.save_folder = (!folder.trim().is_empty()).then(|| folder.trim().into());
            }
            if ui.button("Browse…").clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                cfg.save_folder = Some(dir);
            }
        });
        ui.end_row();

        ui.label("Format");
        egui::ComboBox::from_id_salt("fmt")
            .selected_text(cfg.export_format.label())
            .show_ui(ui, |ui| {
                for f in ExportFormat::ALL {
                    ui.selectable_value(&mut cfg.export_format, f, f.label());
                }
            });
        ui.end_row();

        ui.label("JPEG quality");
        ui.add(egui::Slider::new(&mut cfg.jpeg_quality, 40..=100));
        ui.end_row();

        ui.label("Padding");
        ui.add(egui::Slider::new(&mut cfg.export_padding, 0..=128).suffix(" px"));
        ui.end_row();

        ui.label("Default uploader");
        let current = cfg
            .default_uploader
            .as_deref()
            .and_then(|id| providers.iter().find(|p| p.id == id))
            .map_or("None", |p| p.name);
        egui::ComboBox::from_id_salt("uploader")
            .selected_text(current)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut cfg.default_uploader, None, "None");
                for p in providers {
                    ui.selectable_value(&mut cfg.default_uploader, Some(p.id.to_owned()), p.name);
                }
            });
        ui.end_row();
    });
    if let Some(path) = AppConfig::path() {
        ui.add_space(8.0);
        ui.weak(format!("Config file: {}", path.display()));
        ui.weak("Secrets (tokens, keys) are stored in the OS keychain, never in this file.");
    }
}

#[derive(Default)]
struct CloudTabResult {
    connect: Option<ProviderId>,
    disconnect: Option<ProviderId>,
    clear_gdrive_secret: bool,
    clear_s3_secret: bool,
}

#[allow(clippy::too_many_arguments)]
fn cloud_tab(
    ui: &mut Ui,
    cfg: &mut AppConfig,
    gdrive_secret: &mut String,
    s3_secret: &mut String,
    has_gdrive_secret: bool,
    has_s3_secret: bool,
    providers: &[ProviderInfo],
    busy: Option<ProviderId>,
) -> CloudTabResult {
    let mut r = CloudTabResult::default();
    let ready = |id: &str| providers.iter().any(|p| p.id == id && p.ready);

    // ---- Google Drive ----------------------------------------------------------------
    provider_header(ui, "Google Drive", ready("gdrive"));
    ui.weak(
        "Google Cloud Console → APIs & Services: enable the Google Drive API, then create an \
         OAuth client of type \"Desktop app\". Paste its client ID and secret here.",
    );
    egui::Grid::new("gdrive").num_columns(2).show(ui, |ui| {
        ui.label("Client ID");
        ui.add(egui::TextEdit::singleline(&mut cfg.gdrive.client_id).desired_width(360.0));
        ui.end_row();
        ui.label("Client secret");
        ui.horizontal(|ui| {
            secret_field(ui, gdrive_secret, has_gdrive_secret);
            if has_gdrive_secret && ui.small_button("Clear").clicked() {
                r.clear_gdrive_secret = true;
            }
        });
        ui.end_row();
    });
    connect_row(
        ui,
        "gdrive",
        ready("gdrive"),
        !cfg.gdrive.client_id.trim().is_empty(),
        busy,
        &mut r,
    );

    ui.separator();
    // ---- OneDrive --------------------------------------------------------------------
    provider_header(ui, "OneDrive", ready("onedrive"));
    ui.weak(
        "Azure Portal → App registrations → New registration (any account type). Under \
         Authentication add the \"Mobile and desktop applications\" platform with redirect URI \
         http://localhost and enable public client flows. Paste the Application (client) ID.",
    );
    egui::Grid::new("onedrive").num_columns(2).show(ui, |ui| {
        ui.label("Client ID");
        ui.add(egui::TextEdit::singleline(&mut cfg.onedrive.client_id).desired_width(360.0));
        ui.end_row();
        ui.label("Tenant");
        ui.add(
            egui::TextEdit::singleline(&mut cfg.onedrive.tenant)
                .hint_text("common")
                .desired_width(200.0),
        );
        ui.end_row();
    });
    connect_row(
        ui,
        "onedrive",
        ready("onedrive"),
        !cfg.onedrive.client_id.trim().is_empty(),
        busy,
        &mut r,
    );

    ui.separator();
    // ---- S3 --------------------------------------------------------------------------
    provider_header(
        ui,
        "S3-compatible (AWS S3, Cloudflare R2, MinIO…)",
        ready("s3"),
    );
    ui.weak(
        "Links use the public base URL if set (e.g. an R2 public bucket or CDN domain), \
         otherwise a presigned link valid for 7 days.",
    );
    egui::Grid::new("s3").num_columns(2).show(ui, |ui| {
        let s3 = &mut cfg.s3;
        for (label, value, hint) in [
            (
                "Endpoint",
                &mut s3.endpoint,
                "https://<account>.r2.cloudflarestorage.com",
            ),
            ("Region", &mut s3.region, "auto / us-east-1"),
            ("Bucket", &mut s3.bucket, ""),
            ("Access key ID", &mut s3.access_key_id, ""),
            ("Key prefix", &mut s3.key_prefix, "wonsnap/"),
            (
                "Public base URL",
                &mut s3.public_base_url,
                "https://shots.example.com (optional)",
            ),
        ] {
            ui.label(label);
            ui.add(
                egui::TextEdit::singleline(value)
                    .hint_text(hint)
                    .desired_width(360.0),
            );
            ui.end_row();
        }
        ui.label("Secret access key");
        ui.horizontal(|ui| {
            secret_field(ui, s3_secret, has_s3_secret);
            if has_s3_secret && ui.small_button("Clear").clicked() {
                r.clear_s3_secret = true;
            }
        });
        ui.end_row();
        ui.label("");
        ui.checkbox(
            &mut s3.path_style,
            "Path-style URLs (required for MinIO and R2)",
        );
        ui.end_row();
    });
    ui.horizontal(|ui| {
        let configured = !cfg.s3.endpoint.trim().is_empty()
            && !cfg.s3.bucket.trim().is_empty()
            && !cfg.s3.access_key_id.trim().is_empty()
            && (has_s3_secret || !s3_secret.is_empty());
        if busy == Some("s3") {
            ui.add(egui::Spinner::new());
            ui.label("Testing…");
        } else if ui
            .add_enabled(
                configured && busy.is_none(),
                egui::Button::new("Save & test connection"),
            )
            .clicked()
        {
            r.connect = Some("s3");
        }
    });
    r
}

fn provider_header(ui: &mut Ui, name: &str, ready: bool) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.heading(name);
        if ready {
            ui.colored_label(egui::Color32::from_rgb(0x34, 0xc7, 0x59), "● connected");
        } else {
            ui.weak("○ not connected");
        }
    });
}

fn secret_field(ui: &mut Ui, value: &mut String, stored: bool) {
    let hint = if stored {
        "•••••••• (stored in keychain)"
    } else {
        ""
    };
    ui.add(
        egui::TextEdit::singleline(value)
            .password(true)
            .hint_text(hint)
            .desired_width(280.0),
    );
}

fn connect_row(
    ui: &mut Ui,
    id: ProviderId,
    ready: bool,
    configured: bool,
    busy: Option<ProviderId>,
    r: &mut CloudTabResult,
) {
    ui.horizontal(|ui| {
        if busy == Some(id) {
            ui.add(egui::Spinner::new());
            ui.label("Waiting for browser sign-in…");
        } else {
            let label = if ready {
                "Reconnect"
            } else {
                "Save & connect…"
            };
            if ui
                .add_enabled(configured && busy.is_none(), egui::Button::new(label))
                .on_disabled_hover_text("Enter a client ID first")
                .clicked()
            {
                r.connect = Some(id);
            }
            if ready && ui.button("Disconnect").clicked() {
                r.disconnect = Some(id);
            }
        }
    });
}
