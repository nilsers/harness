#![allow(clippy::unwrap_used, clippy::expect_used)]

/// Parsed YAML frontmatter from a SKILL.md file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    pub disable_model_invocation: bool,
}

/// Pure-Rust, UTF-8-safe YAML frontmatter parser for SKILL.md files.
///
/// Handles `name:` and `description:` as plain unquoted strings, single-quoted
/// strings (`'...'` with `''`), double-quoted strings (`"..."` with `\"`, `\\`,
/// `\n`, `\t`), block scalars (`|`, `|-`, `|+`, `>`, `>-`, `>+`), and indented
/// multi-line continuations. Ignores unknown keys and nested maps/lists.
/// Parse YAML frontmatter from a SKILL.md document.
///
/// Returns the parsed frontmatter and the markdown content after the closing `---`.
pub fn parse_skill_markdown(content: &str, folder_name: &str) -> (SkillFrontmatter, String) {
    let content = content.trim_start_matches('\u{feff}');

    if !content.starts_with("---") {
        let trimmed = content.trim();
        let fallback_name = normalize_name(folder_name);
        let desc = first_body_description(trimmed);
        return (
            SkillFrontmatter {
                name: fallback_name,
                description: desc,
                disable_model_invocation: false,
            },
            trimmed.to_string(),
        );
    }

    let rest = &content[3..];
    let Some(end_idx) = rest.find("\n---") else {
        let trimmed = content.trim();
        let fallback_name = normalize_name(folder_name);
        let desc = first_body_description(trimmed);
        return (
            SkillFrontmatter {
                name: fallback_name,
                description: desc,
                disable_model_invocation: false,
            },
            trimmed.to_string(),
        );
    };

    let fm_block = &rest[..end_idx];
    let body = rest[end_idx + 4..].trim().to_string();

    let mut frontmatter = SkillFrontmatter::default();

    parse_frontmatter_block(fm_block, &mut frontmatter);

    if frontmatter.name.is_empty() {
        frontmatter.name = normalize_name(folder_name);
    } else {
        frontmatter.name = normalize_name(&frontmatter.name);
    }

    if frontmatter.description.is_empty() {
        frontmatter.description = first_body_description(&body);
    }

    (frontmatter, body)
}

fn parse_frontmatter_block(block: &str, frontmatter: &mut SkillFrontmatter) {
    let lines = block.lines();
    let mut current_key: Option<String> = None;
    let mut current_value: String = String::new();
    let mut in_block_scalar = false;
    let mut block_scalar_content = String::new();
    let mut block_scalar_strip_newline = false;

    let flush_value = |key: &str, value: &mut String, frontmatter: &mut SkillFrontmatter| {
        let value = value.trim();
        if key.eq_ignore_ascii_case("name") && frontmatter.name.is_empty() {
            frontmatter.name = value.to_string();
        } else if key.eq_ignore_ascii_case("description") && frontmatter.description.is_empty() {
            frontmatter.description = value.to_string();
        } else if key.eq_ignore_ascii_case("disable-model-invocation") {
            frontmatter.disable_model_invocation = value.eq_ignore_ascii_case("true");
        }
    };

    for line in lines {
        if in_block_scalar {
            if line.is_empty() {
                block_scalar_content.push('\n');
                continue;
            }

            let indent = line.chars().take_while(|c| *c == ' ').count();
            if indent > 0 {
                block_scalar_content.push_str(line);
                block_scalar_content.push('\n');
                continue;
            }

            // End of block scalar
            in_block_scalar = false;
            if block_scalar_strip_newline && block_scalar_content.ends_with('\n') {
                block_scalar_content.pop();
            }
            flush_value(
                current_key.as_deref().unwrap_or(""),
                &mut block_scalar_content,
                frontmatter,
            );
            current_key = None;
            current_value.clear();
            continue;
        }

        if line.trim().is_empty() || line.trim().starts_with('#') {
            continue;
        }

        if line.trim().starts_with("- ") || line.trim().starts_with("-\t") {
            continue;
        }

        if let Some(colon_idx) = line.find(':') {
            let key_part = &line[..colon_idx];
            let value_part = &line[colon_idx + 1..];

            if line.starts_with(|c: char| !c.is_whitespace()) {
                if let Some(ref key) = current_key {
                    flush_value(key, &mut current_value, frontmatter);
                }
                current_value.clear();

                let key = key_part.trim().to_string();
                let value = value_part.trim();

                current_key = Some(key);

                if value.is_empty() {
                    in_block_scalar = true;
                    block_scalar_content.clear();
                    block_scalar_strip_newline = false;
                    continue;
                } else if value.starts_with('|') || value.starts_with('>') {
                    in_block_scalar = true;
                    block_scalar_content.clear();
                    block_scalar_strip_newline = value.ends_with('-');
                    continue;
                } else if value.starts_with('"') && value.ends_with('"') && value.len() >= 2 {
                    let inner = &value[1..value.len() - 1];
                    current_value = expand_double_quotes(inner);
                } else if value.starts_with('\'') && value.ends_with('\'') && value.len() >= 2 {
                    let inner = &value[1..value.len() - 1];
                    current_value = inner.replace("''", "'");
                } else {
                    current_value = value.to_string();
                }
            } else if current_key.is_some() {
                if !current_value.is_empty() {
                    current_value.push(' ');
                }
                current_value.push_str(line.trim());
            }
        }
    }

    if let Some(ref key) = current_key {
        flush_value(key, &mut current_value, frontmatter);
    }
}

