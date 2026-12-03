//! OAuth 2.0 Authorization Code + PKCE for desktop apps, using a `tiny_http` loopback
//! redirect server. Tokens are persisted only in the OS keychain.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use oauth2::basic::BasicClient;
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet,
    EndpointSet, PkceCodeChallenge, RedirectUrl, RefreshToken, Scope, TokenResponse, TokenUrl,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::config::secrets;

/// How long we wait for the user to finish consent in the browser.
const CONSENT_TIMEOUT: Duration = Duration::from_secs(300);
/// Refresh access tokens this long before they expire.
const EXPIRY_MARGIN_SECS: i64 = 60;

type Client = BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

#[derive(Debug, Clone)]
pub struct OAuthConfig {
    pub auth_url: String,
    pub token_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scopes: Vec<String>,
    pub extra_auth_params: Vec<(&'static str, &'static str)>,
    /// `127.0.0.1` (Google) or `localhost` (Microsoft identity platform).
    pub redirect_host: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix timestamp (seconds) when the access token expires.
    pub expires_at: Option<i64>,
}

impl TokenSet {
    fn is_expired(&self, now: i64) -> bool {
        self.expires_at
            .is_some_and(|t| t - EXPIRY_MARGIN_SECS <= now)
    }

    fn from_response(resp: &impl TokenResponse, previous_refresh: Option<String>) -> Self {
        Self {
            access_token: resp.access_token().secret().clone(),
            refresh_token: resp
                .refresh_token()
                .map(|r| r.secret().clone())
                .or(previous_refresh),
            expires_at: resp
                .expires_in()
                .map(|d| chrono::Utc::now().timestamp() + d.as_secs() as i64),
        }
    }
}

fn http_client() -> Result<reqwest::Client> {
    // OAuth token endpoints must not follow redirects (SSRF hardening per oauth2 docs).
    Ok(reqwest::ClientBuilder::new()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?)
}

fn build_client(cfg: &OAuthConfig, redirect: Option<String>) -> Result<Client> {
    if cfg.client_id.trim().is_empty() {
        bail!("no OAuth client ID configured — add one in Settings");
    }
    let mut client = BasicClient::new(ClientId::new(cfg.client_id.trim().to_owned()))
        .set_auth_uri(AuthUrl::new(cfg.auth_url.clone())?)
        .set_token_uri(TokenUrl::new(cfg.token_url.clone())?)
        // Public desktop clients send client_id (and the optional secret) in the body.
        .set_auth_type(AuthType::RequestBody);
    if let Some(secret) = cfg.client_secret.as_ref().filter(|s| !s.is_empty()) {
        client = client.set_client_secret(ClientSecret::new(secret.clone()));
    }
    if let Some(r) = redirect {
        client = client.set_redirect_uri(RedirectUrl::new(r)?);
    }
    Ok(client)
}

/// Run the interactive consent flow: open the browser, wait for the loopback redirect,
/// exchange the code (with PKCE verifier) for tokens.
pub async fn authorize(cfg: &OAuthConfig) -> Result<TokenSet> {
    let server = tiny_http::Server::http(format!("{}:0", loopback_bind(cfg.redirect_host)))
        .map_err(|e| anyhow!("cannot start loopback server: {e}"))?;
    let port = server
        .server_addr()
        .to_ip()
        .context("loopback server has no IP address")?
        .port();
    let redirect = format!("http://{}:{port}", cfg.redirect_host);
    let client = build_client(cfg, Some(redirect))?;

    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let mut req = client
        .authorize_url(CsrfToken::new_random)
        .set_pkce_challenge(challenge);
    for s in &cfg.scopes {
        req = req.add_scope(Scope::new(s.clone()));
    }
    for (k, v) in &cfg.extra_auth_params {
        req = req.add_extra_param(*k, *v);
    }
    let (url, csrf) = req.url();

    tracing::info!("opening browser for OAuth consent (redirect port {port})");
    open::that(url.as_str()).context("cannot open the web browser")?;

    let expected_state = csrf.secret().clone();
    let code = tokio::task::spawn_blocking(move || wait_for_code(&server, &expected_state))
        .await
        .context("loopback task failed")??;

    let http = http_client()?;
    let token = client
        .exchange_code(AuthorizationCode::new(code))
        .set_pkce_verifier(verifier)
        .request_async(&http)
        .await
        .map_err(|e| anyhow!("token exchange failed: {}", describe_token_error(&e)))?;
    Ok(TokenSet::from_response(&token, None))
}

fn loopback_bind(host: &str) -> &'static str {
    // `localhost` may resolve to ::1 first; the browser tries both, but binding IPv4 is the
    // most compatible choice for both providers.
    let _ = host;
    "127.0.0.1"
}

