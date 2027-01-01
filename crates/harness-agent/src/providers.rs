use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{
    is_local_base_url, ReasoningEffort, DEFAULT_MLX_BASE_URL, DEFAULT_OPENAI_BASE_URL,
    DEFAULT_OPENROUTER_BASE_URL,
};

const PROVIDERS_RELATIVE_PATH: &str = ".harness/providers.json";
const OPENROUTER_CREDENTIAL_RELATIVE_PATH: &str = ".harness/credentials/openrouter.key";
const DEFAULT_OLLAMA_BASE_URL: &str = "http://localhost:11434/v1";
const DEFAULT_LMSTUDIO_BASE_URL: &str = "http://localhost:1234/v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderProfile {
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mlx: Option<bool>,
}

impl ProviderProfile {
    pub fn validate(&self, name: &str) -> Result<()> {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            bail!("provider name must not be empty");
        }
        let url = self.base_url.trim();
        if url.is_empty() {
            bail!("provider '{name}' has an empty base_url");
        }
        if !url.starts_with("http://") && !url.starts_with("https://") {
            bail!("provider '{name}' base_url '{url}' must start with http:// or https://");
        }
        if let Some(ref env_name) = self.api_key_env {
            let env_trimmed = env_name.trim();
            if env_trimmed.is_empty() {
                bail!("provider '{name}' has an empty api_key_env");
            }
            if env_trimmed.contains('=') || env_trimmed.chars().any(char::is_whitespace) {
                bail!(
                    "provider '{name}' api_key_env '{env_trimmed}' must be an environment variable name"
                );
            }
        }
        if let Some(ref model) = self.model {
            if model.trim().is_empty() {
                bail!("provider '{name}' has an empty model");
            }
        }
        if let Some(ref api_key) = self.api_key {
            if api_key.trim().is_empty() {
                bail!("provider '{name}' has an empty api_key");
            }
        }
        Ok(())
    }

    pub fn normalized_base_url(&self) -> String {
        self.base_url.trim().trim_end_matches('/').to_string()
    }

    pub fn is_openrouter(&self) -> bool {
        self.normalized_base_url() == DEFAULT_OPENROUTER_BASE_URL
    }

    pub fn is_mlx(&self) -> bool {
        self.mlx.unwrap_or(false)
    }

    pub fn is_local(&self) -> bool {
        is_local_base_url(&self.base_url)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvidersConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderProfile>,
}

impl ProvidersConfig {
    pub fn parse(raw: &str) -> Result<Self> {
        let cfg: Self =
            serde_json::from_str(raw).context("failed to parse providers.json as JSON")?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        for (name, profile) in &self.providers {
            profile.validate(name)?;
        }
        if let Some(ref default_name) = self.default {
            let trimmed = default_name.trim();
            if trimmed.is_empty() {
                bail!("providers.json 'default' must not be empty");
            }
            if !self.providers.contains_key(trimmed) && !builtin_providers().contains_key(trimmed) {
                bail!(
                    "providers.json default provider '{trimmed}' is not defined (available: {})",
                    self.available_names().join(", ")
                );
            }
        }
        Ok(())
    }

    pub fn starter_template() -> Self {
        let mut providers = BTreeMap::new();
        providers.insert(
            "openrouter".to_string(),
            ProviderProfile {
                base_url: DEFAULT_OPENROUTER_BASE_URL.to_string(),
                model: Some("anthropic/claude-sonnet-4".to_string()),
                api_key_env: Some("OPENROUTER_API_KEY".to_string()),
                api_key: None,
                reasoning_effort: None,
                mlx: None,
            },
        );
        providers.insert(
            "mlx".to_string(),
            ProviderProfile {
                base_url: DEFAULT_MLX_BASE_URL.to_string(),
                model: None,
                api_key_env: None,
                api_key: None,
                reasoning_effort: None,
                mlx: Some(true),
            },
        );
        providers.insert(
            "ollama".to_string(),
            ProviderProfile {
                base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
                model: None,
                api_key_env: None,
                api_key: None,
                reasoning_effort: None,
                mlx: None,
            },
        );
        providers.insert(
            "lmstudio".to_string(),
            ProviderProfile {
                base_url: DEFAULT_LMSTUDIO_BASE_URL.to_string(),
                model: None,
                api_key_env: None,
                api_key: None,
                reasoning_effort: None,
                mlx: None,
            },
        );
        Self {
            default: None,
            providers,
        }
    }

