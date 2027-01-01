//! Bearer token storage, constant-time authentication middleware, and QR pairing payload rendering.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use qrcode::render::unicode;
use qrcode::QrCode;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::protocol::ErrorResponse;

const TOKEN_BYTES: usize = 32;

#[derive(Debug, Clone)]
pub struct AuthToken(String);

impl AuthToken {
    pub fn new(raw: String) -> Self {
        Self(raw)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn generate() -> Result<Self> {
        let rng = SystemRandom::new();
        let mut bytes = [0u8; TOKEN_BYTES];
        rng.fill(&mut bytes)
            .map_err(|_| anyhow!("failed to generate cryptographic random bearer token"))?;
        Ok(Self(URL_SAFE_NO_PAD.encode(bytes)))
    }

    pub fn verify(&self, candidate: &str) -> bool {
        constant_time_eq(self.0.as_bytes(), candidate.as_bytes())
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone)]
pub struct TokenStore {
    path: PathBuf,
}

impl TokenStore {
    pub fn global() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
        Ok(Self {
            path: home.join(".harness").join("server-token"),
        })
    }

    pub fn at_path(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_or_create(&self) -> Result<AuthToken> {
        if self.path.exists() {
            let raw = fs::read_to_string(&self.path)
                .with_context(|| format!("Failed to read server token {}", self.path.display()))?;
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Ok(AuthToken::new(trimmed.to_string()));
            }
        }
        self.rotate()
    }

    pub fn rotate(&self) -> Result<AuthToken> {
        let token = AuthToken::generate()?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }
        fs::write(&self.path, format!("{}\n", token.as_str()))
            .with_context(|| format!("Failed to write server token {}", self.path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&self.path, perms)
                .with_context(|| format!("Failed to chmod 0600 on {}", self.path.display()))?;
        }
        Ok(token)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingPayload {
    pub v: u8,
    pub url: String,
    pub token: String,
    pub name: String,
}

impl PairingPayload {
    pub fn new(url: String, token: String, name: String) -> Self {
        Self {
            v: 1,
            url,
            token,
            name,
        }
    }

    pub fn to_json_string(&self) -> Result<String> {
        serde_json::to_string(self).context("Failed to serialize pairing payload")
    }

    pub fn render_terminal_qr(&self) -> Result<String> {
        let data = self.to_json_string()?;
        let code = QrCode::new(data.as_bytes()).context("Failed to encode pairing QR code")?;
        let rendered = code
            .render::<unicode::Dense1x2>()
            .dark_color(unicode::Dense1x2::Light)
            .light_color(unicode::Dense1x2::Dark)
            .quiet_zone(true)
            .build();
        Ok(rendered)
    }
}

pub async fn require_bearer_auth(
    State(expected): State<AuthToken>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let header_token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);

    let query_token = req.uri().query().and_then(|q| {
        q.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == "token")
            .map(|(_, v)| v)
    });

    let candidate = header_token.or(query_token);
    if let Some(tok) = candidate {
        if expected.verify(tok) {
            return next.run(req).await;
        }
    }

    (
        StatusCode::UNAUTHORIZED,
        Json(ErrorResponse {
            error: "Unauthorized: missing or invalid bearer token".to_string(),
        }),
    )
        .into_response()
}
