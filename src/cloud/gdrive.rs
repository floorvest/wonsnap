//! Google Drive (API v3). Uses the narrow `drive.file` scope: Wonsnap can only see files
//! it created itself.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::oauth::{self, OAuthConfig, TokenStore};
use super::{CloudError, CloudProvider, check};
use crate::config::{GDriveConfig, secrets};

const SERVICE: &str = "Google Drive";
const FOLDER_NAME: &str = "Wonsnap";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";

pub struct GoogleDriveProvider {
    cfg: GDriveConfig,
    http: reqwest::Client,
    tokens: TokenStore,
    folder_id: Mutex<Option<String>>,
}

impl GoogleDriveProvider {
    pub fn new(cfg: GDriveConfig, http: reqwest::Client) -> Self {
        Self {
            cfg,
            http,
            tokens: TokenStore::new(secrets::GDRIVE_TOKEN),
            folder_id: Mutex::new(None),
        }
    }

    fn oauth(&self) -> OAuthConfig {
        OAuthConfig {
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            client_id: self.cfg.client_id.clone(),
            // Google "Desktop app" clients have a (non-confidential) secret; kept in keychain.
            client_secret: secrets::get(secrets::GDRIVE_CLIENT_SECRET)
                .or_else(|| option_env!("WONSNAP_GDRIVE_CLIENT_SECRET").map(str::to_owned)),
            scopes: vec!["https://www.googleapis.com/auth/drive.file".into()],
            // Ask for a refresh token every time consent is granted.
            extra_auth_params: vec![("access_type", "offline"), ("prompt", "consent")],
            redirect_host: "127.0.0.1",
        }
    }

    /// Find (or create) the "Wonsnap" folder created by this app.
    async fn folder(&self, token: &str) -> Result<String> {
        let mut cached = self.folder_id.lock().await;
        if let Some(id) = cached.as_ref() {
            return Ok(id.clone());
        }
        let q =
            format!("name = '{FOLDER_NAME}' and mimeType = '{FOLDER_MIME}' and trashed = false");
        let found: Value = check(
            SERVICE,
            self.http
                .get("https://www.googleapis.com/drive/v3/files")
                .bearer_auth(token)
                .query(&[
                    ("q", q.as_str()),
                    ("fields", "files(id)"),
                    ("spaces", "drive"),
                ])
                .send()
                .await?,
        )
        .await?
        .json()
        .await?;
        let id = match found["files"][0]["id"].as_str() {
            Some(id) => id.to_owned(),
            None => {
                let created: Value = check(
                    SERVICE,
                    self.http
                        .post("https://www.googleapis.com/drive/v3/files?fields=id")
                        .bearer_auth(token)
                        .json(&json!({ "name": FOLDER_NAME, "mimeType": FOLDER_MIME }))
                        .send()
                        .await?,
                )
                .await?
                .json()
                .await?;
                created["id"]
                    .as_str()
                    .context("Drive did not return a folder id")?
                    .to_owned()
            }
        };
        *cached = Some(id.clone());
        Ok(id)
    }
}

/// Build a `multipart/related` body (metadata JSON + media), as required by Drive.
pub fn multipart_related(metadata: &Value, bytes: &[u8], mime_type: &str) -> (String, Vec<u8>) {
    let boundary = format!("wonsnap-{:016x}", rand_u64());
    let mut body = Vec::with_capacity(bytes.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n\
             --{boundary}\r\nContent-Type: {mime_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/related; boundary={boundary}"), body)
}

fn rand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
    );
    h.finish()
}

#[async_trait::async_trait]
impl CloudProvider for GoogleDriveProvider {
    fn id(&self) -> &'static str {
        "gdrive"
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
        let folder = self.folder(&token).await?;

        let (content_type, body) = multipart_related(
            &json!({ "name": filename, "parents": [folder] }),
            &bytes,
            mime_type,
        );
        let file: Value = check(
            SERVICE,
            self.http
                .post("https://www.googleapis.com/upload/drive/v3/files")
                .query(&[("uploadType", "multipart"), ("fields", "id,webViewLink")])
                .bearer_auth(&token)
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .body(body)
                .send()
                .await?,
        )
        .await?
        .json()
        .await?;
        let file_id = file["id"]
            .as_str()
            .context("Drive did not return a file id")?;

        check(
            SERVICE,
            self.http
                .post(format!(
                    "https://www.googleapis.com/drive/v3/files/{file_id}/permissions"
                ))
                .bearer_auth(&token)
                .json(&json!({ "role": "reader", "type": "anyone" }))
                .send()
                .await?,
        )
        .await
        .context("could not make the file public (your Workspace admin may block link sharing)")?;

        Ok(file["webViewLink"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!("https://drive.google.com/file/d/{file_id}/view?usp=sharing")
            }))
    }

    async fn sign_out(&self) {
        self.tokens.clear().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_related_layout() {
        let (ct, body) = multipart_related(&json!({"name": "a.png"}), b"PNGDATA", "image/png");
        let boundary = ct.strip_prefix("multipart/related; boundary=").unwrap();
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("{\"name\":\"a.png\"}"));
        assert!(text.contains("Content-Type: image/png\r\n\r\nPNGDATA\r\n"));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    }
}