    /// Returns merged providers (built-ins overridden by user definitions) with their source.
    pub fn merged(&self) -> BTreeMap<String, (ProviderProfile, ProviderSource)> {
        let mut merged: BTreeMap<String, (ProviderProfile, ProviderSource)> = builtin_providers()
            .into_iter()
            .map(|(name, profile)| (name, (profile, ProviderSource::BuiltIn)))
            .collect();
        for (name, profile) in &self.providers {
            merged.insert(name.clone(), (profile.clone(), ProviderSource::User));
        }
        merged
    }

    pub fn available_names(&self) -> Vec<String> {
        self.merged().into_keys().collect()
    }

    pub fn resolve(&self, name: &str) -> Result<ResolvedProvider> {
        let key = name.trim();
        if key.is_empty() {
            bail!("provider name must not be empty");
        }
        let merged = self.merged();
        if let Some((profile, source)) = merged.get(key) {
            return Ok(ResolvedProvider {
                name: key.to_string(),
                profile: profile.clone(),
                source: *source,
            });
        }
        bail!(
            "unknown provider '{key}' (available: {})",
            self.available_names().join(", ")
        )
    }

    pub fn default_provider_name(&self) -> Option<&str> {
        self.default
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSource {
    User,
    BuiltIn,
}

impl ProviderSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::BuiltIn => "built-in",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProvider {
    pub name: String,
    pub profile: ProviderProfile,
    pub source: ProviderSource,
}

/// Built-in provider presets that work out of the box and can be overridden in `~/.harness/providers.json`.
pub fn builtin_providers() -> BTreeMap<String, ProviderProfile> {
    let mut map = BTreeMap::new();
    map.insert(
        "openai".to_string(),
        ProviderProfile {
            base_url: DEFAULT_OPENAI_BASE_URL.to_string(),
            model: None,
            api_key_env: Some("OPENAI_API_KEY".to_string()),
            api_key: None,
            reasoning_effort: None,
            mlx: None,
        },
    );
    map.insert(
        "openrouter".to_string(),
        ProviderProfile {
            base_url: DEFAULT_OPENROUTER_BASE_URL.to_string(),
            model: None,
            api_key_env: Some("OPENROUTER_API_KEY".to_string()),
            api_key: None,
            reasoning_effort: None,
            mlx: None,
        },
    );
    map.insert(
        "mlx".to_string(),
        ProviderProfile {
            base_url: DEFAULT_MLX_BASE_URL.to_string(),
            model: None,
            api_key_env: None,
            api_key: None,
            reasoning_effort: None,
            mlx: Some(true),
        },
    );
    map.insert(
        "ollama".to_string(),
        ProviderProfile {
            base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            model: None,
            api_key_env: None,
            api_key: None,
            reasoning_effort: None,
            mlx: None,
        },
    );
    map.insert(
        "lmstudio".to_string(),
        ProviderProfile {
            base_url: DEFAULT_LMSTUDIO_BASE_URL.to_string(),
            model: None,
            api_key_env: None,
            api_key: None,
            reasoning_effort: None,
            mlx: None,
        },
    );
    map
}

/// Resolves the API key for a non-OpenRouter provider profile without reading process-global state.
///
/// Priority:
/// 1. Explicit CLI `--api-key`
/// 2. Value of the profile's `api_key_env` environment variable (if configured)
/// 3. Inline `api_key` in the profile (if configured)
/// 4. Fallback `OPENAI_API_KEY` from the environment — only for remote (non-local) profiles,
///    so local endpoints never accidentally receive an OpenAI key.
pub fn resolve_provider_api_key<F>(
    profile: &ProviderProfile,
    explicit_cli_key: Option<&str>,
    openai_env_key: Option<&str>,
    mut get_env: F,
) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    let non_empty = |s: Option<&str>| {
        s.map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };

    if let Some(key) = non_empty(explicit_cli_key) {
        return Some(key);
    }
    if let Some(env_name) = profile
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(val) = get_env(env_name) {
            if let Some(key) = non_empty(Some(&val)) {
                return Some(key);
            }
        }
    }
    if let Some(key) = non_empty(profile.api_key.as_deref()) {
        return Some(key);
    }
    if !profile.is_local() {
        return non_empty(openai_env_key);
    }
    None
}

