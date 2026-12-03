//! Core application state machine.
//!
//! States: *Idle* (tray only, no windows) → *Capturing* (overlay windows) → *Editing*
//! (editor window) with an optional *Settings* window. Windows are created on demand and
//! dropped — with all their GPU resources — as soon as they close.

use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::window::WindowId;

use crate::capture::{
    self,
    overlay::{Overlay, OverlayOutcome},
};
use crate::cloud::{self, UploadManager};
use crate::config::AppConfig;
use crate::editor::ui::UploadUi;
use crate::editor::{Editor, EditorAction, ExportPrefs, ExportTarget, export};
use crate::events::{AppEvent, Proxy, post};
use crate::platform::{self, hotkey::Hotkeys, tray::Tray};
use crate::settings::{SettingsAction, SettingsWindow};

/// Delay between hiding our own windows and grabbing the screen.
const HIDE_BEFORE_CAPTURE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureKind {
    Region,
    Fullscreen,
}

pub struct App {
    proxy: Proxy,
    rt: Handle,
    config: AppConfig,
    tray: Option<Tray>,
    hotkeys: Option<Hotkeys>,
    overlay: Option<Overlay>,
    editor: Option<Editor>,
    settings: Option<SettingsWindow>,
    uploads: UploadManager,
    /// Capture scheduled to run after our own windows had time to hide.
    pending_capture: Option<(Instant, CaptureKind)>,
    /// The editor was hidden for a capture and must come back afterwards.
    restore_editor: bool,
    clipboard: Option<arboard::Clipboard>,
}

impl App {
    pub fn new(proxy: Proxy, rt: Handle) -> Self {
        let config = AppConfig::load();
        Self {
            proxy,
            rt,
            uploads: UploadManager::new(&config),
            settings: None,
            config,
            tray: None,
            hotkeys: None,
            overlay: None,
            editor: None,
            pending_capture: None,
            restore_editor: false,
            clipboard: None,
        }
    }

