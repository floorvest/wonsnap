//! OneDrive via Microsoft Graph.

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::oauth::{self, OAuthConfig, TokenStore};
use super::{CloudError, CloudProvider, check};
use crate::config::{OneDriveConfig, secrets};

const SERVICE: &str = "OneDrive";
const GRAPH: &str = "https://graph.microsoft.com/v1.0";

pub struct OneDriveProvider {
    cfg: OneDriveConfig,
    http: reqwest::Client,
    tokens: TokenStore,
}

impl OneDriveProvider {
    pub fn new(cfg: OneDriveConfig, http: reqwest::Client) -> Self {
        Self {
            cfg,
            http,
            tokens: TokenStore::new(secrets::ONEDRIVE_TOKEN),
        }
    }

    fn oauth(&self) -> OAuthConfig {
        let tenant = if self.cfg.tenant.trim().is_empty() {
            "common"
        } else {
            self.cfg.tenant.trim()
        };
        OAuthConfig {
            auth_url: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize"),
            token_url: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"),
            client_id: self.cfg.client_id.clone(),
            client_secret: None, // public client
            scopes: vec!["Files.ReadWrite".into(), "offline_access".into()],
            extra_auth_params: vec![],
            redirect_host: "localhost",
        }
    }

    async fn create_link(&self, token: &str, item_id: &str, scope: &str) -> Result<String> {
        let link: Value = check(
            SERVICE,
            self.http
                .post(format!("{GRAPH}/me/drive/items/{item_id}/createLink"))
                .bearer_auth(token)
                .json(&json!({ "type": "view", "scope": scope }))
                .send()
                .await?,
        )
        .await?
        .json()
        .await?;
        link["link"]["webUrl"]
            .as_str()
            .map(str::to_owned)
            .context("Graph did not return a sharing link")
    }
}

/// Percent-encode a single path segment for Graph's `root:/path:` addressing.
pub fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[async_trait::async_trait]
impl CloudProvider for OneDriveProvider {
    fn id(&self) -> &'static str {
        "onedrive"
    }

    fn display_name(&self) -> &'static str {
        SERVICE
    }

    fn is_authenticated(&self) -> bool {
        !self.cfg.client_id.is_empty() && self.tokens.has_token()
    }

    async fn authenticate(&self) -> Result<()> {
        if self.cfg.client_id.trim().is_empty() {
            return Err(CloudError::NotConfigured(SERVICE).into());
        }
        let tokens = oauth::authorize(&self.oauth()).await?;
        self.tokens.save(tokens).await
    }

    async fn upload(&self, filename: &str, bytes: Vec<u8>, mime_type: &str) -> Result<String> {
        if !self.tokens.has_token() {
            return Err(CloudError::NotAuthenticated(SERVICE).into());
        }
        let token = self.tokens.access_token(&self.oauth()).await?;
        // Simple upload (files up to 250 MB).
        let item: Value = check(
            SERVICE,
            self.http
                .put(format!(
                    "{GRAPH}/me/drive/root:/Wonsnap/{}:/content",
                    encode_segment(filename)
                ))
                .query(&[("@microsoft.graph.conflictBehavior", "rename")])
                .bearer_auth(&token)
                .header(reqwest::header::CONTENT_TYPE, mime_type)
                .body(bytes)
                .send()
                .await?,
        )
        .await?
        .json()
        .await?;
        let item_id = item["id"]
            .as_str()
            .context("Graph did not return an item id")?;

        // Anonymous links can be disabled by organization policy; fall back to org-only.
        match self.create_link(&token, item_id, "anonymous").await {
            Ok(url) => Ok(url),
            Err(e) => {
                tracing::warn!("anonymous link refused ({e:#}); trying organization scope");
                self.create_link(&token, item_id, "organization").await
            }
        }
    }

    async fn sign_out(&self) {
        self.tokens.clear().await;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn encodes_path_segments() {
        assert_eq!(super::encode_segment("a b#c.png"), "a%20b%23c.png");
    }
}