/// Loads the stored OpenRouter key from `~/.harness/credentials/openrouter.key` if present.
pub fn load_openrouter_stored_key() -> Result<Option<String>> {
    let Some(home) = home_dir() else {
        return Ok(None);
    };
    let path = home.join(OPENROUTER_CREDENTIAL_RELATIVE_PATH);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| {
                format!("failed to read OpenRouter credentials {}", path.display())
            });
        }
    };
    let key = raw.trim();
    if key.is_empty() {
        Ok(None)
    } else {
        Ok(Some(key.to_string()))
    }
}

/// Resolves the runtime API key for any provider profile (including OpenRouter credential store).
pub fn resolve_runtime_api_key(profile: &ProviderProfile) -> Result<Option<String>> {
    let openai_env = std::env::var("OPENAI_API_KEY").ok();
    if profile.is_openrouter() {
        let profile_env = profile
            .api_key_env
            .as_deref()
            .and_then(|name| std::env::var(name.trim()).ok());
        let openrouter_env = profile_env.or_else(|| std::env::var("OPENROUTER_API_KEY").ok());
        if let Some(key) = openrouter_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(Some(key.to_string()));
        }
        if let Some(stored) = load_openrouter_stored_key()? {
            return Ok(Some(stored));
        }
        if let Some(inline) = profile
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(Some(inline.to_string()));
        }
        return Ok(openai_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string));
    }
    Ok(resolve_provider_api_key(
        profile,
        None,
        openai_env.as_deref(),
        |name| std::env::var(name).ok(),
    ))
}

pub struct ProviderStore {
    path: PathBuf,
}

impl ProviderStore {
    pub fn global() -> Result<Self> {
        let home = home_dir().ok_or_else(|| {
            anyhow!("HOME or USERPROFILE is not set; cannot locate providers.json")
        })?;
        Ok(Self::with_path(home.join(PROVIDERS_RELATIVE_PATH)))
    }

