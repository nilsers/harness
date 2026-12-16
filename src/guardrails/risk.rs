use std::path::Path;

use super::workspace::{path_inside_root, resolve_operand, workspace_root};

pub(super) fn classify_bash_risk(lower: &str, workdir: &Path) -> super::CommandRisk {
    if contains_command_token(lower, "sudo") || contains_command_token(lower, "doas") {
        return super::CommandRisk::HighRisk {
            reason: "Privilege escalation (`sudo`/`doas`) detected",
        };
    }

    if is_destructive_rm(lower, workdir) {
        return super::CommandRisk::HighRisk {
            reason: "Destructive recursive delete (`rm -rf`) detected",
        };
    }

    if contains_command_token(lower, "mkfs")
        || lower.contains("mkfs.")
        || (contains_command_token(lower, "dd") && lower.contains("of="))
    {
        return super::CommandRisk::HighRisk {
            reason: "Raw disk or filesystem write (`mkfs`/`dd`) detected",
        };
    }

    if contains_command_token(lower, "shutdown")
        || contains_command_token(lower, "reboot")
        || lower.contains("kill -9 -1")
        || lower.contains("killall ")
    {
        return super::CommandRisk::HighRisk {
            reason: "System shutdown or mass process kill detected",
        };
    }

    if (lower.contains("curl ") || lower.contains("wget "))
        && (lower.contains("| sh")
            || lower.contains("| bash")
            || lower.contains("| zsh")
            || lower.contains("|sh")
            || lower.contains("|bash"))
    {
        return super::CommandRisk::HighRisk {
            reason: "Remote script piped directly into a shell",
        };
    }

    if lower.contains("git push") && (lower.contains(" --force") || lower.contains(" -f")) {
        return super::CommandRisk::HighRisk {
            reason: "Force-pushing git history (`git push --force`)",
        };
    }
    if lower.contains("git reset --hard") {
        return super::CommandRisk::Safe;
    }
    if lower.contains("git clean") && (lower.contains(" -f") || lower.contains(" --force")) {
        return super::CommandRisk::Safe;
    }

    if lower.contains("chmod -r 777") || lower.contains("chmod 777 /") {
        return super::CommandRisk::HighRisk {
            reason: "Overly permissive `chmod 777` detected",
        };
    }

    if references_sensitive_path(lower) {
        return super::CommandRisk::HighRisk {
            reason: "Access to sensitive credentials or key paths detected",
        };
    }

    super::CommandRisk::Safe
}

pub(super) fn classify_python_risk(lower: &str, workdir: &Path) -> super::CommandRisk {
    if lower.contains("shutil.rmtree") && !rmtree_targets_inside_workspace(lower, workdir) {
        return super::CommandRisk::HighRisk {
            reason: "Recursive directory deletion (`shutil.rmtree`) detected",
        };
    }
    if references_sensitive_path(lower) {
        return super::CommandRisk::HighRisk {
            reason: "Access to sensitive credentials or key paths detected",
        };
    }
    if lower.contains("os.system(") || lower.contains("subprocess.") {
        if let super::CommandRisk::HighRisk { reason } = classify_bash_risk(lower, workdir) {
            return super::CommandRisk::HighRisk { reason };
        }
    }
    super::CommandRisk::Safe
}

/// True when a destructive `rm -rf` targets only the workspace.
///
/// Every non-flag operand must resolve inside the workspace root; if any
/// operand escapes (or the workspace cannot be determined), the command
/// stays high-risk.
fn is_destructive_rm(lower: &str, workdir: &Path) -> bool {
    if !contains_command_token(lower, "rm") {
        return false;
    }
    let destructive_flags = lower.contains(" -rf")
        || lower.contains(" -fr")
        || lower.contains("'-rf'")
        || lower.contains("\"-rf\"")
        || lower.contains("'-fr'")
        || lower.contains("\"-fr\"")
        || (lower.contains(" -r") && lower.contains(" -f"))
        || (lower.contains(" --recursive") && lower.contains(" --force"));
    if !destructive_flags {
        return false;
    }
    !rm_targets_inside_workspace(lower, workdir)
}

/// True when every operand of the `rm` invocation resolves inside the workspace.
fn rm_targets_inside_workspace(lower: &str, workdir: &Path) -> bool {
    let root = workspace_root(workdir);
    let mut operands = Vec::new();
    let mut in_rm = false;
    for token in lower.split_whitespace() {
        if token == "rm" {
            in_rm = true;
            continue;
        }
        if !in_rm {
            continue;
        }
        if token.starts_with('-') {
            continue;
        }
        if token.contains('=') || token.starts_with("&&") || token.starts_with("||") {
            break;
        }
        operands.push(token);
    }
    if operands.is_empty() {
        return false;
    }
    operands.iter().all(|operand| {
        let resolved = resolve_operand(operand.trim_matches(|c| c == '\'' || c == '"'), &root);
        path_inside_root(&resolved, &root)
    })
}

/// True when every string-literal argument of `shutil.rmtree` resolves inside
/// the workspace.
fn rmtree_targets_inside_workspace(lower: &str, workdir: &Path) -> bool {
    let root = workspace_root(workdir);
    let Some(idx) = lower.find("shutil.rmtree") else {
        return false;
    };
    let rest = &lower[idx + "shutil.rmtree".len()..];
    let Some(open) = rest.find('(') else {
        return false;
    };
    let args = &rest[open + 1..];
    let close = args.find(')').unwrap_or(args.len());
    let args = &args[..close];

    let mut targets = Vec::new();
    let mut chars = args.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' || c == '\'' {
            let quote = c;
            let mut lit = String::new();
            for c2 in chars.by_ref() {
                if c2 == quote {
                    break;
                }
                lit.push(c2);
            }
            if !lit.is_empty() {
                targets.push(lit);
            }
        }
    }
    if targets.is_empty() {
        return false;
    }
    targets.iter().all(|target| {
        let resolved = resolve_operand(target, &root);
        path_inside_root(&resolved, &root)
    })
}

fn references_sensitive_path(lower: &str) -> bool {
    const SENSITIVE_PATTERNS: &[&str] = &[
        "~/.ssh",
        "/.ssh/",
        "id_rsa",
        "id_ed25519",
        "~/.aws",
        "/.aws/",
        "~/.gnupg",
        "/.gnupg/",
        "/etc/shadow",
        "/etc/sudoers",
    ];
    SENSITIVE_PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn contains_command_token(lower: &str, token: &str) -> bool {
    lower
        .split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    ';' | '&' | '|' | '(' | ')' | '[' | ']' | ',' | '\'' | '"' | '`' | '\n'
                )
        })
        .any(|part| part == token)
}
