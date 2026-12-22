pub mod frontmatter;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::debug_log;
use frontmatter::parse_skill_markdown;

pub const MAX_SKILL_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkillScope {
    Project,
    User,
}

impl SkillScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::User => "user",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillOrigin {
    Harness,
    Agents,
}

impl SkillOrigin {
    pub fn dir_label(self) -> &'static str {
        match self {
            Self::Harness => ".harness/skills",
            Self::Agents => ".agents/skills",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSpec {
    pub name: String,
    pub description: String,
    pub body: String,
    pub skill_md_path: PathBuf,
    pub base_dir: PathBuf,
    pub scope: SkillScope,
    pub origin: SkillOrigin,
    pub resource_dirs: Vec<String>,
    pub disable_model_invocation: bool,
}

impl SkillSpec {
    pub fn format_invocation_prompt(&self, user_prompt: Option<&str>) -> String {
        let mut out = format!(
            "<skill name=\"{name}\" scope=\"{scope}\" dir=\"{dir}\" path=\"{path}\">\n\
             {body}\n\
             </skill>\n\n\
             Follow the instructions in the `{name}` skill above (resolve any relative file or script paths against `{dir}`).",
            name = self.name,
            scope = self.scope.as_str(),
            dir = self.base_dir.display(),
            path = self.skill_md_path.display(),
            body = self.body.trim(),
        );
        if let Some(task) = user_prompt.map(str::trim).filter(|s| !s.is_empty()) {
            out.push_str(&format!("\n\nUser request:\n{task}"));
        }
        out
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SkillSummary {
    pub id: String,
    pub description: String,
    pub scope: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, SkillSpec>,
}

impl SkillRegistry {
    pub fn load(workdir: &Path) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self::load_from_roots(home.as_deref(), Some(workdir))
    }

    pub fn load_from_roots(home_dir: Option<&Path>, workdir: Option<&Path>) -> Self {
        let mut skills = BTreeMap::new();

        if let Some(home) = home_dir {
            discover_skills_in_dir(
                &home.join(".agents").join("skills"),
                SkillScope::User,
                SkillOrigin::Agents,
                &mut skills,
            );
            discover_skills_in_dir(
                &home.join(".harness").join("skills"),
                SkillScope::User,
                SkillOrigin::Harness,
                &mut skills,
            );
        }

        if let Some(wd) = workdir {
            let same_as_home = home_dir.is_some_and(|h| paths_refer_to_same_dir(h, wd));
            if !same_as_home {
                discover_skills_in_dir(
                    &wd.join(".agents").join("skills"),
                    SkillScope::Project,
                    SkillOrigin::Agents,
                    &mut skills,
                );
                discover_skills_in_dir(
                    &wd.join(".harness").join("skills"),
                    SkillScope::Project,
                    SkillOrigin::Harness,
                    &mut skills,
                );
            }
        }

        Self { skills }
    }

    pub fn get(&self, query: &str) -> Option<&SkillSpec> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(exact) = self.skills.get(trimmed) {
            return Some(exact);
        }
        let lower = trimmed.to_lowercase();
        self.skills
            .values()
            .find(|s| s.name.to_lowercase() == lower)
    }

    pub fn get_for_model(&self, skill_id: &str) -> Option<&SkillSpec> {
        self.skills
            .get(skill_id)
            .filter(|skill| skill.name == skill_id && is_model_invokable(skill))
    }

    pub fn list_for_model(&self) -> Vec<SkillSummary> {
        self.skills
            .values()
            .filter(|skill| is_model_invokable(skill))
            .map(|skill| SkillSummary {
                id: skill.name.clone(),
                description: skill.description.clone(),
                scope: skill.scope.as_str(),
            })
            .collect()
    }

    pub fn model_prompt(&self) -> String {
        let skills: Vec<String> = self
            .skills
            .values()
            .filter(|skill| is_model_invokable(skill))
            .map(|skill| format!("- ID: {} — {}", skill.name, skill.description))
            .collect();
        if skills.is_empty() {
            return String::new();
        }
        format!(
            "\n\n## Available skills\nUse the `skill` tool with an exact ID to load a skill. \
             Only load a skill when its description matches the task.\n{}",
            skills.join("\n")
        )
    }

    pub fn into_vec(self) -> Vec<SkillSpec> {
        let mut list: Vec<SkillSpec> = self.skills.into_values().collect();
        list.sort_by(|a, b| a.scope.cmp(&b.scope).then_with(|| a.name.cmp(&b.name)));
        list
    }
}

fn is_model_invokable(skill: &SkillSpec) -> bool {
    !skill.disable_model_invocation && !skill.description.trim().is_empty()
}

fn paths_refer_to_same_dir(a: &Path, b: &Path) -> bool {
    fs::canonicalize(a).ok().as_ref() == fs::canonicalize(b).ok().as_ref()
}

fn discover_skills_in_dir(
    dir: &Path,
    scope: SkillScope,
    origin: SkillOrigin,
    skills: &mut BTreeMap<String, SkillSpec>,
) {
    let base_dir = dir.parent().and_then(|p| p.parent()).unwrap_or(dir);
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        let file_name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => continue,
        };

        // Skip hidden directories
        if file_name.starts_with('.') {
            continue;
        }

        if !path.is_dir() {
            continue;
        }

        // Find SKILL.md (prefer uppercase, fallback to lowercase)
        let skill_md = path.join("SKILL.md");
        let skill_md_path = if skill_md.is_file() {
            skill_md
        } else {
            let lower = path.join("skill.md");
            if lower.is_file() {
                lower
            } else {
                continue;
            }
        };

        // Check file size
        let Ok(metadata) = fs::metadata(&skill_md_path) else {
            continue;
        };
        if metadata.len() > MAX_SKILL_BYTES {
            debug_log::log(
                "skills",
                &format!(
                    "Skipping oversized skill at {}: {} bytes > {} max",
                    skill_md_path.display(),
                    metadata.len(),
                    MAX_SKILL_BYTES
                ),
            );
            continue;
        }

        // Read content
        let Ok(content) = fs::read_to_string(&skill_md_path) else {
            continue;
        };
        if content.trim().is_empty() {
            continue;
        }

        // Collect resource directories (non-hidden child dirs)
        let resource_dirs: Vec<String> = fs::read_dir(&path)
            .ok()
            .into_iter()
            .flat_map(|entries| entries.filter_map(|e| e.ok()))
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                if name.starts_with('.') {
                    return None;
                }
                if e.path().is_dir() {
                    Some(name)
                } else {
                    None
                }
            })
            .collect();

        let (frontmatter, body) = parse_skill_markdown(&content, file_name.as_str());

        if frontmatter.name.is_empty() {
            continue;
        }

        let spec = SkillSpec {
            name: frontmatter.name,
            description: frontmatter.description,
            body,
            skill_md_path,
            base_dir: base_dir.to_path_buf(),
            scope,
            origin,
            resource_dirs,
            disable_model_invocation: frontmatter.disable_model_invocation,
        };

        skills.insert(spec.name.clone(), spec);
    }
}