    pub fn with_path(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<ProvidersConfig> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProvidersConfig::default());
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to read providers config {}", self.path.display())
                });
            }
        };
        ProvidersConfig::parse(&raw)
            .with_context(|| format!("invalid providers config {}", self.path.display()))
    }

    /// Loads global providers config when a home directory exists. Missing home
    /// directories or missing files return an empty config; parse or I/O errors propagate.
    pub fn load_global() -> Result<ProvidersConfig> {
        if home_dir().is_none() {
            return Ok(ProvidersConfig::default());
        }
        Self::global()?.load()
    }

    pub fn save(&self, config: &ProvidersConfig) -> Result<()> {
        config.validate()?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create providers directory {}", parent.display())
            })?;
        }
        let json =
            serde_json::to_string_pretty(config).context("failed to serialize providers.json")?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, format!("{json}\n"))
            .with_context(|| format!("failed to write temp providers file {}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("failed to save providers config {}", self.path.display()))?;
        Ok(())
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_tmp_dir(tag: &str) -> Result<PathBuf> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "harness_providers_test_{tag}_{}_{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn resolves_builtin_providers_without_user_file() -> Result<()> {
        let cfg = ProvidersConfig::default();
        let openrouter = cfg.resolve("openrouter")?;
        assert_eq!(openrouter.source, ProviderSource::BuiltIn);
        assert!(openrouter.profile.is_openrouter());
        assert_eq!(
            openrouter.profile.api_key_env.as_deref(),
            Some("OPENROUTER_API_KEY")
        );

        let mlx = cfg.resolve("mlx")?;
        assert!(mlx.profile.is_mlx());
        assert!(mlx.profile.is_local());
        assert_eq!(mlx.profile.base_url, DEFAULT_MLX_BASE_URL);

        let ollama = cfg.resolve("ollama")?;
        assert!(ollama.profile.is_local());
        assert_eq!(ollama.profile.base_url, DEFAULT_OLLAMA_BASE_URL);

        let lmstudio = cfg.resolve("lmstudio")?;
        assert!(lmstudio.profile.is_local());
        assert_eq!(lmstudio.profile.base_url, DEFAULT_LMSTUDIO_BASE_URL);
        Ok(())
    }

    #[test]
    fn user_profile_overrides_builtin_and_adds_custom_provider() -> Result<()> {
        let raw = r#"{
            "default": "ollama",
            "providers": {
                "ollama": {
                    "base_url": "http://127.0.0.1:11434/v1",
                    "model": "qwen2.5-coder:32b"
                },
                "deepseek": {
                    "base_url": "https://api.deepseek.com/v1",
                    "api_key_env": "DEEPSEEK_API_KEY",
                    "model": "deepseek-chat",
                    "reasoning_effort": "high"
                }
            }
        }"#;
        let cfg = ProvidersConfig::parse(raw)?;
        assert_eq!(cfg.default_provider_name(), Some("ollama"));

        let ollama = cfg.resolve("ollama")?;
        assert_eq!(ollama.source, ProviderSource::User);
        assert_eq!(ollama.profile.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(ollama.profile.model.as_deref(), Some("qwen2.5-coder:32b"));

        let deepseek = cfg.resolve("deepseek")?;
        assert_eq!(deepseek.source, ProviderSource::User);
        assert_eq!(
            deepseek.profile.reasoning_effort,
            Some(ReasoningEffort::High)
        );

        let openrouter = cfg.resolve("openrouter")?;
        assert_eq!(openrouter.source, ProviderSource::BuiltIn);
        Ok(())
    }

    #[test]
    fn rejects_invalid_provider_configs() {
        assert!(ProvidersConfig::parse(r#"{"unknown": true}"#).is_err());
        assert!(ProvidersConfig::parse(
            r#"{"providers":{"bad":{"base_url":"ftp://localhost:8000/v1"}}}"#
        )
        .is_err());
        assert!(ProvidersConfig::parse(
            r#"{"providers":{"bad":{"base_url":"http://localhost:8000/v1","api_key_env":"BAD=VAR"}}}"#
        )
        .is_err());
        assert!(ProvidersConfig::parse(r#"{"default":"nonexistent","providers":{}}"#).is_err());
        assert!(ProvidersConfig::parse(
            r#"{"providers":{"bad":{"base_url":"http://localhost:8000/v1","model":"   "}}}"#
        )
        .is_err());
    }

    #[test]
    fn unknown_provider_error_lists_available_names() {
        let cfg = ProvidersConfig::default();
        let err = match cfg.resolve("missing") {
            Ok(resolved) => panic!("expected error, got {resolved:?}"),
            Err(err) => err.to_string(),
        };
        assert!(err.contains("unknown provider 'missing'"));
        assert!(err.contains("openrouter"));
        assert!(err.contains("ollama"));
    }

    #[test]
    fn resolves_api_key_without_leaking_openai_key_to_local_provider() {
        let local = ProviderProfile {
            base_url: "http://localhost:11434/v1".to_string(),
            model: None,
            api_key_env: None,
            api_key: None,
            reasoning_effort: None,
            mlx: None,
        };
        assert_eq!(
            resolve_provider_api_key(&local, None, Some("sk-openai"), |_| None),
            None
        );
        assert_eq!(
            resolve_provider_api_key(&local, Some("sk-cli"), Some("sk-openai"), |_| None),
            Some("sk-cli".to_string())
        );

        let remote = ProviderProfile {
            base_url: "https://api.deepseek.com/v1".to_string(),
            model: None,
            api_key_env: Some("DEEPSEEK_API_KEY".to_string()),
            api_key: Some("sk-inline".to_string()),
            reasoning_effort: None,
            mlx: None,
        };
        assert_eq!(
            resolve_provider_api_key(&remote, Some("sk-cli"), Some("sk-openai"), |_| {
                Some("sk-env".to_string())
            }),
            Some("sk-cli".to_string())
        );
        assert_eq!(
            resolve_provider_api_key(&remote, None, Some("sk-openai"), |name| {
                (name == "DEEPSEEK_API_KEY").then(|| "sk-env".to_string())
            }),
            Some("sk-env".to_string())
        );
        assert_eq!(
            resolve_provider_api_key(&remote, None, Some("sk-openai"), |_| None),
            Some("sk-inline".to_string())
        );

        let remote_no_inline = ProviderProfile {
            api_key: None,
            ..remote
        };
        assert_eq!(
            resolve_provider_api_key(&remote_no_inline, None, Some("sk-openai"), |_| None),
            Some("sk-openai".to_string())
        );
    }

    #[test]
    fn store_round_trips_starter_template() -> Result<()> {
        let dir = unique_tmp_dir("roundtrip")?;
        let store = ProviderStore::with_path(dir.join("providers.json"));
        assert_eq!(store.load()?, ProvidersConfig::default());

        let template = ProvidersConfig::starter_template();
        store.save(&template)?;
        let loaded = store.load()?;
        assert_eq!(loaded, template);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