fn wait_for_code(server: &tiny_http::Server, expected_state: &str) -> Result<String> {
    let deadline = std::time::Instant::now() + CONSENT_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            bail!("timed out waiting for browser sign-in");
        }
        let Some(request) = server.recv_timeout(remaining)? else {
            continue;
        };
        let url = reqwest::Url::parse(&format!("http://localhost{}", request.url()))?;
        let mut code = None;
        let mut state = None;
        let mut error = None;
        for (k, v) in url.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => state = Some(v.into_owned()),
                "error" => error = Some(v.into_owned()),
                "error_description" => {
                    error = Some(format!("{}: {v}", error.unwrap_or_default()));
                }
                _ => {}
            }
        }
        if code.is_none() && error.is_none() {
            // favicon.ico etc.
            let _ = request.respond(tiny_http::Response::empty(404));
            continue;
        }

        let (ok, message) = match (&code, &error) {
            (_, Some(e)) => (false, format!("Sign-in failed: {e}")),
            (Some(_), None) if state.as_deref() != Some(expected_state) => (
                false,
                "Sign-in failed: state mismatch (possible CSRF)".to_owned(),
            ),
            _ => (
                true,
                "Wonsnap is connected. You can close this tab.".to_owned(),
            ),
        };
        let html = format!(
            "<!doctype html><meta charset=utf-8><title>Wonsnap</title>\
             <body style=\"font-family:system-ui;margin:4em;text-align:center\">\
             <h2>{}</h2></body>",
            html_escape(&message)
        );
        let header = tiny_http::Header::from_bytes("Content-Type", "text/html; charset=utf-8")
            .expect("static header is valid");
        let _ = request.respond(tiny_http::Response::from_string(html).with_header(header));
        return if ok {
            code.context("missing authorization code")
        } else {
            Err(anyhow!(message))
        };
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn describe_token_error<RE: std::error::Error + 'static>(
    e: &oauth2::RequestTokenError<RE, oauth2::basic::BasicErrorResponse>,
) -> String {
    match e {
        oauth2::RequestTokenError::ServerResponse(r) => {
            format!(
                "{}{}",
                r.error(),
                r.error_description()
                    .map(|d| format!(": {d}"))
                    .unwrap_or_default()
            )
        }
        other => other.to_string(),
    }
}

/// Exchange a refresh token for a fresh access token.
pub async fn refresh(cfg: &OAuthConfig, refresh_token: &str) -> Result<TokenSet> {
    let client = build_client(cfg, None)?;
    let http = http_client()?;
    let token = client
        .exchange_refresh_token(&RefreshToken::new(refresh_token.to_owned()))
        .request_async(&http)
        .await
        .map_err(|e| anyhow!("token refresh failed: {}", describe_token_error(&e)))?;
    Ok(TokenSet::from_response(
        &token,
        Some(refresh_token.to_owned()),
    ))
}

/// Keychain-backed token cache for one provider.
pub struct TokenStore {
    key: &'static str,
    cache: Mutex<Option<TokenSet>>,
    present: std::sync::atomic::AtomicBool,
}

impl TokenStore {
    pub fn new(key: &'static str) -> Self {
        let present = secrets::get(key).is_some();
        Self {
            key,
            cache: Mutex::new(None),
            present: present.into(),
        }
    }

    pub fn has_token(&self) -> bool {
        self.present.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub async fn save(&self, tokens: TokenSet) -> Result<()> {
        secrets::set(self.key, &serde_json::to_string(&tokens)?)?;
        *self.cache.lock().await = Some(tokens);
        self.present
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    pub async fn clear(&self) {
        secrets::delete(self.key);
        *self.cache.lock().await = None;
        self.present
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// A valid access token, refreshing (and persisting) it if it has expired.
    pub async fn access_token(&self, cfg: &OAuthConfig) -> Result<String> {
        let mut cache = self.cache.lock().await;
        if cache.is_none() {
            let stored = secrets::get(self.key).context("not signed in — connect in Settings")?;
            *cache = Some(serde_json::from_str(&stored).context("corrupt stored token")?);
        }
        let current = cache.as_ref().expect("loaded above");
        if !current.is_expired(chrono::Utc::now().timestamp()) {
            return Ok(current.access_token.clone());
        }
        let refresh_token = current
            .refresh_token
            .clone()
            .context("session expired — reconnect in Settings")?;
        tracing::debug!("refreshing access token for {}", self.key);
        let fresh = refresh(cfg, &refresh_token).await?;
        secrets::set(self.key, &serde_json::to_string(&fresh)?)?;
        let token = fresh.access_token.clone();
        *cache = Some(fresh);
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_uses_safety_margin() {
        let t = TokenSet {
            access_token: "a".into(),
            refresh_token: None,
            expires_at: Some(1_000),
        };
        assert!(!t.is_expired(900));
        assert!(t.is_expired(950));
        let never = TokenSet {
            expires_at: None,
            ..t
        };
        assert!(!never.is_expired(i64::MAX));
    }

    #[test]
    fn missing_client_id_is_reported() {
        let cfg = OAuthConfig {
            auth_url: "https://example.com/auth".into(),
            token_url: "https://example.com/token".into(),
            client_id: "  ".into(),
            client_secret: None,
            scopes: vec![],
            extra_auth_params: vec![],
            redirect_host: "127.0.0.1",
        };
        assert!(build_client(&cfg, None).is_err());
    }
}
