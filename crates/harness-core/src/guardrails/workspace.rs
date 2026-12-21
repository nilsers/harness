use std::path::{Component, Path, PathBuf};

/// Canonical, prefix-normalized form of the workspace root.
pub(crate) fn workspace_root(workdir: &Path) -> PathBuf {
    let joined = if workdir.is_absolute() {
        workdir.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(workdir),
            Err(_) => workdir.to_path_buf(),
        }
    };
    normalize_lexical(&joined)
}

/// Resolve a command operand relative to the workspace root.
///
/// Leading `~` (optionally followed by a user name, e.g. `~bob`) is expanded
/// to the home directory. Relative paths join the workspace root.
pub(crate) fn resolve_operand(operand: &str, root: &Path) -> PathBuf {
    let expanded = expand_tilde(operand);
    let path = Path::new(&expanded);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    normalize_lexical(&joined)
}

/// True when `path` is `root` itself or lives inside it.
pub(crate) fn path_inside_root(path: &Path, root: &Path) -> bool {
    let normalized = normalize_lexical(path);
    normalized == root || normalized.starts_with(root)
}

/// Escape `~` and `~user` to the resolved home directory.
fn expand_tilde(operand: &str) -> String {
    if !operand.starts_with('~') {
        return operand.to_string();
    }
    let (head, tail) = match operand.split_once('/') {
        Some((h, t)) => (h, Some(t)),
        None => (operand, None),
    };
    let home = if head == "~" { home_dir() } else { None };
    let home = home.unwrap_or_else(|| head.to_string());
    match tail {
        Some(t) => format!("{home}/{t}"),
        None => home,
    }
}

fn home_dir() -> Option<String> {
    if let Ok(h) = std::env::var("HOME") {
        if !h.is_empty() {
            return Some(h);
        }
    }
    #[cfg(unix)]
    {
        if let Ok(entry) = std::env::var("USER") {
            if !entry.is_empty() {
                if let Ok(out) = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(format!("cd ~{entry} 2>/dev/null && pwd"))
                    .output()
                {
                    if out.status.success() {
                        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Lexically normalize a path: resolve `.` and `..` components without
/// touching the filesystem (nonexistent paths are fine).
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
