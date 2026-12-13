use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::config::ReasoningEffort;

/// Persisted user preferences stored in `~/.harness/prefs.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserPrefs {
    /// Last selected model ID keyed by normalized `base_url`.
    #[serde(default)]
    pub models_by_base_url: BTreeMap<String, String>,
    /// Last selected reasoning effort (`None` = server default).
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
}

impl UserPrefs {
    pub fn model_for(&self, base_url: &str) -> Option<&str> {
        let key = normalize_base_url(base_url);
        self.models_by_base_url.get(key).map(String::as_str)
    }

    pub fn set_model(&mut self, base_url: &str, model: String) {
        let key = normalize_base_url(base_url).to_string();
        self.models_by_base_url.insert(key, model);
    }
}

fn normalize_base_url(base_url: &str) -> &str {
    base_url.trim().trim_end_matches('/')
}

/// Manages atomic JSON persistence for [`UserPrefs`].
#[derive(Debug, Clone)]
pub struct PrefsStore {
    path: PathBuf,
}

impl PrefsStore {
    pub fn global() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
        Ok(Self {
            path: home.join(".harness").join("prefs.json"),
        })
    }

    #[cfg(test)]
    pub fn at_path(path: PathBuf) -> Self {
        Self { path }
    }

    /// Loads preferences from disk, returning defaults if the file does not exist yet.
    pub fn load(&self) -> Result<UserPrefs> {
        if !self.path.exists() {
            return Ok(UserPrefs::default());
        }
        let raw = fs::read_to_string(&self.path)
            .with_context(|| format!("Failed to read prefs file {}", self.path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("Failed to parse prefs file {}", self.path.display()))
    }

    /// Saves preferences atomically via a temporary file and rename.
    pub fn save(&self, prefs: &UserPrefs) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create prefs dir {}", parent.display()))?;
        }
        let tmp_path = self.path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(prefs).context("Failed to serialize prefs")?;
        fs::write(&tmp_path, json)
            .with_context(|| format!("Failed to write temp prefs {}", tmp_path.display()))?;
        fs::rename(&tmp_path, &self.path)
            .with_context(|| format!("Failed to commit prefs {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_loads_model_per_endpoint_and_effort() {
        let dir = std::env::temp_dir().join(format!("harness_prefs_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = PrefsStore::at_path(dir.join("prefs.json"));

        // Missing file loads as defaults.
        let initial = store.load().unwrap();
        assert_eq!(initial, UserPrefs::default());

        let mut prefs = initial;
        prefs.set_model("http://localhost:8000/v1/", "qwen3-coder".to_string());
        prefs.set_model("https://api.openai.com/v1", "gpt-4o".to_string());
        prefs.reasoning_effort = Some(ReasoningEffort::High);
        store.save(&prefs).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(
            loaded.model_for("http://localhost:8000/v1"),
            Some("qwen3-coder")
        );
        assert_eq!(
            loaded.model_for("https://api.openai.com/v1/"),
            Some("gpt-4o")
        );
        assert_eq!(loaded.reasoning_effort, Some(ReasoningEffort::High));

        // Resetting effort to default (None) persists cleanly.
        let mut updated = loaded;
        updated.reasoning_effort = None;
        store.save(&updated).unwrap();
        let reloaded = store.load().unwrap();
        assert_eq!(reloaded.reasoning_effort, None);
        assert_eq!(
            reloaded.model_for("http://localhost:8000/v1"),
            Some("qwen3-coder")
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
