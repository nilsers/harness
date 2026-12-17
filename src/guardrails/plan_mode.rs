#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::PlanModeDecision;

pub(super) fn classify_bash_plan_mode(lower: &str) -> PlanModeDecision {
    if has_output_redirection(lower) {
        return PlanModeDecision::BlockMutation {
            reason: "Output redirection is not allowed in Plan Mode.".to_string(),
        };
    }

    if has_command_substitution_or_background(lower) {
        return PlanModeDecision::BlockMutation {
            reason:
                "Command substitution, backticks, or backgrounding (&) is not allowed in Plan Mode."
                    .to_string(),
        };
    }

    for segment in split_pipeline_segments(lower) {
        if let PlanModeDecision::BlockMutation { reason } = validate_segment(&segment) {
            return PlanModeDecision::BlockMutation { reason };
        }
    }

    PlanModeDecision::AllowReadOnly
}

fn has_output_redirection(lower: &str) -> bool {
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    let len = chars.len();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut escape_next = false;

    while i < len {
        let c = chars[i];
        if escape_next {
            escape_next = false;
            i += 1;
            continue;
        }
        if c == '\\' && !in_single_quote {
            escape_next = true;
            i += 1;
            continue;
        }
        if c == '\'' && !in_double_quote {
            in_single_quote = !in_single_quote;
            i += 1;
            continue;
        }
        if c == '"' && !in_single_quote {
            in_double_quote = !in_double_quote;
            i += 1;
            continue;
        }

        if !in_single_quote && !in_double_quote && c == '>' {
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

fn has_command_substitution_or_background(lower: &str) -> bool {
    let chars: Vec<char> = lower.chars().collect();
    let len = chars.len();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut escape_next = false;
    let mut i = 0;

    while i < len {
        let c = chars[i];
        if escape_next {
            escape_next = false;
            i += 1;
            continue;
        }
        if c == '\\' && !in_single_quote {
            escape_next = true;
            i += 1;
            continue;
        }
        if c == '\'' && !in_double_quote {
            in_single_quote = !in_single_quote;
            i += 1;
            continue;
        }
        if c == '"' && !in_single_quote {
            in_double_quote = !in_double_quote;
            i += 1;
            continue;
        }

        if !in_single_quote && (c == '`' || (c == '$' && i + 1 < len && chars[i + 1] == '(')) {
            return true;
        }

        if !in_single_quote && !in_double_quote && c == '&' {
            // Allow `&&` (logical AND)
            if i + 1 < len && chars[i + 1] == '&' {
                i += 2;
                continue;
            }
            // Allow fd redirections like `2>&1`, `>&2`, `<&0`
            let prev = i.checked_sub(1).map(|p| chars[p]);
            if matches!(prev, Some('>') | Some('<')) {
                i += 1;
                continue;
            }
            // Any other unquoted `&` (including `cmd &` or `&>file`) is backgrounding / redirection
            return true;
        }
        i += 1;
    }
    false
}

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
        "ls" | "ll" | "tree" | "pwd" | "stat" | "file" | "wc" | "du" | "df" | "realpath"
        | "readlink" | "dirname" | "basename" | "which" | "type" | "whoami" | "uname" | "env"
        | "printenv" | "echo" | "printf" | "true" | "false" | "test" | "[" | "cat" | "head"
        | "tail" | "nl" | "rg" | "grep" | "egrep" | "fgrep" | "ag" | "fd" | "diff" | "cmp"
        | "comm" | "sort" | "uniq" | "cut" | "tr" | "jq" | "yq" | "column" | "rev" | "fold"
        | "strings" | "hexdump" | "xxd" | "od" | "shasum" | "sha256sum" | "md5" | "md5sum"
        | "cksum" => PlanModeDecision::AllowReadOnly,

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

        "sed" => {
            if segment.contains("-i") || segment.contains("--in-place") {
                PlanModeDecision::BlockMutation {
                    reason: "`sed -i` (in-place editing) is not allowed in Plan Mode.".to_string(),
                }
            } else {
                PlanModeDecision::AllowReadOnly
            }
        }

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
        "harness" => classify_harness_plan_mode(segment),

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

fn classify_harness_plan_mode(segment: &str) -> PlanModeDecision {
    let words: Vec<&str> = segment.split_whitespace().collect();
    let sub = match words.get(1) {
        Some(sub) => *sub,
        None => {
            return PlanModeDecision::BlockMutation {
                reason: "Unrecognized harness subcommand in Plan Mode.".to_string(),
            };
        }
    };
    if sub == "code" {
        return classify_harness_code_plan_mode(&words[2..]);
    }
    if sub != "jobs" {
        return PlanModeDecision::BlockMutation {
            reason: format!("`harness {sub}` is not allowed in Plan Mode."),
        };
    }
    match words.get(2).copied() {
        Some("list") => PlanModeDecision::AllowReadOnly,
        Some("log") => {
            let rest = &words[3..];
            if rest.is_empty() || rest[0].parse::<u64>().is_err() {
                return PlanModeDecision::BlockMutation {
                    reason: "Usage: `harness jobs log <id> [--tail N]`.".to_string(),
                };
            }
            let mut i = 1;
            while i < rest.len() {
                if rest[i] != "--tail" || rest.get(i + 1).is_none() {
                    return PlanModeDecision::BlockMutation {
                        reason: "Only `--tail N` is allowed for `harness jobs log` in Plan Mode."
                            .to_string(),
                    };
                }
                if rest[i + 1].parse::<usize>().is_err() {
                    return PlanModeDecision::BlockMutation {
                        reason: format!("invalid --tail value '{}'", rest[i + 1]),
                    };
                }
                i += 2;
            }
            PlanModeDecision::AllowReadOnly
        }
        Some(other) => PlanModeDecision::BlockMutation {
            reason: format!("`harness jobs {other}` is not a read-only subcommand in Plan Mode."),
        },
        None => PlanModeDecision::BlockMutation {
            reason: "Unrecognized `harness jobs` subcommand in Plan Mode.".to_string(),
        },
    }
}

fn classify_harness_code_plan_mode(rest: &[&str]) -> PlanModeDecision {
    const READ_ONLY_ACTIONS: &[&str] = &[
        "status", "map", "outline", "show", "search", "def", "refs", "impls", "check",
    ];

    let mut i = 0;
    while rest.get(i) == Some(&"--json")
        || rest.get(i).map(|w| w.starts_with("--workdir=")) == Some(true)
        || rest.get(i).map(|w| w.starts_with("--backend=")) == Some(true)
        || rest.get(i).map(|w| w.starts_with("--scip-index=")) == Some(true)
    {
        i += 1;
    }
    if rest
        .get(i)
        .is_some_and(|w| *w == "--workdir" || *w == "--scip-index")
    {
        i += 2;
    }
    if rest.get(i).is_some_and(|w| *w == "--backend") {
        i += 2;
    }

    let action = match rest.get(i) {
        Some(action) => *action,
        None => {
            return PlanModeDecision::BlockMutation {
                reason: "Unrecognized `harness code` subcommand in Plan Mode.".to_string(),
            };
        }
    };
    if !READ_ONLY_ACTIONS.contains(&action) {
        return PlanModeDecision::BlockMutation {
            reason: format!("`harness code {action}` is not a read-only subcommand in Plan Mode."),
        };
    }

    i += 1;
    while i < rest.len() {
        let word = rest[i];
        if word == "--json" || word == "--workdir" {
            i += 1;
            continue;
        }
        if matches!(
            word,
            "--limit" | "--max-lines" | "--backend" | "--scip-index" | "--role"
        ) && rest.get(i + 1).is_some()
        {
            i += 2;
            continue;
        }
        if word.starts_with("--limit=")
            || word.starts_with("--max-lines=")
            || word.starts_with("--workdir=")
            || word.starts_with("--backend=")
            || word.starts_with("--scip-index=")
            || word.starts_with("--role=")
        {
            i += 1;
            continue;
        }
        if !word.starts_with('-') {
            i += 1;
            continue;
        }
        return PlanModeDecision::BlockMutation {
            reason: format!(
                "`{word}` is not a read-only flag for `harness code {action}` in Plan Mode."
            ),
        };
    }

    PlanModeDecision::AllowReadOnly
}

fn filter_global_git_options<'a>(words: &[&'a str]) -> Vec<&'a str> {
    let mut result = Vec::with_capacity(words.len());
    let mut skip_next = false;

    for &word in words {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(word, "-c" | "--git-dir" | "--work-tree") {
            skip_next = true;
            continue;
        }
        if matches!(word, "--no-pager" | "--bare" | "--no-replace-objects")
            || word.starts_with("--git-dir=")
            || word.starts_with("--work-tree=")
        {
            continue;
        }
        result.push(word);
    }

    result
}

fn strip_global_git_options(segment: &str) -> String {
    let words: Vec<&str> = segment.split_whitespace().collect();
    filter_global_git_options(&words).join(" ")
}

fn git_subcommand(segment: &str) -> Option<&str> {
    let words: Vec<&str> = segment.split_whitespace().collect();
    let rest = words.get(1..)?;
    filter_global_git_options(rest).into_iter().next()
}

fn first_subcommand(segment: &str) -> Option<&str> {
    let words: Vec<&str> = segment.split_whitespace().collect();
    let start = words.iter().position(|w| !w.contains('='))?;
    words.get(start + 1).copied()
}

fn strip_env_assignments(segment: &str) -> &str {
    let mut remaining = segment.trim_start();
    while let Some(first) = remaining.split_whitespace().next() {
        if let Some((var, _)) = first.split_once('=') {
            if !var.is_empty()
                && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && (var.as_bytes()[0].is_ascii_alphabetic() || var.as_bytes()[0] == b'_')
            {
                remaining = remaining[first.len()..].trim_start();
                continue;
            }
        }
        break;
    }
    remaining
}
