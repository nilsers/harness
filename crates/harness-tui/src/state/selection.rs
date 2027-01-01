use harness_agent::config::ReasoningEffort;
use harness_agent::mcp::{McpInventory, McpServerDetail};
use harness_agent::model_limits::ModelBudgets;
use harness_agent::session::SessionSummary;

#[derive(Debug, Clone, Default)]
pub struct FilterState {
    pub text: String,
    pub active: bool,
}

impl FilterState {
    pub fn is_shown(&self) -> bool {
        self.active || !self.text.is_empty()
    }

    pub fn push_char(&mut self, c: char) {
        self.text.push(c);
    }

    pub fn pop(&mut self) {
        self.text.pop();
    }

    pub fn clear(&mut self) {
        self.text.clear();
    }
}

pub fn selection_window(selected: usize, scroll: usize, visible_rows: usize) -> (usize, usize) {
    if visible_rows == 0 {
        return (selected, scroll);
    }
    let scroll = if selected < scroll {
        selected
    } else if selected >= scroll.saturating_add(visible_rows) {
        selected.saturating_add(1).saturating_sub(visible_rows)
    } else {
        scroll
    };
    (selected, scroll)
}

fn clamp_index(selected: &mut usize, scroll: &mut usize, filtered_len: usize) {
    if filtered_len == 0 {
        *selected = 0;
        *scroll = 0;
    } else if *selected >= filtered_len {
        *selected = filtered_len - 1;
    }
}

pub const EFFORT_OPTIONS: &[(Option<ReasoningEffort>, &str, &str)] = &[
    (None, "default", "Server default (omit reasoning_effort)"),
    (Some(ReasoningEffort::None), "none", "Disable reasoning"),
    (
        Some(ReasoningEffort::Minimal),
        "minimal",
        "Lightest reasoning budget",
    ),
    (Some(ReasoningEffort::Low), "low", "Fast, brief reasoning"),
    (
        Some(ReasoningEffort::Medium),
        "medium",
        "Balanced reasoning depth",
    ),
    (Some(ReasoningEffort::High), "high", "Deep reasoning budget"),
    (
        Some(ReasoningEffort::XHigh),
        "xhigh",
        "Deepest reasoning budget",
    ),
];

pub fn effort_options_for(
    supported: &[Option<ReasoningEffort>],
) -> Vec<&'static (Option<ReasoningEffort>, &'static str, &'static str)> {
    if supported.is_empty() {
        return EFFORT_OPTIONS.iter().collect();
    }
    EFFORT_OPTIONS
        .iter()
        .filter(|(effort, _, _)| supported.contains(effort))
        .collect()
}

pub struct EffortSelection {
    pub options: Vec<&'static (Option<ReasoningEffort>, &'static str, &'static str)>,
    pub selected_index: usize,
    pub current_effort: Option<ReasoningEffort>,
}

impl EffortSelection {
    pub fn new(current_effort: Option<ReasoningEffort>) -> Self {
        Self::with_supported(current_effort, &[])
    }

