//! APNs HTTP/2 ES256 push notifier, device registry, and optional webhook alerts.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

const APNS_JWT_REFRESH_SECS: u64 = 50 * 60;

#[derive(Debug, Clone)]
pub struct ApnsConfig {
    pub key_id: String,
    pub team_id: String,
    pub bundle_id: String,
    pub key_path: PathBuf,
    pub sandbox: bool,
}

impl ApnsConfig {
    /// Load APNs configuration from environment variables when all required values are present:
    /// `HARNESS_APNS_KEY_ID`, `HARNESS_APNS_TEAM_ID`, `HARNESS_APNS_KEY_PATH`,
    /// optional `HARNESS_APNS_BUNDLE_ID` (defaults to `dev.harness.mobile`),
    /// optional `HARNESS_APNS_SANDBOX` (`1` / `true`).
    pub fn from_env() -> Option<Self> {
        let key_id = std::env::var("HARNESS_APNS_KEY_ID").ok()?;
        let team_id = std::env::var("HARNESS_APNS_TEAM_ID").ok()?;
        let key_path = std::env::var("HARNESS_APNS_KEY_PATH").ok()?;
        if key_id.trim().is_empty() || team_id.trim().is_empty() || key_path.trim().is_empty() {
            return None;
        }
        let bundle_id = std::env::var("HARNESS_APNS_BUNDLE_ID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "dev.harness.mobile".to_string());
        let sandbox = std::env::var("HARNESS_APNS_SANDBOX").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
        });
        Some(Self {
            key_id: key_id.trim().to_string(),
            team_id: team_id.trim().to_string(),
            bundle_id,
            key_path: PathBuf::from(key_path.trim()),
            sandbox,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegisteredDevice {
    pub device_token: String,
    #[serde(default)]
    pub sandbox: bool,
    pub device_name: Option<String>,
    pub updated_at: u64,
}

#[derive(Debug, Clone)]
pub struct DeviceRegistry {
    path: PathBuf,
    devices: Arc<Mutex<Vec<RegisteredDevice>>>,
}

impl DeviceRegistry {
    pub fn global() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
        Ok(Self::at_path(
            home.join(".harness").join("mobile-devices.json"),
        ))
    }

    pub fn at_path(path: PathBuf) -> Self {
        let initial = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<RegisteredDevice>>(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            devices: Arc::new(Mutex::new(initial)),
        }
    }

    pub fn register(
        &self,
        device_token: String,
        sandbox: bool,
        device_name: Option<String>,
    ) -> Result<()> {
        let cleaned = device_token.trim().to_string();
        if cleaned.is_empty() || !cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(anyhow!("Invalid APNs device token (expected hex string)"));
        }
        let now = unix_now();
        let snapshot = {
            let mut list = self
                .devices
                .lock()
                .map_err(|_| anyhow!("device registry lock poisoned"))?;
            if let Some(existing) = list.iter_mut().find(|d| d.device_token == cleaned) {
                existing.sandbox = sandbox;
                existing.device_name = device_name;
                existing.updated_at = now;
            } else {
                list.push(RegisteredDevice {
                    device_token: cleaned,
                    sandbox,
                    device_name,
                    updated_at: now,
                });
            }
            list.clone()
        };
        self.persist(&snapshot)
    }

    pub fn remove(&self, device_token: &str) {
        let snapshot = {
            let Ok(mut list) = self.devices.lock() else {
                return;
            };
            let before = list.len();
            list.retain(|d| d.device_token != device_token);
            if list.len() == before {
                return;
            }
            list.clone()
        };
        let _ = self.persist(&snapshot);
    }

    pub fn list(&self) -> Vec<RegisteredDevice> {
        self.devices
            .lock()
            .map(|list| list.clone())
            .unwrap_or_default()
    }

    fn persist(&self, devices: &[RegisteredDevice]) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }
        let payload =
            serde_json::to_string_pretty(devices).context("Failed to serialize device registry")?;
        fs::write(&self.path, payload)
            .with_context(|| format!("Failed to write {}", self.path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NotificationPayload {
    pub session_id: String,
    pub category: String,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct NotifierHandle {
    tx: Option<mpsc::UnboundedSender<NotificationPayload>>,
}

impl NotifierHandle {
    pub fn noop() -> Self {
        Self { tx: None }
    }

    pub fn spawn(
        apns: Option<ApnsConfig>,
        webhook_url: Option<String>,
        devices: DeviceRegistry,
    ) -> Self {
        if apns.is_none() && webhook_url.is_none() {
            return Self::noop();
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<NotificationPayload>();
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .ok();
            let mut signer = apns.as_ref().and_then(|cfg| ApnsJwtSigner::load(cfg).ok());

            while let Some(note) = rx.recv().await {
                let Some(http) = client.as_ref() else {
                    continue;
                };
                if let (Some(cfg), Some(jwt_signer)) = (apns.as_ref(), signer.as_mut()) {
                    if let Ok(jwt) = jwt_signer.token() {
                        for device in devices.list() {
                            let host = if device.sandbox || cfg.sandbox {
                                "https://api.sandbox.push.apple.com"
                            } else {
                                "https://api.push.apple.com"
                            };
                            let url = format!("{host}/3/device/{}", device.device_token);
                            let body = serde_json::json!({
                                "aps": {
                                    "alert": {
                                        "title": note.title,
                                        "body": note.body,
                                    },
                                    "sound": "default",
                                    "category": note.category,
                                },
                                "session_id": note.session_id,
                            });
                            let resp = http
                                .post(&url)
                                .header("authorization", format!("bearer {jwt}"))
                                .header("apns-topic", &cfg.bundle_id)
                                .header("apns-push-type", "alert")
                                .header("apns-priority", "10")
                                .json(&body)
                                .send()
                                .await;
                            if let Ok(r) = resp {
                                if r.status().as_u16() == 410 {
                                    devices.remove(&device.device_token);
                                }
                            }
                        }
                    }
                }
                if let Some(url) = webhook_url.as_deref() {
                    let _ = http.post(url).json(&note).send().await;
                }
            }
        });
        Self { tx: Some(tx) }
    }

    pub fn send(&self, payload: NotificationPayload) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(payload);
        }
    }
}

pub struct ApnsJwtSigner {
    key_id: String,
    team_id: String,
    key_pair: EcdsaKeyPair,
    rng: SystemRandom,
    cached: Option<(u64, String)>,
}

impl ApnsJwtSigner {
    pub fn load(cfg: &ApnsConfig) -> Result<Self> {
        let pem = fs::read_to_string(&cfg.key_path)
            .with_context(|| format!("Failed to read APNs key {}", cfg.key_path.display()))?;
        Self::from_pem(cfg.key_id.clone(), cfg.team_id.clone(), &pem)
    }

