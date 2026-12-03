//! S3-compatible object storage (AWS S3, Cloudflare R2, MinIO, …) with a small, dependency-
//! free AWS Signature V4 implementation.

use anyhow::{Context, Result, bail};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use super::{CloudError, CloudProvider, check};
use crate::config::{S3Config, secrets};

const SERVICE: &str = "S3";
/// Presigned links are valid for the maximum SigV4 allows: 7 days.
const PRESIGN_SECS: u64 = 7 * 24 * 3600;

pub struct S3Provider {
    cfg: S3Config,
    http: reqwest::Client,
}

impl S3Provider {
    pub fn new(cfg: S3Config, http: reqwest::Client) -> Self {
        Self { cfg, http }
    }

    fn credentials(&self) -> Result<Credentials> {
        let c = &self.cfg;
        if c.endpoint.trim().is_empty() || c.bucket.trim().is_empty() || c.access_key_id.is_empty()
        {
            return Err(CloudError::NotConfigured(SERVICE).into());
        }
        let secret =
            secrets::get(secrets::S3_SECRET_KEY).ok_or(CloudError::NotConfigured(SERVICE))?;
        Ok(Credentials {
            access_key_id: c.access_key_id.trim().to_owned(),
            secret_access_key: secret,
            region: if c.region.trim().is_empty() {
                "us-east-1".to_owned()
            } else {
                c.region.trim().to_owned()
            },
        })
    }

    fn object_key(&self, filename: &str) -> String {
        let prefix = self.cfg.key_prefix.trim().trim_start_matches('/');
        if prefix.is_empty() {
            filename.to_owned()
        } else if prefix.ends_with('/') {
            format!("{prefix}{filename}")
        } else {
            format!("{prefix}/{filename}")
        }
    }

    fn target(&self, key: &str) -> Result<Target> {
        Target::new(
            &self.cfg.endpoint,
            &self.cfg.bucket,
            key,
            self.cfg.path_style,
        )
    }
}

pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub region: String,
}

/// Resolved request location: `scheme://host/path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub scheme: String,
    /// Host header value (includes a non-default port).
    pub host: String,
    /// Canonical, already URI-encoded path.
    pub path: String,
}

impl Target {
    pub fn new(endpoint: &str, bucket: &str, key: &str, path_style: bool) -> Result<Self> {
        let url = reqwest::Url::parse(endpoint.trim()).context("invalid S3 endpoint URL")?;
        let host = url.host_str().context("S3 endpoint has no host")?;
        let host = match url.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_owned(),
        };
        let bucket = bucket.trim();
        if bucket.is_empty() {
            bail!("no bucket configured");
        }
        let key_path = if key.is_empty() {
            String::new()
        } else {
            format!("/{}", uri_encode(key, false))
        };
        let (host, path) = if path_style {
            (host, format!("/{}{}", uri_encode(bucket, true), key_path))
        } else {
            (format!("{bucket}.{host}"), key_path)
        };
        Ok(Self {
            scheme: url.scheme().to_owned(),
            host,
            path: if path.is_empty() { "/".into() } else { path },
        })
    }

    pub fn url(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host, self.path)
    }
}

/// RFC 3986 encoding as required by SigV4 (`/` kept unless `encode_slash`).
pub fn uri_encode(s: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b'/' if !encode_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

fn signing_key(secret: &str, date: &str, region: &str) -> Vec<u8> {
    let k = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, b"s3");
    hmac(&k, b"aws4_request")
}

