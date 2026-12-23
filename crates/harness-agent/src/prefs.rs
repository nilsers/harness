#![allow(clippy::unwrap_used, clippy::expect_used)]

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::icons::IconMode;
use harness_providers::ReasoningEffort;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyMode {
    #[default]
    Bell,
    System,
    Off,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub models_by_base_url: BTreeMap<String, String>,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reasoning_efforts_by_model: BTreeMap<String, Option<ReasoningEffort>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context_windows_by_model: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_mode: Option<IconMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vim_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<NotifyMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<crate::theme::Theme>,
    /// Opt in to background SCIP auto-indexing in the TUI (default off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scip_auto_index: Option<bool>,
    /// Enable or disable durable task tracking (`tasks` tool and TUI bar/drawer; default on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks_enabled: Option<bool>,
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

    pub fn set_current_model(&mut self, model: &str) {
        let key = model.trim();
        if key.is_empty() {
            return;
        }
        self.model = Some(key.to_string());
    }

    pub fn reasoning_effort_pref_for(&self, model: &str) -> Option<Option<ReasoningEffort>> {
        self.reasoning_efforts_by_model.get(model.trim()).copied()
    }

    pub fn set_reasoning_effort(&mut self, model: &str, effort: Option<ReasoningEffort>) {
        let key = model.trim();
        if key.is_empty() {
            return;
        }
        self.reasoning_efforts_by_model
            .insert(key.to_string(), effort);
    }

    #[cfg(test)]
    pub fn context_window_for(&self, model: &str) -> Option<u64> {
        self.context_windows_by_model.get(model.trim()).copied()
    }

    pub fn set_context_window(&mut self, model: &str, tokens: Option<u64>) {
        let key = model.trim();
        if key.is_empty() {
            return;
        }
        match tokens {
            Some(n) => {
                self.context_windows_by_model.insert(key.to_string(), n);
            }
            None => {
                self.context_windows_by_model.remove(key);
            }
        }
    }
}

fn normalize_base_url(base_url: &str) -> &str {
    base_url.trim().trim_end_matches('/')
}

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

    pub fn at_path(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn load(&self) -> Result<UserPrefs> {
        if !self.path.exists() {
            return Ok(UserPrefs::default());
        }
        let raw = fs::read_to_string(&self.path)
            .with_context(|| format!("Failed to read prefs file {}", self.path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("Failed to parse prefs file {}", self.path.display()))
    }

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

        let initial = store.load().unwrap();
        assert_eq!(initial, UserPrefs::default());

        let mut prefs = initial;
        prefs.set_current_model("qwen3-coder");
        prefs.set_model("http://localhost:8000/v1/", "qwen3-coder".to_string());
        prefs.set_model("https://api.openai.com/v1", "gpt-4o".to_string());
        prefs.reasoning_effort = Some(ReasoningEffort::High);
        prefs.set_reasoning_effort("qwen3-coder", Some(ReasoningEffort::Low));
        prefs.set_reasoning_effort("gpt-4o", Some(ReasoningEffort::High));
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
        assert_eq!(
            loaded.reasoning_effort_pref_for("qwen3-coder"),
            Some(Some(ReasoningEffort::Low))
        );
        assert_eq!(
            loaded.reasoning_effort_pref_for("gpt-4o"),
            Some(Some(ReasoningEffort::High))
        );

        let mut updated = loaded;
        updated.reasoning_effort = None;
        updated.set_reasoning_effort("qwen3-coder", None);
        updated.set_reasoning_effort("gpt-4o", Some(ReasoningEffort::None));
        updated.set_context_window("qwen3-coder", Some(65_536));
        store.save(&updated).unwrap();
        let reloaded = store.load().unwrap();
        assert_eq!(reloaded.model.as_deref(), Some("qwen3-coder"));
        assert_eq!(reloaded.reasoning_effort, None);
        assert_eq!(
            reloaded.reasoning_effort_pref_for("qwen3-coder"),
            Some(None)
        );
        assert_eq!(
            reloaded.reasoning_effort_pref_for("gpt-4o"),
            Some(Some(ReasoningEffort::None))
        );
        assert_eq!(
            reloaded.model_for("http://localhost:8000/v1"),
            Some("qwen3-coder")
        );
        assert_eq!(reloaded.context_window_for("qwen3-coder"), Some(65_536));

        let mut cleared = reloaded;
        cleared.set_context_window("qwen3-coder", None);
        assert_eq!(cleared.context_window_for("qwen3-coder"), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round_trips_icon_mode_and_handles_missing_field() {
        let legacy: UserPrefs = serde_json::from_str(r#"{"models_by_base_url":{}}"#).unwrap();
        assert_eq!(legacy.icon_mode, None);

        let dir =
            std::env::temp_dir().join(format!("harness_prefs_icons_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = PrefsStore::at_path(dir.join("prefs.json"));

        let prefs = UserPrefs {
            icon_mode: Some(IconMode::Unicode),
            ..Default::default()
        };
        store.save(&prefs).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(loaded.icon_mode, Some(IconMode::Unicode));
        let _ = fs::remove_dir_all(&dir);
    }

    fn unwrap_result<T, E: std::fmt::Debug>(result: Result<T, E>, msg: &str) -> T {
        match result {
            Ok(value) => value,
            Err(err) => panic!("{msg}: {err:?}"),
        }
    }

    #[test]
    fn round_trips_scip_auto_index_and_handles_missing_field() {
        let legacy: UserPrefs = unwrap_result(
            serde_json::from_str(r#"{"models_by_base_url":{}}"#),
            "parse legacy",
        );
        assert_eq!(legacy.scip_auto_index, None);

        let dir = std::env::temp_dir().join(format!(
            "harness_prefs_auto_index_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = PrefsStore::at_path(dir.join("prefs.json"));

        let prefs = UserPrefs {
            scip_auto_index: Some(true),
            ..Default::default()
        };
        unwrap_result(store.save(&prefs), "save prefs");
        let loaded = unwrap_result(store.load(), "load prefs");
        assert_eq!(loaded.scip_auto_index, Some(true));

        let raw = unwrap_result(fs::read_to_string(dir.join("prefs.json")), "read raw");
        assert!(raw.contains("\"scip_auto_index\": true"), "raw: {raw}");

        let mut off = loaded;
        off.scip_auto_index = Some(false);
        unwrap_result(store.save(&off), "save prefs");
        let reloaded = unwrap_result(store.load(), "load prefs");
        assert_eq!(reloaded.scip_auto_index, Some(false));

        let _ = fs::remove_dir_all(&dir);
    }
}