    pub fn with_supported(
        current_effort: Option<ReasoningEffort>,
        supported: &[Option<ReasoningEffort>],
    ) -> Self {
        let options = effort_options_for(supported);
        let selected_index = options
            .iter()
            .position(|(opt, _, _)| *opt == current_effort)
            .unwrap_or(0);
        Self {
            options,
            selected_index,
            current_effort,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderOption {
    pub name: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub is_mlx: bool,
    pub source_label: &'static str,
    pub is_active: bool,
}

pub struct ProviderSelection {
    pub providers: Vec<ProviderOption>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub filter: FilterState,
}

impl ProviderSelection {
    pub fn from_config(
        cfg: &harness_agent::providers::ProvidersConfig,
        current_base_url: &str,
        current_is_mlx: bool,
    ) -> Self {
        let normalized_current = current_base_url.trim().trim_end_matches('/');
        let mut user_items = Vec::new();
        let mut builtin_items = Vec::new();
        let mut matched_current = false;

        for (name, (profile, source)) in cfg.merged() {
            let normalized = profile.normalized_base_url();
            let is_active = !normalized_current.is_empty() && normalized == normalized_current;
            if is_active {
                matched_current = true;
            }
            let is_mlx = profile.is_mlx();
            let opt = ProviderOption {
                name,
                base_url: profile.base_url,
                api_key: None,
                is_mlx,
                source_label: source.label(),
                is_active,
            };
            match source {
                harness_agent::providers::ProviderSource::User => user_items.push(opt),
                harness_agent::providers::ProviderSource::BuiltIn => builtin_items.push(opt),
            }
        }

        let mut providers = Vec::with_capacity(user_items.len() + builtin_items.len() + 1);
        if !matched_current && !normalized_current.is_empty() {
            providers.push(ProviderOption {
                name: "current".to_string(),
                base_url: normalized_current.to_string(),
                api_key: None,
                is_mlx: current_is_mlx,
                source_label: "current",
                is_active: true,
            });
        }
        providers.extend(user_items);
        providers.extend(builtin_items);

        let selected_index = providers.iter().position(|p| p.is_active).unwrap_or(0);
        Self {
            providers,
            selected_index,
            scroll_offset: 0,
            filter: FilterState::default(),
        }
    }

    pub fn filtered_providers(&self) -> Vec<&ProviderOption> {
        let needle = self.filter.text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.providers.iter().collect();
        }
        self.providers
            .iter()
            .filter(|p| {
                p.name.to_ascii_lowercase().contains(&needle)
                    || p.base_url.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_providers().len();
        clamp_index(&mut self.selected_index, &mut self.scroll_offset, len);
    }
}

pub struct ModelSelection {
    pub models: Vec<String>,
    pub context_windows: std::collections::BTreeMap<String, u64>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub current_model: String,
    pub provider: Option<ProviderOption>,
    pub filter: FilterState,
}

impl ModelSelection {
    #[cfg(test)]
    pub fn new(models: Vec<String>, current_model: String) -> Self {
        use harness_agent::model_limits::resolve_default_budgets;
        let context_windows = models
            .iter()
            .map(|m| {
                let b = resolve_default_budgets(m, false);
                (m.clone(), b.context_window)
            })
            .collect();
        Self::build(models, context_windows, current_model, None)
    }

    pub fn with_provider_budgets(
        entries: Vec<(String, ModelBudgets)>,
        current_model: String,
        provider: Option<ProviderOption>,
    ) -> Self {
        let mut models = Vec::with_capacity(entries.len());
        let mut context_windows = std::collections::BTreeMap::new();
        for (id, budgets) in entries {
            context_windows.insert(id.clone(), budgets.context_window);
            models.push(id);
        }
        Self::build(models, context_windows, current_model, provider)
    }

    fn build(
        models: Vec<String>,
        context_windows: std::collections::BTreeMap<String, u64>,
        current_model: String,
        provider: Option<ProviderOption>,
    ) -> Self {
        let selected_index = models.iter().position(|m| m == &current_model).unwrap_or(0);
        Self {
            models,
            context_windows,
            selected_index,
            scroll_offset: 0,
            current_model,
            provider,
            filter: FilterState::default(),
        }
    }

    pub fn context_window_for(&self, model: &str) -> Option<u64> {
        self.context_windows.get(model).copied()
    }

    pub fn filtered_models(&self) -> Vec<&str> {
        let needle = self.filter.text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.models.iter().map(String::as_str).collect();
        }
        self.models
            .iter()
            .filter(|m| m.to_ascii_lowercase().contains(&needle))
            .map(String::as_str)
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_models().len();
        clamp_index(&mut self.selected_index, &mut self.scroll_offset, len);
    }
}

pub struct SessionSelection {
    pub sessions: Vec<SessionSummary>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub current_session_id: String,
    pub filter: FilterState,
    pub confirm_delete: Option<String>,
}

impl SessionSelection {
    pub fn new(sessions: Vec<SessionSummary>, current_session_id: String) -> Self {
        Self {
            sessions,
            selected_index: 0,
            scroll_offset: 0,
            current_session_id,
            filter: FilterState::default(),
            confirm_delete: None,
        }
    }

    pub fn filtered_sessions(&self) -> Vec<&SessionSummary> {
        let needle = self.filter.text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.sessions.iter().collect();
        }
        self.sessions
            .iter()
            .filter(|s| {
                s.title.to_ascii_lowercase().contains(&needle)
                    || s.id.to_ascii_lowercase().contains(&needle)
                    || s.model.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_sessions().len();
        clamp_index(&mut self.selected_index, &mut self.scroll_offset, len);
    }
}

pub struct UpgradeSelection {
    pub current_version: String,
    pub latest_version: String,
}

impl UpgradeSelection {
    pub fn new_available(current: &str, latest: &str) -> Self {
        Self {
            current_version: current.to_string(),
            latest_version: latest.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillModalView {
    List,
    Detail { scroll: u16 },
}

pub struct SkillSelection {
    pub skills: Vec<harness_agent::skills::SkillSpec>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub filter: FilterState,
    pub view: SkillModalView,
}

impl SkillSelection {
    pub fn new(skills: Vec<harness_agent::skills::SkillSpec>) -> Self {
        Self {
            skills,
            selected_index: 0,
            scroll_offset: 0,
            filter: FilterState::default(),
            view: SkillModalView::List,
        }
    }

    pub fn filtered_skills(&self) -> Vec<&harness_agent::skills::SkillSpec> {
        let needle = self.filter.text.trim().to_lowercase();
        if needle.is_empty() {
            return self.skills.iter().collect();
        }
        self.skills
            .iter()
            .filter(|s| {
                s.name.to_lowercase().contains(&needle)
                    || s.description.to_lowercase().contains(&needle)
                    || s.scope.as_str().contains(&needle)
                    || s.origin.dir_label().contains(&needle)
            })
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_skills().len();
        clamp_index(&mut self.selected_index, &mut self.scroll_offset, len);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpModalView {
    List,
    Detail { scroll: u16 },
}

pub struct McpSelection {
    pub inventory: McpInventory,
    pub active_sign_in: Option<String>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub filter: FilterState,
    pub view: McpModalView,
}

impl McpSelection {
    pub fn new(inventory: McpInventory, active_sign_in: Option<String>) -> Self {
        Self {
            inventory,
            active_sign_in,
            selected_index: 0,
            scroll_offset: 0,
            filter: FilterState::default(),
            view: McpModalView::List,
        }
    }

    pub fn filtered_servers(&self) -> Vec<&McpServerDetail> {
        let needle = self.filter.text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.inventory.servers.iter().collect();
        }
        self.inventory
            .servers
            .iter()
            .filter(|s| {
                s.name.to_ascii_lowercase().contains(&needle)
                    || s.state.label().contains(&needle)
                    || s.source.as_str().contains(&needle)
                    || s.transport_label().to_ascii_lowercase().contains(&needle)
                    || s.tools.iter().any(|t| {
                        t.name.to_ascii_lowercase().contains(&needle)
                            || t.description.to_ascii_lowercase().contains(&needle)
                    })
            })
            .collect()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.filtered_servers().len();
        clamp_index(&mut self.selected_index, &mut self.scroll_offset, len);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseClick {
    Single,
    Double,
}

#[cfg(test)]
mod tests {
    use super::selection_window;

    #[test]
    fn selection_window_keeps_selected_row_visible() {
        assert_eq!(selection_window(2, 0, 3), (2, 0));
        assert_eq!(selection_window(3, 0, 3), (3, 1));
        assert_eq!(selection_window(1, 4, 3), (1, 1));
        assert_eq!(selection_window(3, 1, 0), (3, 1));
    }
}
