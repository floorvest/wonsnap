//! Global hotkey registration. The `GlobalHotKeyManager` must live on the main thread.

use std::str::FromStr;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::config::HotkeyConfig;
use crate::events::{AppEvent, Proxy, post};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Region,
    Fullscreen,
}

/// Registered hotkey ids → actions. Shared with the event handler closure so hotkeys can be
/// re-bound at runtime from the Settings window.
type Bindings = Arc<Mutex<Vec<(u32, Action)>>>;

pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
    bindings: Bindings,
}

impl Hotkeys {
    pub fn new(proxy: Proxy) -> Result<Self> {
        let manager = GlobalHotKeyManager::new().context("creating global hotkey manager")?;
        let bindings: Bindings = Arc::default();
        let handler_bindings = bindings.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
            if ev.state != HotKeyState::Pressed {
                return;
            }
            let action = handler_bindings
                .lock()
                .ok()
                .and_then(|b| b.iter().find(|(id, _)| *id == ev.id).map(|(_, a)| *a));
            match action {
                Some(Action::Region) => post(&proxy, AppEvent::TriggerCaptureRegion),
                Some(Action::Fullscreen) => post(&proxy, AppEvent::TriggerCaptureFullscreen),
                None => {}
            }
        }));
        Ok(Self {
            manager,
            registered: Vec::new(),
            bindings,
        })
    }

    /// (Re-)register hotkeys from config. Returns human-readable errors for any that failed
    /// (e.g. already taken by another application) without aborting the rest.
    pub fn apply(&mut self, cfg: &HotkeyConfig) -> Vec<String> {
        if !self.registered.is_empty() {
            if let Err(e) = self.manager.unregister_all(&self.registered) {
                tracing::warn!("unregistering hotkeys: {e}");
            }
            self.registered.clear();
        }
        let mut errors = Vec::new();
        let mut bindings = Vec::new();
        for (accel, action) in [
            (&cfg.region, Action::Region),
            (&cfg.fullscreen, Action::Fullscreen),
        ] {
            if accel.trim().is_empty() {
                continue;
            }
            match parse(accel).and_then(|hk| {
                self.manager
                    .register(hk)
                    .with_context(|| format!("registering {accel}"))?;
                Ok(hk)
            }) {
                Ok(hk) => {
                    tracing::info!("registered hotkey {accel} -> {action:?}");
                    bindings.push((hk.id(), action));
                    self.registered.push(hk);
                }
                Err(e) => {
                    tracing::warn!("{e:#}");
                    errors.push(format!("{e:#}"));
                }
            }
        }
        if let Ok(mut b) = self.bindings.lock() {
            *b = bindings;
        }
        errors
    }
}

pub fn parse(accel: &str) -> Result<HotKey> {
    HotKey::from_str(accel.trim()).with_context(|| format!("invalid hotkey \"{accel}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_hotkeys_parse() {
        let cfg = HotkeyConfig::default();
        assert!(parse(&cfg.region).is_ok());
        assert!(parse(&cfg.fullscreen).is_ok());
        assert_ne!(
            parse(&cfg.region).unwrap().id(),
            parse(&cfg.fullscreen).unwrap().id()
        );
    }

    #[test]
    fn garbage_hotkey_is_rejected() {
        assert!(parse("Ctrl+Shift+NotAKey").is_err());
    }
}