    fn init(&mut self) {
        platform::init_platform();
        match Tray::new(
            self.proxy.clone(),
            &self.config.hotkeys.region,
            &self.config.hotkeys.fullscreen,
        ) {
            Ok(t) => self.tray = Some(t),
            Err(e) => tracing::error!("failed to create tray icon: {e:#}"),
        }
        match Hotkeys::new(self.proxy.clone()) {
            Ok(mut h) => {
                for err in h.apply(&self.config.hotkeys) {
                    notify("Hotkey unavailable", &err);
                }
                self.hotkeys = Some(h);
            }
            Err(e) => tracing::error!("global hotkeys unavailable: {e:#}"),
        }
        tracing::info!("Wonsnap is running in the system tray");

        // Developer/scripting conveniences: `wonsnap --board | --settings | --capture`.
        for arg in std::env::args().skip(1) {
            match arg.as_str() {
                "--board" => post(&self.proxy, AppEvent::OpenBlankBoard),
                "--settings" => post(&self.proxy, AppEvent::OpenSettings),
                "--capture" => post(&self.proxy, AppEvent::TriggerCaptureRegion),
                "--capture-fullscreen" => post(&self.proxy, AppEvent::TriggerCaptureFullscreen),
                other => tracing::warn!("unknown argument {other}"),
            }
        }
    }

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            match arboard::Clipboard::new() {
                Ok(c) => self.clipboard = Some(c),
                Err(e) => tracing::warn!("clipboard unavailable: {e}"),
            }
        }
        self.clipboard.as_mut()
    }

    fn export_prefs(&self) -> ExportPrefs {
        ExportPrefs {
            folder: self.config.effective_save_folder(),
            format: self.config.export_format,
            padding: self.config.export_padding,
        }
    }

    fn upload_ui(&self) -> UploadUi {
        let providers = self.uploads.infos();
        let selected = self
            .config
            .default_uploader
            .as_deref()
            .and_then(|id| providers.iter().find(|p| p.id == id))
            .or_else(|| providers.iter().find(|p| p.ready))
            .map(|p| p.id);
        UploadUi {
            providers,
            selected,
            busy: self.editor.as_ref().is_some_and(|e| e.upload.busy),
        }
    }

    /// Rebuild providers after config/credential changes and push state to open windows.
    fn refresh_cloud(&mut self) {
        self.uploads = UploadManager::new(&self.config);
        let ui = self.upload_ui();
        let prefs = self.export_prefs();
        if let Some(ed) = self.editor.as_mut() {
            ed.upload = ui;
            ed.prefs = prefs;
            ed.request_redraw();
        }
        if let Some(s) = self.settings.as_mut() {
            s.refresh(&self.config, self.uploads.infos());
        }
    }

    // ---- settings ------------------------------------------------------------------------

    fn open_settings(&mut self, el: &ActiveEventLoop) {
        if let Some(s) = &self.settings {
            s.focus();
            return;
        }
        match SettingsWindow::open(el, &self.config, self.uploads.infos()) {
            Ok(s) => self.settings = Some(s),
            Err(e) => tracing::error!("cannot open settings: {e:#}"),
        }
    }

    fn drain_settings_actions(&mut self) {
        let Some(actions) = self.settings.as_mut().map(SettingsWindow::take_actions) else {
            return;
        };
        for action in actions {
            match action {
                SettingsAction::Save {
                    config,
                    gdrive_secret,
                    s3_secret,
                } => self.apply_settings(*config, gdrive_secret, s3_secret),
                SettingsAction::Connect(id) => self.connect_provider(id),
                SettingsAction::Disconnect(id) => {
                    if let Some(p) = self.uploads.get(id) {
                        let proxy = self.proxy.clone();
                        self.rt.spawn(async move {
                            p.sign_out().await;
                            post(
                                &proxy,
                                AppEvent::AuthFinished {
                                    provider: p.id(),
                                    result: Err("signed out".into()),
                                },
                            );
                        });
                    }
                }
            }
        }
    }

    fn apply_settings(
        &mut self,
        config: AppConfig,
        gdrive_secret: Option<String>,
        s3_secret: Option<String>,
    ) {
        let mut errors = Vec::new();
        for (key, value) in [
            (crate::config::secrets::GDRIVE_CLIENT_SECRET, gdrive_secret),
            (crate::config::secrets::S3_SECRET_KEY, s3_secret),
        ] {
            match value.as_deref() {
                None => {}
                Some("") => crate::config::secrets::delete(key),
                Some(v) => {
                    if let Err(e) = crate::config::secrets::set(key, v) {
                        errors.push(format!("keychain: {e:#}"));
                    }
                }
            }
        }
        if config.hotkeys != self.config.hotkeys
            && let Some(h) = self.hotkeys.as_mut()
        {
            errors.extend(h.apply(&config.hotkeys));
        }
        self.config = config;
        if let Err(e) = self.config.save() {
            errors.push(format!("{e:#}"));
        }
        self.refresh_cloud();
        if let Some(s) = self.settings.as_mut() {
            if errors.is_empty() {
                s.set_message(true, "Saved");
            } else {
                s.set_message(false, errors.join("; "));
            }
        }
    }

    fn connect_provider(&mut self, id: crate::events::ProviderId) {
        let Some(provider) = self.uploads.get(id) else {
            return;
        };
        if let Some(s) = self.settings.as_mut() {
            s.set_busy(Some(id));
        }
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            let result = provider.authenticate().await.map_err(|e| format!("{e:#}"));
            post(
                &proxy,
                AppEvent::AuthFinished {
                    provider: provider.id(),
                    result,
                },
            );
        });
    }

    // ---- capture -------------------------------------------------------------------------

    fn request_capture(&mut self, kind: CaptureKind) {
        if self.overlay.is_some() || self.pending_capture.is_some() {
            tracing::debug!("capture already in progress");
            return;
        }
        let mut at = Instant::now();
        if let Some(ed) = self.editor.as_ref().filter(|e| e.is_visible()) {
            // Don't capture our own editor window.
            ed.set_visible(false);
            self.restore_editor = true;
            at += HIDE_BEFORE_CAPTURE;
        }
        self.pending_capture = Some((at, kind));
    }

    fn run_capture(&mut self, el: &ActiveEventLoop, kind: CaptureKind) {
        let shots = match capture::capture_all() {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("{e}");
                notify("Capture failed", &e.to_string());
                self.finish_capture();
                return;
            }
        };
        match kind {
            CaptureKind::Fullscreen => match capture::stitch(shots) {
                Some(img) => post(&self.proxy, AppEvent::CaptureCompleted(img)),
                None => self.finish_capture(),
            },
            CaptureKind::Region => match Overlay::open(el, shots) {
                Ok(o) => self.overlay = Some(o),
                Err(e) => {
                    tracing::error!("cannot open capture overlay: {e:#}");
                    self.finish_capture();
                }
            },
        }
    }

    /// Bring the editor back if it was hidden for the capture.
    fn finish_capture(&mut self) {
        if std::mem::take(&mut self.restore_editor)
            && let Some(ed) = &self.editor
        {
            ed.focus();
        }
    }

    fn on_capture(&mut self, el: &ActiveEventLoop, img: image::RgbaImage) {
        let (w, h) = img.dimensions();
        tracing::info!("captured {w}x{h}");
        if !self.config.open_editor_after_capture && self.editor.is_none() {
            // Quick mode: straight to the clipboard.
            let data = arboard::ImageData {
                width: w as usize,
                height: h as usize,
                bytes: img.into_raw().into(),
            };
            if let Some(Err(e)) = self.clipboard().map(|cb| cb.set_image(data)) {
                tracing::warn!("copy to clipboard failed: {e}");
            } else {
                notify(
                    "Screenshot copied",
                    &format!("{w}×{h} image is on the clipboard"),
                );
            }
            return;
        }
        self.restore_editor = false;
        if let Some(ed) = self.ensure_editor(el) {
            ed.add_image(img);
            ed.focus();
        }
    }

    // ---- editor --------------------------------------------------------------------------

    fn ensure_editor(&mut self, el: &ActiveEventLoop) -> Option<&mut Editor> {
        if self.editor.is_none() {
            match Editor::open(el, self.export_prefs(), self.upload_ui()) {
                Ok(e) => self.editor = Some(e),
                Err(e) => {
                    tracing::error!("cannot open editor: {e:#}");
                    notify("Wonsnap", &format!("Cannot open editor: {e:#}"));
                }
            }
        }
        self.editor.as_mut()
    }

    fn drain_editor_actions(&mut self) {
        let Some(actions) = self.editor.as_mut().map(Editor::take_actions) else {
            return;
        };
        for action in actions {
            match action {
                EditorAction::CaptureRegion => self.request_capture(CaptureKind::Region),
                EditorAction::OpenSettings => post(&self.proxy, AppEvent::OpenSettings),
                EditorAction::SelectUploader(id) => {
                    self.config.default_uploader = Some(id.to_owned());
                    if let Err(e) = self.config.save() {
                        tracing::warn!("saving config: {e:#}");
                    }
                }
                EditorAction::LoadFiles(paths) => {
                    let proxy = self.proxy.clone();
                    self.rt.spawn_blocking(move || {
                        let mut images = Vec::new();
                        let mut errors = Vec::new();
                        for p in paths {
                            match image::open(&p) {
                                Ok(img) => images.push(img.to_rgba8()),
                                Err(e) => errors.push(format!("{}: {e}", p.display())),
                            }
                        }
                        post(&proxy, AppEvent::ImagesLoaded { images, errors });
                    });
                }
                EditorAction::Export { target, format } => self.export(target, format),
            }
        }
    }

    fn export(&mut self, target: ExportTarget, format: crate::config::ExportFormat) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let items = ed.snapshot();
        let padding = ed.prefs.padding;
        let ppp = ed.pixels_per_point();
        let quality = self.config.jpeg_quality;
        let proxy = self.proxy.clone();
        match target {
            ExportTarget::Save(path) => {
                ed.set_status("Saving…");
                self.rt.spawn(async move {
                    let encoded = tokio::task::spawn_blocking(move || {
                        export::render_and_encode(&items, padding, ppp, format, quality)
                    })
                    .await;
                    let result = match encoded {
                        Ok(Ok(bytes)) => tokio::fs::write(&path, bytes)
                            .await
                            .map_err(|e| format!("{}: {e}", path.display())),
                        Ok(Err(e)) => Err(format!("{e:#}")),
                        Err(e) => Err(format!("export task failed: {e}")),
                    };
                    post(
                        &proxy,
                        match result {
                            Ok(()) => AppEvent::ExportSaved { path },
                            Err(error) => AppEvent::ExportFailed { error },
                        },
                    );
                });
            }
            ExportTarget::Upload(provider_id) => {
                let Some(provider) = self.uploads.get(provider_id) else {
                    ed.set_status("Unknown cloud provider");
                    return;
                };
                post(
                    &proxy,
                    AppEvent::UploadStarted {
                        provider: provider.display_name().to_owned(),
                    },
                );
                self.rt.spawn(async move {
                    let encoded = tokio::task::spawn_blocking(move || {
                        export::render_and_encode(&items, padding, ppp, format, quality)
                    })
                    .await;
                    let result = match encoded {
                        Ok(Ok(bytes)) => {
                            let name = cloud::default_filename(format.extension());
                            provider
                                .upload(&name, bytes, format.mime())
                                .await
                                .map_err(|e| format!("{e:#}"))
                        }
                        Ok(Err(e)) => Err(format!("{e:#}")),
                        Err(e) => Err(format!("export task failed: {e}")),
                    };
                    post(
                        &proxy,
                        match result {
                            Ok(url) => AppEvent::UploadSucceeded { url },
                            Err(error) => AppEvent::UploadFailed { error },
                        },
                    );
                });
            }
        }
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn new_events(&mut self, _el: &ActiveEventLoop, cause: StartCause) {
        if cause == StartCause::Init {
            self.init();
        }
    }

    fn resumed(&mut self, _el: &ActiveEventLoop) {}

    fn user_event(&mut self, el: &ActiveEventLoop, event: AppEvent) {
        tracing::debug!("event: {event:?}");
        match event {
            AppEvent::TriggerCaptureRegion => self.request_capture(CaptureKind::Region),
            AppEvent::TriggerCaptureFullscreen => self.request_capture(CaptureKind::Fullscreen),
            AppEvent::OpenBlankBoard => {
                if let Some(ed) = self.ensure_editor(el) {
                    ed.focus();
                }
            }
            AppEvent::CaptureCompleted(img) => self.on_capture(el, img),
            AppEvent::CaptureCancelled => {
                tracing::info!("capture cancelled");
                self.finish_capture();
            }
            AppEvent::ImagesLoaded { images, errors } => {
                if let Some(ed) = self.editor.as_mut() {
                    let n = images.len();
                    for img in images {
                        ed.add_image(img);
                    }
                    if errors.is_empty() {
                        ed.set_status(format!("Added {n} image(s)"));
                    } else {
                        ed.set_status(format!("Could not open: {}", errors.join("; ")));
                    }
                }
            }
            AppEvent::ExportSaved { path } => {
                tracing::info!("saved {}", path.display());
                if let Some(ed) = self.editor.as_mut() {
                    ed.set_status(format!("Saved to {}", path.display()));
                }
            }
            AppEvent::ExportFailed { error } => {
                tracing::error!("export failed: {error}");
                if let Some(ed) = self.editor.as_mut() {
                    ed.set_status(format!("Export failed: {error}"));
                }
            }
            AppEvent::OpenSettings => self.open_settings(el),
            AppEvent::UploadStarted { provider } => {
                if let Some(ed) = self.editor.as_mut() {
                    ed.upload.busy = true;
                    ed.set_status(format!("Uploading to {provider}…"));
                }
            }
            AppEvent::UploadSucceeded { url } => {
                tracing::info!("uploaded: {url}");
                let copied = self
                    .clipboard()
                    .map(|cb| cb.set_text(url.clone()))
                    .is_some_and(|r| r.is_ok());
                let msg = if copied {
                    format!("Link copied to clipboard: {url}")
                } else {
                    format!("Uploaded: {url}")
                };
                notify("Upload complete", &msg);
                if let Some(ed) = self.editor.as_mut() {
                    ed.upload.busy = false;
                    ed.set_status(msg);
                }
            }
            AppEvent::UploadFailed { error } => {
                tracing::error!("upload failed: {error}");
                notify("Upload failed", &error);
                if let Some(ed) = self.editor.as_mut() {
                    ed.upload.busy = false;
                    ed.set_status(format!("Upload failed: {error}"));
                }
            }
            AppEvent::AuthFinished { provider, result } => {
                self.refresh_cloud();
                if let Some(s) = self.settings.as_mut() {
                    s.set_busy(None);
                    match &result {
                        Ok(()) => s.set_message(true, format!("{provider}: connected")),
                        Err(e) if e == "signed out" => {
                            s.set_message(true, format!("{provider}: disconnected"))
                        }
                        Err(e) => s.set_message(false, format!("{provider}: {e}")),
                    }
                }
                if result.is_ok() && self.config.default_uploader.is_none() {
                    self.config.default_uploader = Some(provider.to_owned());
                    let _ = self.config.save();
                    self.refresh_cloud();
                }
            }
            AppEvent::Quit => el.exit(),
        }
    }

    fn window_event(&mut self, _el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let Some(overlay) = self.overlay.as_mut().filter(|o| o.owns(id)) {
            if let Some(outcome) = overlay.window_event(id, &event) {
                // Drop all overlay windows & GPU resources immediately.
                self.overlay = None;
                match outcome {
                    OverlayOutcome::Completed(img) => {
                        post(&self.proxy, AppEvent::CaptureCompleted(img))
                    }
                    OverlayOutcome::Cancelled => post(&self.proxy, AppEvent::CaptureCancelled),
                }
            }
            return;
        }
        if let Some(s) = self.settings.as_mut().filter(|s| s.id() == id) {
            if s.window_event(&event) {
                self.settings = None;
                return;
            }
            self.drain_settings_actions();
            return;
        }
        if let Some(ed) = self.editor.as_mut().filter(|e| e.id() == id) {
            if ed.window_event(&event) {
                tracing::info!("editor closed; releasing window and GPU resources");
                self.editor = None;
                return;
            }
            self.drain_editor_actions();
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let now = Instant::now();
        if let Some((at, kind)) = self.pending_capture
            && now >= at
        {
            self.pending_capture = None;
            self.run_capture(el, kind);
        }
        if let Some(o) = self.overlay.as_mut() {
            o.poll_repaint(now);
        }
        if let Some(e) = self.editor.as_mut() {
            e.poll_repaint(now);
        }
        if let Some(s) = self.settings.as_mut() {
            s.poll_repaint(now);
        }

        let deadline = crate::gfx::earliest([
            self.pending_capture.map(|(t, _)| t),
            self.overlay.as_ref().and_then(Overlay::next_repaint),
            self.editor.as_ref().and_then(Editor::next_repaint),
            self.settings
                .as_ref()
                .and_then(SettingsWindow::next_repaint),
        ]);
        el.set_control_flow(match deadline {
            Some(t) => ControlFlow::WaitUntil(t.max(now + Duration::from_millis(1))),
            None => ControlFlow::Wait,
        });
    }
}

/// Fire-and-forget desktop notification.
pub fn notify(summary: &str, body: &str) {
    let (summary, body) = (summary.to_owned(), body.to_owned());
    // notify-rust can block briefly (D-Bus / NSUserNotification); keep it off the UI thread.
    std::thread::spawn(move || {
        if let Err(e) = notify_rust::Notification::new()
            .appname("Wonsnap")
            .summary(&summary)
            .body(&body)
            .show()
        {
            tracing::warn!("notification failed: {e}");
        }
    });
}
