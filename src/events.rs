//! Custom events delivered to the `winit` main loop via `EventLoopProxy<AppEvent>`.
//!
//! Background sources (tray menu, global hotkeys, the tokio runtime) never touch UI
//! state directly; they post one of these events and the main thread reacts.

use std::fmt;

use winit::event_loop::EventLoopProxy;

/// Identifies which cloud backend an auth/upload event refers to.
pub type ProviderId = &'static str;

pub enum AppEvent {
    TriggerCaptureRegion,
    TriggerCaptureFullscreen,
    OpenBlankBoard,
    OpenSettings,
    Quit,
    /// A capture (region or fullscreen) finished; the image is at physical resolution.
    CaptureCompleted(image::RgbaImage),
    CaptureCancelled,
    UploadStarted {
        provider: String,
    },
    UploadSucceeded {
        url: String,
    },
    UploadFailed {
        error: String,
    },
    /// An interactive OAuth flow (started from Settings) finished.
    AuthFinished {
        provider: ProviderId,
        result: Result<(), String>,
    },
    /// Image files decoded on the background runtime, ready to add to the board.
    ImagesLoaded {
        images: Vec<image::RgbaImage>,
        errors: Vec<String>,
    },
    /// Board exported and written to disk.
    ExportSaved {
        path: std::path::PathBuf,
    },
    ExportFailed {
        error: String,
    },
}

impl fmt::Debug for AppEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TriggerCaptureRegion => write!(f, "TriggerCaptureRegion"),
            Self::TriggerCaptureFullscreen => write!(f, "TriggerCaptureFullscreen"),
            Self::OpenBlankBoard => write!(f, "OpenBlankBoard"),
            Self::OpenSettings => write!(f, "OpenSettings"),
            Self::Quit => write!(f, "Quit"),
            Self::CaptureCompleted(img) => {
                write!(f, "CaptureCompleted({}x{})", img.width(), img.height())
            }
            Self::CaptureCancelled => write!(f, "CaptureCancelled"),
            Self::UploadStarted { provider } => write!(f, "UploadStarted({provider})"),
            Self::UploadSucceeded { url } => write!(f, "UploadSucceeded({url})"),
            Self::UploadFailed { error } => write!(f, "UploadFailed({error})"),
            Self::AuthFinished { provider, result } => {
                write!(f, "AuthFinished({provider}, ok={})", result.is_ok())
            }
            Self::ImagesLoaded { images, errors } => {
                write!(
                    f,
                    "ImagesLoaded({} ok, {} failed)",
                    images.len(),
                    errors.len()
                )
            }
            Self::ExportSaved { path } => write!(f, "ExportSaved({})", path.display()),
            Self::ExportFailed { error } => write!(f, "ExportFailed({error})"),
        }
    }
}

/// Cheaply cloneable sender usable from any thread.
pub type Proxy = EventLoopProxy<AppEvent>;

/// Send an event, ignoring the error that only happens when the loop already exited.
pub fn post(proxy: &Proxy, event: AppEvent) {
    if proxy.send_event(event).is_err() {
        tracing::debug!("event loop closed; dropping event");
    }
}
