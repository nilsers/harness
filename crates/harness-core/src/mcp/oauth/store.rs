use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::super::config::home_dir;
use crate::debug_log;
use crate::session::unix_now;

pub const GLOBAL_MCP_AUTH_FILE: &str = ".harness/mcp-auth.json";
pub const GLOBAL_MCP_TRUST_FILE: &str = ".harness/mcp-trust.json";
pub const EXPIRY_SKEW_SECS: u64 = 60;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCredentials {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_metadata_url: Option<String>,
}

impl fmt::Debug for StoredCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCredentials")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .field("token_endpoint", &self.token_endpoint)
            .field("resource_metadata_url", &self.resource_metadata_url)
            .finish()
    }
}

impl StoredCredentials {
    pub fn is_expiring_within(&self, skew_secs: u64) -> bool {
        self.is_expiring_at(unix_now(), skew_secs)
    }

    pub fn is_expiring_at(&self, now_secs: u64, skew_secs: u64) -> bool {
        match self.expires_at {
            Some(exp) => now_secs.saturating_add(skew_secs) >= exp,
            None => false,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct AuthStoreFile {
    #[serde(default)]
    servers: BTreeMap<String, StoredCredentials>,
}

/// Persisted trust decisions for MCP server entries that are not user-authored
/// global config (project `.harness/mcp.json` or `--mcp-config` overrides).
///
/// A server is trusted when its spec fingerprint (name, source, transport
/// details) matches the fingerprint stored here. Any change to the entry —
/// including its command, args, env, URL, or auth settings — invalidates the
/// trust record, so an edited file must be re-approved before its stdio
/// process can launch automatically.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedServer {
    pub fingerprint: String,
    pub trusted_at: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct TrustStoreFile {
    #[serde(default)]
    servers: BTreeMap<String, TrustedServer>,
}

pub struct TrustStore {
    path: PathBuf,
    file_lock: Arc<Mutex<()>>,
}

impl TrustStore {
    pub fn global() -> Result<Arc<Self>> {
        let home = home_dir()
            .ok_or_else(|| anyhow::anyhow!("HOME is not set; cannot locate global trust store"))?;
        Ok(Self::with_path(home.join(GLOBAL_MCP_TRUST_FILE)))
    }

    pub fn with_path(path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            path,
            file_lock: Arc::new(Mutex::new(())),
        })
    }

    /// Returns true when `fingerprint` matches the stored trust record for `key`.
    pub async fn is_trusted(&self, key: &str, fingerprint: &str) -> bool {
        match tokio::task::spawn_blocking({
            let path = self.path.clone();
            move || read_trust_file(&path)
        })
        .await
        {
            Ok(Ok(file)) => file
                .servers
                .get(key)
                .map(|entry| entry.fingerprint == fingerprint)
                .unwrap_or(false),
            Ok(Err(err)) => {
                debug_log::log(
                    "mcp.trust",
                    &format!("failed to load trust store, treating as untrusted: {err:#}"),
                );
                false
            }
            Err(err) => {
                debug_log::log(
                    "mcp.trust",
                    &format!("trust store task failed, treating as untrusted: {err:#}"),
                );
                false
            }
        }
    }

    /// Record trust for `key` with the given fingerprint (invalidates older
    /// fingerprints for the same key).
    pub async fn trust(&self, key: &str, fingerprint: &str) -> Result<()> {
        offload_store(self.file_lock.clone(), {
            let path = self.path.clone();
            let key = key.to_string();
            let fingerprint = fingerprint.to_string();
            move || {
                let mut file = read_trust_file(&path)?;
                file.servers.insert(
                    key.clone(),
                    TrustedServer {
                        fingerprint: fingerprint.clone(),
                        trusted_at: unix_now(),
                    },
                );
                write_trust_file(&path, &file)
            }
        })
        .await
    }

    /// Remove a trust record. Returns true when a record existed.
    pub async fn untrust(&self, key: &str) -> Result<bool> {
        offload_store(self.file_lock.clone(), {
            let path = self.path.clone();
            let key = key.to_string();
            move || {
                let mut file = read_trust_file(&path)?;
                let existed = file.servers.remove(&key).is_some();
                if existed {
                    write_trust_file(&path, &file)?;
                }
                Ok(existed)
            }
        })
        .await
    }
}

pub struct CredentialStore {
    path: PathBuf,
    file_lock: Arc<Mutex<()>>,
    refresh_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    active_logins: Arc<Mutex<HashSet<String>>>,
}

pub struct LoginGuard {
    key: String,
    active_logins: Arc<Mutex<HashSet<String>>>,
}

impl Drop for LoginGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.active_logins.lock() {
            guard.remove(&self.key);
        }
    }
}

