use super::PlanModeDecision;

pub(super) fn classify_bash_plan_mode(lower: &str) -> PlanModeDecision {
    // Reject output redirections (except harmless 2>/dev/null and 2>&1).
    if has_output_redirection(lower) {
        return PlanModeDecision::BlockMutation {
            reason: "Output redirection is not allowed in Plan Mode.".to_string(),
        };
    }

    // Reject command substitution and backgrounding.
    if has_command_substitution_or_background(lower) {
        return PlanModeDecision::BlockMutation {
            reason:
                "Command substitution, backticks, or backgrounding (&) is not allowed in Plan Mode."
                    .to_string(),
        };
    }

    // Split the command into segments on unquoted pipes, &&, ||, ;, newlines.
    for segment in split_pipeline_segments(lower) {
        if let PlanModeDecision::BlockMutation { reason } = validate_segment(&segment) {
            return PlanModeDecision::BlockMutation { reason };
        }
    }

    PlanModeDecision::AllowReadOnly
}

/// Checks if the command contains output redirection (excluding 2>/dev/null and 2>&1).
fn has_output_redirection(lower: &str) -> bool {
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    let len = chars.len();

    while i < len {
        if chars[i] == '>' {
            i += 1;
            if i < len && chars[i] == '>' {
                i += 1;
            }
            while i < len && chars[i].is_whitespace() {
                i += 1;
            }
            if i < len {
                if chars[i] == '/' {
                    let remaining: String = chars[i..].iter().collect();
                    if remaining.starts_with("/dev/null") || remaining.starts_with("/dev/zero") {
                        continue;
                    }
                    return true;
                } else if chars[i] == '&' {
                    continue;
                }
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

/// Checks if the command contains command substitution ($(...) or backticks) or backgrounding.
fn has_command_substitution_or_background(lower: &str) -> bool {
    if lower.contains("$(") || lower.contains('`') {
        return true;
    }
    for token in lower.split(|c: char| c.is_whitespace() || c == ';') {
        let trimmed = token
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != '.' && c != '-');
        if trimmed == "&" {
            return true;
        }
    }
    false
}

/// Splits a command string into pipeline/compound segments on unquoted |, &&, ||, ;, newlines.
fn split_pipeline_segments(lower: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let chars: Vec<char> = lower.chars().collect();
    let mut current = String::new();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut escape_next = false;
    let mut i = 0;
    let len = chars.len();

    while i < len {
        let c = chars[i];

        if escape_next {
            current.push(c);
            escape_next = false;
            i += 1;
            continue;
        }

        if c == '\\' && !in_single_quote {
            current.push(c);
            escape_next = true;
            i += 1;
            continue;
        }

        if c == '\'' && !in_double_quote {
            in_single_quote = !in_single_quote;
            current.push(c);
            i += 1;
            continue;
        }

        if c == '"' && !in_single_quote {
            in_double_quote = !in_double_quote;
            current.push(c);
            i += 1;
            continue;
        }

        if !in_single_quote && !in_double_quote {
            if c == '|' {
                segments.push(std::mem::take(&mut current).trim().to_string());
                i += if i + 1 < len && chars[i + 1] == '|' {
                    2
                } else {
                    1
                };
                continue;
            }
            if c == '&' && i + 1 < len && chars[i + 1] == '&' {
                segments.push(std::mem::take(&mut current).trim().to_string());
                i += 2;
                continue;
            }
            if c == ';' || c == '\n' {
                segments.push(std::mem::take(&mut current).trim().to_string());
                i += 1;
                continue;
            }
        }

        current.push(c);
        i += 1;
    }

    if !current.trim().is_empty() {
        segments.push(current.trim().to_string());
    }

    segments
}

/// Validates a single pipeline segment against the read-only allowlist.
fn validate_segment(segment: &str) -> PlanModeDecision {
    if segment.is_empty() {
        return PlanModeDecision::AllowReadOnly;
    }

    let stripped = strip_env_assignments(segment);
    let leading_cmd = stripped.split_whitespace().next().unwrap_or("");

    if leading_cmd.is_empty() {
        return PlanModeDecision::BlockMutation {
            reason: format!("Unrecognized command in Plan Mode: `{segment}`"),
        };
    }

    match leading_cmd {
        // Filesystem/text inspection — all safe
        "ls" | "ll" | "tree" | "pwd" | "stat" | "file" | "wc" | "du" | "df" | "realpath"
        | "readlink" | "dirname" | "basename" | "which" | "type" | "whoami" | "uname" | "env"
        | "printenv" | "echo" | "printf" | "true" | "false" | "test" | "[" | "cat" | "head"
        | "tail" | "nl" | "rg" | "grep" | "egrep" | "fgrep" | "ag" | "fd" | "diff" | "cmp"
        | "comm" | "sort" | "uniq" | "cut" | "tr" | "jq" | "yq" | "column" | "rev" | "fold"
        | "strings" | "hexdump" | "xxd" | "od" | "shasum" | "sha256sum" | "md5" | "md5sum"
        | "cksum" => PlanModeDecision::AllowReadOnly,

        // find — allowed only if no mutating primaries
        "find" => {
            const MUTATING_PRIMS: &[&str] = &[
                "-delete", "-exec", "-execdir", "-ok", "-okdir", "-fls", "-fprint", "-fprint0",
                "-fprintf",
            ];
            if let Some(prim) = MUTATING_PRIMS.iter().find(|p| segment.contains(**p)) {
                PlanModeDecision::BlockMutation {
                    reason: format!(
                        "`find` with mutating primary `{prim}` is not allowed in Plan Mode."
                    ),
                }
            } else {
                PlanModeDecision::AllowReadOnly
            }
        }

        // sed — allowed only if no in-place flags
        "sed" => {
            if segment.contains("-i") || segment.contains("--in-place") {
                PlanModeDecision::BlockMutation {
                    reason: "`sed -i` (in-place editing) is not allowed in Plan Mode.".to_string(),
                }
            } else {
                PlanModeDecision::AllowReadOnly
            }
        }

        // awk — allowed only if no system() call or internal redirection
        "awk" => {
            if segment.contains("system(") || segment.contains(">>") || segment.contains("> ") {
                PlanModeDecision::BlockMutation {
                    reason: "`awk` with system() or redirection is not allowed in Plan Mode."
                        .to_string(),
                }
            } else {
                PlanModeDecision::AllowReadOnly
            }
        }

        "git" => classify_git_plan_mode(segment),
        "cargo" => classify_cargo_plan_mode(segment),
        "gh" => classify_gh_plan_mode(segment),

        _ => PlanModeDecision::BlockMutation {
            reason: format!(
                "Command `{leading_cmd}` is not in the read-only allowlist for Plan Mode."
            ),
        },
    }
}

fn classify_git_plan_mode(segment: &str) -> PlanModeDecision {
    let args = strip_global_git_options(segment);
    let subcommand = git_subcommand(&args);

    match subcommand {
        None => PlanModeDecision::BlockMutation {
            reason: "Unrecognized git subcommand in Plan Mode.".to_string(),
        },
        Some(sub) => {
            const READ_ONLY: &[&str] = &[
                "status",
                "diff",
                "log",
                "show",
                "rev-parse",
                "ls-files",
                "ls-tree",
                "blame",
                "shortlog",
                "describe",
                "grep",
                "cat-file",
                "merge-base",
                "rev-list",
            ];
            if READ_ONLY.contains(&sub) {
                return PlanModeDecision::AllowReadOnly;
            }

            if sub == "branch" {
                let mutating_flags = ["-d", "-D", "-m", "-M", "-c", "-f"];
                if mutating_flags.iter().any(|f| segment.contains(f)) {
                    return PlanModeDecision::BlockMutation {
                        reason: "`git branch` with mutating flags is not allowed in Plan Mode."
                            .to_string(),
                    };
                }
                return PlanModeDecision::AllowReadOnly;
            }

            if sub == "tag" {
                let mutating_flags = ["-d", "-a", "-s"];
                if mutating_flags.iter().any(|f| segment.contains(f)) {
                    return PlanModeDecision::BlockMutation {
                        reason: "`git tag` with mutating flags is not allowed in Plan Mode."
                            .to_string(),
                    };
                }
                return PlanModeDecision::AllowReadOnly;
            }

            if sub == "remote" {
                let mutating_flags = ["-a", "-d", "-m", "-M"];
                if mutating_flags.iter().any(|f| segment.contains(f)) {
                    return PlanModeDecision::BlockMutation {
                        reason: "`git remote` with mutating flags is not allowed in Plan Mode."
                            .to_string(),
                    };
                }
                return PlanModeDecision::AllowReadOnly;
            }

            if sub == "config" {
                if segment.contains("--get") || segment.contains("--list") || segment.contains("-l")
                {
                    return PlanModeDecision::AllowReadOnly;
                }
                return PlanModeDecision::BlockMutation {
                    reason: "`git config` without --get/--list/-l is not allowed in Plan Mode."
                        .to_string(),
                };
            }

            PlanModeDecision::BlockMutation {
                reason: format!("`git {sub}` is not a read-only subcommand in Plan Mode."),
            }
        }
    }
}

fn classify_cargo_plan_mode(segment: &str) -> PlanModeDecision {
    match first_subcommand(segment) {
        Some("metadata" | "tree" | "pkgid") => PlanModeDecision::AllowReadOnly,
        Some(other) => PlanModeDecision::BlockMutation {
            reason: format!("`cargo {other}` is not a read-only subcommand in Plan Mode."),
        },
        None => PlanModeDecision::BlockMutation {
            reason: "Unrecognized cargo subcommand in Plan Mode.".to_string(),
        },
    }
}

fn classify_gh_plan_mode(segment: &str) -> PlanModeDecision {
    match first_subcommand(segment) {
        Some("view" | "list" | "status" | "diff" | "checks") => PlanModeDecision::AllowReadOnly,
        Some(other) => PlanModeDecision::BlockMutation {
            reason: format!("`gh {other}` is not a read-only subcommand in Plan Mode."),
        },
        None => PlanModeDecision::BlockMutation {
            reason: "Unrecognized gh subcommand in Plan Mode.".to_string(),
        },
    }
}

fn strip_global_git_options(segment: &str) -> String {
    let words: Vec<&str> = segment.split_whitespace().collect();
    let mut result = Vec::new();
    let mut skip_next = false;

    for word in words {
        if skip_next {
            skip_next = false;
            continue;
        }
        if word == "-C" || word == "--no-pager" || word == "-c" {
            skip_next = true;
            continue;
        }
        result.push(word);
    }

    result.join(" ")
}

fn git_subcommand(segment: &str) -> Option<&str> {
    let words: Vec<&str> = segment.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    let mut skip_next = false;
    for word in &words[1..] {
        if skip_next {
            skip_next = false;
            continue;
        }
        if *word == "-C" || *word == "--no-pager" || *word == "-c" {
            skip_next = true;
            continue;
        }
        return Some(word);
    }
    None
}

fn first_subcommand(segment: &str) -> Option<&str> {
    let words: Vec<&str> = segment.split_whitespace().collect();
    let start = words.iter().position(|w| !w.contains('='))?;
    words.get(start + 1).copied()
}

fn strip_env_assignments(segment: &str) -> &str {
    let mut remaining = segment;
    loop {
        if let Some(eq_pos) = remaining.find('=') {
            let var_part = &remaining[..eq_pos];
            if var_part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !var_part.is_empty()
                && (var_part.as_bytes()[0].is_ascii_alphabetic() || var_part.as_bytes()[0] == b'_')
            {
                remaining = remaining[eq_pos + 1..].trim_start();
                continue;
            }
        }
        break;
    }
    remaining
}