fn expand_double_quotes(s: &str) -> String {
    let mut result = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => result.push('"'),
                Some('\\') => result.push('\\'),
                Some('n') => result.push('\n'),
                Some('t') => result.push('\t'),
                Some(other) => {
                    result.push('\\');
                    result.push(other);
                }
                None => result.push('\\'),
            }
        } else {
            result.push(c);
        }
    }
    result
}

fn first_body_description(body: &str) -> String {
    let max_len = 160;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("<!--") {
            continue;
        }
        let truncated = truncate_to_char_boundary(trimmed, max_len);
        return truncated.to_string();
    }
    String::new()
}

fn normalize_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized: String = trimmed
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_whitespace() || c == '/' || c == '\\' {
                '-'
            } else {
                c
            }
        })
        .collect();
    let collapsed: String = normalized.chars().fold(String::new(), |mut acc, c| {
        if c == '-' && acc.ends_with('-') {
            acc
        } else {
            acc.push(c);
            acc
        }
    });
    collapsed.trim_matches('-').to_string()
}

fn truncate_to_char_boundary(s: &str, max_bytes: usize) -> &str {
    let end = crate::tool::floor_char_boundary(s, max_bytes);
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_frontmatter_returns_folder_name() {
        let (frontmatter, body) = parse_skill_markdown("Just markdown content", "my-skill");
        assert_eq!(frontmatter.name, "my-skill");
        assert_eq!(body, "Just markdown content");
        assert_eq!(frontmatter.description, "Just markdown content");
        assert!(!frontmatter.disable_model_invocation);
    }

    #[test]
    fn parses_name_and_description() {
        let input = r#"---
name: My Cool Skill
description: Does cool things
---

# My Skill

This is the body.
"#;
        let (frontmatter, body) = parse_skill_markdown(input, "fallback");
        assert_eq!(frontmatter.name, "my-cool-skill");
        assert_eq!(frontmatter.description, "Does cool things");
        assert!(body.contains("This is the body."));
    }

    #[test]
    fn double_quoted_string() {
        let input = r#"---
name: "Quoted Skill"
description: "A skill with \"quotes\" inside"
---

Body here.
"#;
        let (frontmatter, _) = parse_skill_markdown(input, "fallback");
        assert_eq!(frontmatter.name, "quoted-skill");
        assert_eq!(frontmatter.description, "A skill with \"quotes\" inside");
    }

    #[test]
    fn single_quoted_string() {
        let input = r#"---
name: 'Single Quoted'
description: 'A skill with ''single'' quotes'
---

Body.
"#;
        let (frontmatter, _) = parse_skill_markdown(input, "fallback");
        assert_eq!(frontmatter.name, "single-quoted");
        assert_eq!(frontmatter.description, "A skill with 'single' quotes");
    }

    #[test]
    fn fallback_description_from_body() {
        let input = r#"---
name: No Desc Skill
---

This is the first real line of the body.
"#;
        let (frontmatter, _) = parse_skill_markdown(input, "fallback");
        assert_eq!(frontmatter.name, "no-desc-skill");
        assert_eq!(
            frontmatter.description,
            "This is the first real line of the body."
        );
    }

    #[test]
    fn skips_headings_and_html_comments_for_description() {
        let input = r#"---
name: Skip Headings
---

# Heading

<!-- comment -->

Actual description line.
"#;
        let (frontmatter, _) = parse_skill_markdown(input, "fallback");
        assert_eq!(frontmatter.description, "Actual description line.");
    }

    #[test]
    fn handles_utf8_bom() {
        let input = "\u{feff}---\nname: BOM Skill\ndescription: Has BOM\n---\n\nBody.";
        let (frontmatter, _) = parse_skill_markdown(input, "fallback");
        assert_eq!(frontmatter.name, "bom-skill");
        assert_eq!(frontmatter.description, "Has BOM");
    }

    #[test]
    fn truncates_description_at_char_boundary() {
        let input = r#"---
name: Trunc
description: "Short"
---

"#;
        let (frontmatter, _) = parse_skill_markdown(input, "fallback");
        assert_eq!(frontmatter.description, "Short");
        let multi_byte = "Hello \u{00e9}\u{00e9}\u{00e9} world";
        let truncated = truncate_to_char_boundary(multi_byte, 10);
        assert!(truncated.len() <= 10);
        assert!(truncated.is_char_boundary(truncated.len()));
    }

    #[test]
    fn parses_disable_model_invocation() {
        let input = r#"---
name: Manual Skill
description: Run only when requested
disable-model-invocation: true
---

Body.
"#;
        let (frontmatter, _) = parse_skill_markdown(input, "fallback");
        assert!(frontmatter.disable_model_invocation);

        let input = input.replace("true", "false");
        let (frontmatter, _) = parse_skill_markdown(&input, "fallback");
        assert!(!frontmatter.disable_model_invocation);
    }

    #[test]
    fn normalize_name_collapses_dashes() {
        let result = normalize_name("My  Cool   Skill");
        assert_eq!(result, "my-cool-skill");

        let result2 = normalize_name("path/to/skill");
        assert_eq!(result2, "path-to-skill");
    }
}