impl CredentialStore {
    pub fn global() -> Result<Arc<Self>> {
        let home = home_dir().ok_or_else(|| {
            anyhow::anyhow!("HOME is not set; cannot locate global credential store")
        })?;
        Ok(Self::with_path(home.join(GLOBAL_MCP_AUTH_FILE)))
    }

    pub fn with_path(path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            path,
            file_lock: Arc::new(Mutex::new(())),
            refresh_locks: Mutex::new(HashMap::new()),
            active_logins: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    pub fn server_key(name: &str, url: &str) -> String {
        format!("{}|{}", name.trim(), url.trim())
    }

    pub fn refresh_mutex(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.refresh_locks.lock().unwrap_or_else(|p| p.into_inner());
        Arc::clone(
            guard
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    pub fn try_acquire_login(&self, key: &str) -> Option<LoginGuard> {
        let mut guard = self.active_logins.lock().unwrap_or_else(|p| p.into_inner());
        if !guard.insert(key.to_string()) {
            return None;
        }
        Some(LoginGuard {
            key: key.to_string(),
            active_logins: Arc::clone(&self.active_logins),
        })
    }

    pub async fn get(&self, name: &str, url: &str) -> Option<StoredCredentials> {
        offload_store(self.file_lock.clone(), {
            let path = self.path.clone();
            let key = Self::server_key(name, url);
            move || {
                let store = read_auth_store(&path);
                Ok(store.servers.get(&key).cloned())
            }
        })
        .await
        .ok()
        .flatten()
    }

    pub async fn save(&self, name: &str, url: &str, creds: StoredCredentials) -> Result<()> {
        offload_store(self.file_lock.clone(), {
            let path = self.path.clone();
            let key = Self::server_key(name, url);
            move || {
                let mut store = read_auth_store(&path);
                store.servers.insert(key, creds);
                write_auth_store(&path, &store)
            }
        })
        .await
    }

    pub async fn remove(&self, name: &str, url: &str) -> Result<bool> {
        offload_store(self.file_lock.clone(), {
            let path = self.path.clone();
            let key = Self::server_key(name, url);
            move || {
                let mut store = read_auth_store(&path);
                let existed = store.servers.remove(&key).is_some();
                if existed {
                    write_auth_store(&path, &store)?;
                }
                Ok(existed)
            }
        })
        .await
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("failed to create temp auth store {}", path.display()))?;
        f.write_all(bytes)
            .with_context(|| format!("failed to write temp auth store {}", path.display()))?;
        f.sync_all()
            .with_context(|| format!("failed to fsync temp auth store {}", path.display()))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
            .with_context(|| format!("failed to write temp auth store {}", path.display()))?;
        Ok(())
    }
}

fn set_dir_mode_0700(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(dir) {
            let mut perms = meta.permissions();
            if perms.mode() & 0o777 != 0o700 {
                perms.set_mode(0o700);
                let _ = fs::set_permissions(dir, perms);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

fn read_trust_file(path: &Path) -> Result<TrustStoreFile> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).context("failed to parse MCP trust file"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(TrustStoreFile::default()),
        Err(err) => {
            Err(err).with_context(|| format!("failed to read MCP trust file {}", path.display()))
        }
    }
}

fn write_trust_file(path: &Path, file: &TrustStoreFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
        set_dir_mode_0700(parent);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let serialized = serde_json::to_string_pretty(file).context("failed to serialize trust")?;
    {
        let mut f = fs::File::create(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        f.write_all(serialized.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).with_context(|| {
        format!(
            "failed to move trust file {} -> {}",
            tmp.display(),
            path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn read_auth_store(path: &Path) -> AuthStoreFile {
    if !path.is_file() {
        return AuthStoreFile::default();
    }
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            debug_log::log(
                "mcp.oauth",
                &format!("failed to read credential store {}: {err}", path.display()),
            );
            return AuthStoreFile::default();
        }
    };
    match serde_json::from_str::<AuthStoreFile>(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            debug_log::log(
                "mcp.oauth",
                &format!(
                    "corrupt credential store {} (ignoring): {err}",
                    path.display()
                ),
            );
            AuthStoreFile::default()
        }
    }
}

fn write_auth_store(path: &Path, store: &AuthStoreFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
        set_dir_mode_0700(parent);
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mcp-auth.json");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let serialized =
        serde_json::to_string_pretty(store).context("failed to serialize MCP auth store")?;
    write_private_file(&tmp_path, serialized.as_bytes())?;
    fs::rename(&tmp_path, path).with_context(|| {
        let _ = fs::remove_file(&tmp_path);
        format!(
            "failed to atomically commit MCP auth store {}",
            path.display()
        )
    })?;
    Ok(())
}

async fn offload_store<T, F>(lock: Arc<Mutex<()>>, op: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        op()
    })
    .await
    .map_err(|e| anyhow::anyhow!("MCP store task failed: {e}"))?
}
