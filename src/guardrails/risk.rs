use super::CommandRisk;

pub(super) fn classify_bash_risk(lower: &str) -> CommandRisk {
    if contains_command_token(lower, "sudo") || contains_command_token(lower, "doas") {
        return CommandRisk::HighRisk {
            reason: "Privilege escalation (`sudo`/`doas`) detected",
        };
    }

    if is_destructive_rm(lower) {
        return CommandRisk::HighRisk {
            reason: "Destructive recursive delete (`rm -rf`) detected",
        };
    }

    if contains_command_token(lower, "mkfs")
        || lower.contains("mkfs.")
        || (contains_command_token(lower, "dd") && lower.contains("of="))
    {
        return CommandRisk::HighRisk {
            reason: "Raw disk or filesystem write (`mkfs`/`dd`) detected",
        };
    }

    if contains_command_token(lower, "shutdown")
        || contains_command_token(lower, "reboot")
        || lower.contains("kill -9 -1")
        || lower.contains("killall ")
    {
        return CommandRisk::HighRisk {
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
        return CommandRisk::HighRisk {
            reason: "Remote script piped directly into a shell",
        };
    }

    if lower.contains("git push") && (lower.contains(" --force") || lower.contains(" -f")) {
        return CommandRisk::HighRisk {
            reason: "Force-pushing git history (`git push --force`)",
        };
    }
    if lower.contains("git reset --hard") {
        return CommandRisk::HighRisk {
            reason: "Hard-resetting git working tree (`git reset --hard`)",
        };
    }
    if lower.contains("git clean") && (lower.contains(" -f") || lower.contains(" --force")) {
        return CommandRisk::HighRisk {
            reason: "Force-cleaning untracked files (`git clean -f`)",
        };
    }

    if lower.contains("chmod -r 777") || lower.contains("chmod 777 /") {
        return CommandRisk::HighRisk {
            reason: "Overly permissive `chmod 777` detected",
        };
    }

    if references_sensitive_path(lower) {
        return CommandRisk::HighRisk {
            reason: "Access to sensitive credentials or key paths detected",
        };
    }

    CommandRisk::Safe
}

pub(super) fn classify_python_risk(lower: &str) -> CommandRisk {
    if lower.contains("shutil.rmtree") {
        return CommandRisk::HighRisk {
            reason: "Recursive directory deletion (`shutil.rmtree`) detected",
        };
    }
    if references_sensitive_path(lower) {
        return CommandRisk::HighRisk {
            reason: "Access to sensitive credentials or key paths detected",
        };
    }
    if lower.contains("os.system(") || lower.contains("subprocess.") {
        if let CommandRisk::HighRisk { reason } = classify_bash_risk(lower) {
            return CommandRisk::HighRisk { reason };
        }
    }
    CommandRisk::Safe
}

fn is_destructive_rm(lower: &str) -> bool {
    if !contains_command_token(lower, "rm") {
        return false;
    }
    lower.contains(" -rf")
        || lower.contains(" -fr")
        || lower.contains("'-rf'")
        || lower.contains("\"-rf\"")
        || lower.contains("'-fr'")
        || lower.contains("\"-fr\"")
        || (lower.contains(" -r") && lower.contains(" -f"))
        || (lower.contains(" --recursive") && lower.contains(" --force"))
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
