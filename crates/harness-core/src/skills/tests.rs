#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(test)]
mod integration_tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::super::{SkillRegistry, SkillScope};

    fn setup_test_dirs() -> (PathBuf, PathBuf, PathBuf) {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "harness_skills_integration_{}_{}",
            std::process::id(),
            suffix
        ));
        let home = tmp.join("home");
        let workdir = tmp.join("workdir");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(home.join(".agents/skills")).unwrap();
        fs::create_dir_all(home.join(".harness/skills")).unwrap();
        fs::create_dir_all(workdir.join(".agents/skills")).unwrap();
        fs::create_dir_all(workdir.join(".harness/skills")).unwrap();
        (tmp, home, workdir)
    }

    fn cleanup(tmp: &PathBuf) {
        let _ = fs::remove_dir_all(tmp);
    }

    fn create_skill(
        dir: &Path,
        folder_name: &str,
        name: &str,
        description: &str,
        body: &str,
        disable_model_invocation: bool,
    ) {
        let skill_dir = dir.join(folder_name);
        fs::create_dir_all(&skill_dir).unwrap();
        let flag = if disable_model_invocation {
            "disable-model-invocation: true\n"
        } else {
            ""
        };
        let content = format!(
            "---\nname: {}\ndescription: {}\n{}---\n\n{}",
            name, description, flag, body
        );
        fs::write(skill_dir.join("SKILL.md"), content).unwrap();
    }

    #[test]
    fn discovers_all_four_roots() {
        let (tmp, home, workdir) = setup_test_dirs();

        create_skill(
            &home.join(".agents/skills"),
            "user-agents",
            "UserAgents",
            "User agents skill",
            "body1",
            false,
        );
        create_skill(
            &home.join(".harness/skills"),
            "user-harness",
            "UserHarness",
            "User harness skill",
            "body2",
            false,
        );
        create_skill(
            &workdir.join(".agents/skills"),
            "proj-agents",
            "ProjAgents",
            "Project agents skill",
            "body3",
            false,
        );
        create_skill(
            &workdir.join(".harness/skills"),
            "proj-harness",
            "ProjHarness",
            "Project harness skill",
            "body4",
            false,
        );

        let registry = SkillRegistry::load_from_roots(Some(&home), Some(&workdir));
        let skills = registry.into_vec();

        assert_eq!(skills.len(), 4);
        assert_eq!(skills[0].scope, SkillScope::Project);
        assert_eq!(skills[1].scope, SkillScope::Project);
        assert_eq!(skills[2].scope, SkillScope::User);
        assert_eq!(skills[3].scope, SkillScope::User);

        cleanup(&tmp);
    }

    #[test]
    fn higher_precedence_overwrites_lower() {
        let (tmp, home, workdir) = setup_test_dirs();

        create_skill(
            &home.join(".harness/skills"),
            "my-skill",
            "MySkill",
            "User level",
            "user body",
            false,
        );
        create_skill(
            &workdir.join(".harness/skills"),
            "my-skill",
            "MySkill",
            "Project level",
            "project body",
            false,
        );

        let registry = SkillRegistry::load_from_roots(Some(&home), Some(&workdir));
        let skills = registry.into_vec();

        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].scope, SkillScope::Project);
        assert_eq!(skills[0].description, "Project level");

        cleanup(&tmp);
    }

    #[test]
    fn skips_empty_files() {
        let tmp = std::env::temp_dir().join(format!(
            "harness_skills_empty_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos()
        ));
        fs::create_dir_all(&tmp).unwrap();
        fs::create_dir_all(tmp.join(".harness/skills")).unwrap();

        let skill_dir = tmp.join(".harness/skills/empty-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "").unwrap();

        let registry = SkillRegistry::load_from_roots(None, Some(&tmp));
        let skills = registry.into_vec();
        assert!(skills.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collects_resource_dirs() {
        let tmp = std::env::temp_dir().join(format!(
            "harness_skills_resources_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos()
        ));
        fs::create_dir_all(&tmp).unwrap();
        fs::create_dir_all(tmp.join(".harness/skills")).unwrap();

        let skill_dir = tmp.join(".harness/skills/res-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: ResSkill\n---\n\nBody.",
        )
        .unwrap();
        fs::create_dir_all(skill_dir.join("scripts")).unwrap();
        fs::create_dir_all(skill_dir.join("references")).unwrap();
        fs::create_dir_all(skill_dir.join("assets")).unwrap();
        fs::create_dir_all(skill_dir.join(".hidden")).unwrap();

        let registry = SkillRegistry::load_from_roots(None, Some(&tmp));
        let skills = registry.into_vec();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].resource_dirs.len(), 3);
        assert!(skills[0].resource_dirs.contains(&"scripts".to_string()));
        assert!(skills[0].resource_dirs.contains(&"references".to_string()));
        assert!(skills[0].resource_dirs.contains(&"assets".to_string()));
        assert!(!skills[0].resource_dirs.contains(&".hidden".to_string()));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn format_invocation_prompt_includes_xml_and_prompt() {
        let tmp = std::env::temp_dir().join(format!(
            "harness_skills_prompt_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos()
        ));
        fs::create_dir_all(&tmp).unwrap();
        fs::create_dir_all(tmp.join(".harness/skills")).unwrap();

        create_skill(
            &tmp.join(".harness/skills"),
            "test-skill",
            "TestSkill",
            "A test",
            "Do the thing.",
            false,
        );

        let registry = SkillRegistry::load_from_roots(None, Some(&tmp));
        let skill = registry.get("testskill").unwrap();

        let prompt = skill.format_invocation_prompt(Some("hello world"));
        assert!(prompt.contains("<skill name=\"testskill\""));
        assert!(prompt.contains("scope=\"project\""));
        assert!(prompt.contains("Do the thing."));
        assert!(prompt.contains("User request:\nhello world"));

        let prompt_no_task = skill.format_invocation_prompt(None);
        assert!(prompt_no_task.contains("Do the thing."));
        assert!(!prompt_no_task.contains("User request"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn case_insensitive_lookup() {
        let tmp = std::env::temp_dir().join(format!(
            "harness_skills_lookup_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos()
        ));
        fs::create_dir_all(&tmp).unwrap();
        fs::create_dir_all(tmp.join(".harness/skills")).unwrap();

        create_skill(
            &tmp.join(".harness/skills"),
            "CamelCase",
            "CamelCase",
            "Camel",
            "Body",
            false,
        );

        let registry = SkillRegistry::load_from_roots(None, Some(&tmp));
        assert!(registry.get("CamelCase").is_some());
        assert!(registry.get("camelcase").is_some());
        assert!(registry.get("CAMELCASE").is_some());
        assert!(registry.get("nonexistent").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn disabled_skill_remains_available_for_explicit_invocation() {
        let (tmp, _home, _workdir) = setup_test_dirs();
        create_skill(
            &tmp.join(".harness/skills"),
            "manual",
            "manual",
            "Manual only",
            "Body.",
            true,
        );

        let registry = SkillRegistry::load_from_roots(None, Some(&tmp));
        assert!(registry.get("manual").is_some_and(|skill| {
            skill.disable_model_invocation
                && skill
                    .format_invocation_prompt(Some("run it"))
                    .contains("Body.")
        }));

        cleanup(&tmp);
    }

    #[test]
    fn model_prompt_filters_disabled_and_lookup_requires_exact_id() {
        let (tmp, _home, _workdir) = setup_test_dirs();
        create_skill(
            &tmp.join(".harness/skills"),
            "eligible",
            "Eligible Skill",
            "Use for eligible work",
            "Eligible body",
            false,
        );
        create_skill(
            &tmp.join(".harness/skills"),
            "manual",
            "Manual Skill",
            "Use only when requested",
            "Manual body",
            true,
        );

        let registry = SkillRegistry::load_from_roots(None, Some(&tmp));
        let prompt = registry.model_prompt();
        assert!(prompt.contains("ID: eligible-skill"));
        assert!(prompt.contains("Use for eligible work"));
        assert!(!prompt.contains("manual-skill"));
        assert!(!prompt.contains("Eligible body"));
        assert!(registry.get_for_model("eligible-skill").is_some());
        assert!(registry.get_for_model("Eligible Skill").is_none());
        assert!(registry.get_for_model("manual-skill").is_none());
        assert!(registry.get("manual-skill").is_some());

        cleanup(&tmp);
    }

    #[test]
    fn empty_query_returns_none() {
        let tmp = std::env::temp_dir().join(format!(
            "harness_skills_empty_query_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos()
        ));
        fs::create_dir_all(&tmp).unwrap();
        fs::create_dir_all(tmp.join(".harness/skills")).unwrap();

        create_skill(
            &tmp.join(".harness/skills"),
            "test",
            "Test",
            "Test",
            "Body",
            false,
        );

        let registry = SkillRegistry::load_from_roots(None, Some(&tmp));
        assert!(registry.get("").is_none());
        assert!(registry.get("  ").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }
}