    pub fn from_pem(key_id: String, team_id: String, pem: &str) -> Result<Self> {
        let der = decode_pkcs8_pem(pem)?;
        let rng = SystemRandom::new();
        let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &rng)
            .map_err(|_| anyhow!("Invalid PKCS#8 P-256 private key for APNs"))?;
        Ok(Self {
            key_id,
            team_id,
            key_pair,
            rng,
            cached: None,
        })
    }

    pub fn token(&mut self) -> Result<String> {
        let now = unix_now();
        if let Some((issued_at, ref tok)) = self.cached {
            if now.saturating_sub(issued_at) < APNS_JWT_REFRESH_SECS {
                return Ok(tok.clone());
            }
        }
        let header = serde_json::json!({
            "alg": "ES256",
            "kid": self.key_id,
        });
        let claims = serde_json::json!({
            "iss": self.team_id,
            "iat": now,
        });
        let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?);
        let claims_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
        let signing_input = format!("{header_b64}.{claims_b64}");
        let sig = self
            .key_pair
            .sign(&self.rng, signing_input.as_bytes())
            .map_err(|_| anyhow!("Failed to sign APNs JWT"))?;
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
        let jwt = format!("{signing_input}.{sig_b64}");
        self.cached = Some((now, jwt.clone()));
        Ok(jwt)
    }
}

fn decode_pkcs8_pem(pem: &str) -> Result<Vec<u8>> {
    let mut b64 = String::new();
    let mut in_block = false;
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed == "-----BEGIN PRIVATE KEY-----" {
            in_block = true;
            continue;
        }
        if trimmed == "-----END PRIVATE KEY-----" {
            break;
        }
        if in_block {
            b64.push_str(trimmed);
        }
    }
    if b64.is_empty() {
        return Err(anyhow!("PEM does not contain a PRIVATE KEY block"));
    }
    BASE64_STD
        .decode(b64.as_bytes())
        .context("Failed to base64-decode PKCS#8 PEM")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
