//! Bring-your-own-cloud uploaders.

pub mod gdrive;
pub mod oauth;
pub mod onedrive;
pub mod s3;

use std::sync::Arc;

use thiserror::Error;

use crate::config::AppConfig;
use crate::editor::ui::ProviderInfo;

#[derive(Debug, Error)]
pub enum CloudError {
    #[error("{0} is not configured — open Settings")]
    NotConfigured(&'static str),
    #[error("{0} is not connected — open Settings to sign in")]
    NotAuthenticated(&'static str),
    #[error("{service} returned HTTP {status}: {body}")]
    Http {
        service: &'static str,
        status: u16,
        body: String,
    },
}

/// Map a non-success response into a `CloudError::Http` with a trimmed body.
pub async fn check(
    service: &'static str,
    resp: reqwest::Response,
) -> anyhow::Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status().as_u16();
    let mut body = resp.text().await.unwrap_or_default();
    body.truncate(400);
    Err(CloudError::Http {
        service,
        status,
        body,
    }
    .into())
}

#[async_trait::async_trait]
pub trait CloudProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn is_authenticated(&self) -> bool;
    /// Interactive sign-in (OAuth) or a credentials check (S3).
    async fn authenticate(&self) -> anyhow::Result<()>;
    /// Upload and return a shareable URL.
    async fn upload(
        &self,
        filename: &str,
        bytes: Vec<u8>,
        mime_type: &str,
    ) -> anyhow::Result<String>;
    /// Forget stored credentials.
    async fn sign_out(&self) {}
}

/// Holds one instance of every provider, built from the current config.
pub struct UploadManager {
    providers: Vec<Arc<dyn CloudProvider>>,
}

impl UploadManager {
    pub fn new(cfg: &AppConfig) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("wonsnap/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .unwrap_or_default();
        Self {
            providers: vec![
                Arc::new(gdrive::GoogleDriveProvider::new(
                    cfg.gdrive.clone(),
                    http.clone(),
                )),
                Arc::new(onedrive::OneDriveProvider::new(
                    cfg.onedrive.clone(),
                    http.clone(),
                )),
                Arc::new(s3::S3Provider::new(cfg.s3.clone(), http)),
            ],
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn CloudProvider>> {
        self.providers.iter().find(|p| p.id() == id).cloned()
    }

    pub fn infos(&self) -> Vec<ProviderInfo> {
        self.providers
            .iter()
            .map(|p| ProviderInfo {
                id: p.id(),
                name: p.display_name(),
                ready: p.is_authenticated(),
            })
            .collect()
    }
}

/// `wonsnap-2026-01-31_12-00-00.png`
pub fn default_filename(ext: &str) -> String {
    format!(
        "wonsnap-{}.{ext}",
        chrono::Local::now().format("%Y-%m-%d_%H-%M-%S")
    )
}