/// Sign a request with headers. `headers` must contain lowercase names; `host`,
/// `x-amz-date` and `x-amz-content-sha256` are added here. Returns all headers to send,
/// including `authorization`.
pub fn sign_headers(
    method: &str,
    target: &Target,
    query: &[(String, String)],
    mut headers: Vec<(String, String)>,
    payload_hash: &str,
    creds: &Credentials,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<(String, String)> {
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date = now.format("%Y%m%d").to_string();
    headers.push(("host".into(), target.host.clone()));
    headers.push(("x-amz-date".into(), amz_date.clone()));
    headers.push(("x-amz-content-sha256".into(), payload_hash.to_owned()));
    headers.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical_headers: String = headers
        .iter()
        .map(|(k, v)| format!("{k}:{}\n", v.trim()))
        .collect();
    let signed_headers = headers
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let scope = format!("{date}/{}/s3/aws4_request", creds.region);
    let canonical_request = format!(
        "{method}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        target.path,
        canonical_query(query)
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signature = hex::encode(hmac(
        &signing_key(&creds.secret_access_key, &date, &creds.region),
        string_to_sign.as_bytes(),
    ));
    headers.push((
        "authorization".into(),
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            creds.access_key_id
        ),
    ));
    headers
}

fn canonical_query(query: &[(String, String)]) -> String {
    let mut q: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    q.sort();
    q.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Query-string–signed GET URL valid for `expires_secs`.
pub fn presign_get(
    target: &Target,
    creds: &Credentials,
    now: chrono::DateTime<chrono::Utc>,
    expires_secs: u64,
) -> String {
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date = now.format("%Y%m%d").to_string();
    let scope = format!("{date}/{}/s3/aws4_request", creds.region);
    let query = vec![
        ("X-Amz-Algorithm".to_owned(), "AWS4-HMAC-SHA256".to_owned()),
        (
            "X-Amz-Credential".to_owned(),
            format!("{}/{scope}", creds.access_key_id),
        ),
        ("X-Amz-Date".to_owned(), amz_date.clone()),
        ("X-Amz-Expires".to_owned(), expires_secs.to_string()),
        ("X-Amz-SignedHeaders".to_owned(), "host".to_owned()),
    ];
    let canonical_request = format!(
        "GET\n{}\n{}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD",
        target.path,
        canonical_query(&query),
        target.host
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signature = hex::encode(hmac(
        &signing_key(&creds.secret_access_key, &date, &creds.region),
        string_to_sign.as_bytes(),
    ));
    format!(
        "{}?{}&X-Amz-Signature={signature}",
        target.url(),
        canonical_query(&query)
    )
}

#[async_trait::async_trait]
impl CloudProvider for S3Provider {
    fn id(&self) -> &'static str {
        "s3"
    }

    fn display_name(&self) -> &'static str {
        "S3-compatible"
    }

    fn is_authenticated(&self) -> bool {
        let c = &self.cfg;
        !c.endpoint.trim().is_empty()
            && !c.bucket.trim().is_empty()
            && !c.access_key_id.is_empty()
            && secrets::get(secrets::S3_SECRET_KEY).is_some()
    }

    /// "Test connection": a signed HEAD on the bucket.
    async fn authenticate(&self) -> Result<()> {
        let creds = self.credentials()?;
        let target = self.target("")?;
        let headers = sign_headers(
            "HEAD",
            &target,
            &[],
            vec![],
            &sha256_hex(b""),
            &creds,
            chrono::Utc::now(),
        );
        let mut req = self.http.head(target.url());
        for (k, v) in headers.into_iter().filter(|(k, _)| k != "host") {
            req = req.header(k, v);
        }
        check(SERVICE, req.send().await?).await?;
        Ok(())
    }

    async fn upload(&self, filename: &str, bytes: Vec<u8>, mime_type: &str) -> Result<String> {
        let creds = self.credentials()?;
        let key = self.object_key(filename);
        let target = self.target(&key)?;
        let headers = sign_headers(
            "PUT",
            &target,
            &[],
            vec![("content-type".into(), mime_type.to_owned())],
            &sha256_hex(&bytes),
            &creds,
            chrono::Utc::now(),
        );
        let mut req = self.http.put(target.url()).body(bytes);
        for (k, v) in headers.into_iter().filter(|(k, _)| k != "host") {
            req = req.header(k, v);
        }
        check(SERVICE, req.send().await?).await?;

        let public = self.cfg.public_base_url.trim().trim_end_matches('/');
        Ok(if public.is_empty() {
            presign_get(&target, &creds, chrono::Utc::now(), PRESIGN_SECS)
        } else {
            format!("{public}/{}", uri_encode(&key, false))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn example_creds() -> Credentials {
        Credentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            region: "us-east-1".into(),
        }
    }

    /// The presigned-URL example from the AWS SigV4 documentation.
    #[test]
    fn presign_matches_aws_documentation_example() {
        let target = Target::new(
            "https://s3.amazonaws.com",
            "examplebucket",
            "test.txt",
            false,
        )
        .unwrap();
        assert_eq!(target.host, "examplebucket.s3.amazonaws.com");
        let now = chrono::Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();
        let url = presign_get(&target, &example_creds(), now, 86400);
        assert!(
            url.ends_with(
                "X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
            ),
            "{url}"
        );
    }

    /// The "GET Object" header-signing example from the AWS SigV4 documentation.
    #[test]
    fn header_signing_matches_aws_documentation_example() {
        let target = Target::new(
            "https://s3.amazonaws.com",
            "examplebucket",
            "test.txt",
            false,
        )
        .unwrap();
        let now = chrono::Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();
        let headers = sign_headers(
            "GET",
            &target,
            &[],
            vec![("range".into(), "bytes=0-9".into())],
            &sha256_hex(b""),
            &example_creds(),
            now,
        );
        let auth = &headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .unwrap()
            .1;
        assert!(
            auth.ends_with(
                "SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
                 Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            ),
            "{auth}"
        );
    }

    #[test]
    fn path_style_targets_and_encoding() {
        let t = Target::new("http://localhost:9000", "shots", "wonsnap/a b.png", true).unwrap();
        assert_eq!(t.host, "localhost:9000");
        assert_eq!(t.path, "/shots/wonsnap/a%20b.png");
        assert_eq!(t.url(), "http://localhost:9000/shots/wonsnap/a%20b.png");
        assert_eq!(uri_encode("a/b+c", true), "a%2Fb%2Bc");
    }

    #[test]
    fn object_keys_respect_prefix() {
        let cfg = S3Config {
            key_prefix: "shots".into(),
            ..S3Config::default()
        };
        let p = S3Provider::new(cfg, reqwest::Client::new());
        assert_eq!(p.object_key("x.png"), "shots/x.png");
    }
}
