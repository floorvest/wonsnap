//! Persistent configuration.
//!
//! * Non-sensitive preferences live in `config.toml` under the platform config dir
//!   (via `directories`).
//! * Secrets (OAuth tokens, client secrets, S3 secret keys) live exclusively in the OS
//!   keychain via `keyring`. They are never written to the TOML file.

use std::path::PathBuf;

use anyhow::{Context, Result};
use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};

const KEYRING_SERVICE: &str = "wonsnap";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 3] = [ExportFormat::Png, ExportFormat::Jpeg, ExportFormat::Webp];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Webp => "WebP (lossless)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub region: String,
    pub fullscreen: String,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            region: "CmdOrCtrl+Shift+4".into(),
            fullscreen: "CmdOrCtrl+Shift+3".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GDriveConfig {
    /// OAuth client ID of a Google Cloud "Desktop app" OAuth client.
    pub client_id: String,
}

impl Default for GDriveConfig {
    fn default() -> Self {
        Self {
            // Packagers can bake in their own client at build time.
            client_id: option_env!("WONSNAP_GDRIVE_CLIENT_ID")
                .unwrap_or_default()
                .into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OneDriveConfig {
    /// Application (client) ID of an Azure "Mobile and desktop" app registration.
    pub client_id: String,
    /// `common`, `consumers`, `organizations`, or a tenant GUID.
    pub tenant: String,
}

impl Default for OneDriveConfig {
    fn default() -> Self {
        Self {
            client_id: option_env!("WONSNAP_ONEDRIVE_CLIENT_ID")
                .unwrap_or_default()
                .into(),
            tenant: "common".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct S3Config {
    /// e.g. `https://<account>.r2.cloudflarestorage.com`, `https://s3.us-east-1.amazonaws.com`,
    /// `http://localhost:9000`.
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    /// Optional key prefix ("folder"), e.g. `screenshots/`.
    pub key_prefix: String,
    /// If set, links are `{public_base_url}/{key}` (e.g. an R2 public bucket domain).
    /// Otherwise a 7-day presigned GET URL is returned.
    pub public_base_url: String,
    /// Use `endpoint/bucket/key` instead of `bucket.endpoint/key`. Needed for MinIO & R2.
    pub path_style: bool,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            region: "auto".into(),
            bucket: String::new(),
            access_key_id: String::new(),
            key_prefix: "wonsnap/".into(),
            public_base_url: String::new(),
            path_style: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub hotkeys: HotkeyConfig,
    /// Default folder for "Save". `None` = Pictures/Wonsnap.
    pub save_folder: Option<PathBuf>,
    pub export_format: ExportFormat,
    pub jpeg_quality: u8,
    /// Transparent padding (px) added around the exported bounding box.
    pub export_padding: u32,
    /// `gdrive`, `onedrive`, or `s3`.
    pub default_uploader: Option<String>,
    /// Open the editor automatically after a capture (otherwise copy to clipboard only).
    pub open_editor_after_capture: bool,
    pub gdrive: GDriveConfig,
    pub onedrive: OneDriveConfig,
    pub s3: S3Config,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            hotkeys: HotkeyConfig::default(),
            save_folder: None,
            export_format: ExportFormat::Png,
            jpeg_quality: 90,
            export_padding: 0,
            default_uploader: None,
            open_editor_after_capture: true,
            gdrive: GDriveConfig::default(),
            onedrive: OneDriveConfig::default(),
            s3: S3Config::default(),
        }
    }
}

fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("dev", "Wonsnap", "wonsnap")
}

impl AppConfig {
    pub fn path() -> Option<PathBuf> {
        project_dirs().map(|d| d.config_dir().join("config.toml"))
    }

    /// Load the config, falling back to defaults on any error (logged).
    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!("invalid config at {}: {e}; using defaults", path.display());
                Self::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!("cannot read {}: {e}; using defaults", path.display());
                Self::default()
            }
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path().context("no config directory on this platform")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, toml::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))?;
        tracing::info!("saved config to {}", path.display());
        Ok(())
    }

    pub fn effective_save_folder(&self) -> PathBuf {
        if let Some(p) = &self.save_folder {
            return p.clone();
        }
        UserDirs::new()
            .and_then(|u| u.picture_dir().map(|p| p.join("Wonsnap")))
            .unwrap_or_else(|| std::env::temp_dir().join("Wonsnap"))
    }
}

/// Thin wrapper around the OS keychain. All secrets go through here.
pub mod secrets {
    use super::KEYRING_SERVICE;

    pub const GDRIVE_TOKEN: &str = "gdrive.token";
    pub const GDRIVE_CLIENT_SECRET: &str = "gdrive.client_secret";
    pub const ONEDRIVE_TOKEN: &str = "onedrive.token";
    pub const S3_SECRET_KEY: &str = "s3.secret_access_key";

    fn entry(key: &str) -> keyring::Result<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, key)
    }

    pub fn get(key: &str) -> Option<String> {
        match entry(key).and_then(|e| e.get_password()) {
            Ok(v) => Some(v),
            Err(keyring::Error::NoEntry) => None,
            Err(e) => {
                tracing::warn!("keyring read {key} failed: {e}");
                None
            }
        }
    }

    pub fn set(key: &str, value: &str) -> anyhow::Result<()> {
        entry(key)?.set_password(value)?;
        Ok(())
    }

    pub fn delete(key: &str) {
        match entry(key).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => tracing::warn!("keyring delete {key} failed: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrips_through_toml() {
        let cfg = AppConfig {
            export_format: ExportFormat::Webp,
            default_uploader: Some("s3".into()),
            s3: S3Config {
                bucket: "shots".into(),
                ..S3Config::default()
            },
            ..AppConfig::default()
        };
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(!text.to_lowercase().contains("secret"));
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(cfg, back);
    }

    #[test]
    fn partial_config_fills_defaults() {
        let cfg: AppConfig = toml::from_str("jpeg_quality = 70\n[s3]\nbucket = \"b\"\n").unwrap();
        assert_eq!(cfg.jpeg_quality, 70);
        assert_eq!(cfg.s3.bucket, "b");
        assert_eq!(cfg.s3.region, "auto");
        assert_eq!(cfg.hotkeys, HotkeyConfig::default());
    }
}
