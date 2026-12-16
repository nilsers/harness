use std::path::PathBuf;

pub(crate) fn detect_git_branch(dir: &std::path::Path) -> Option<String> {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        let dot_git = d.join(".git");
        let head_path = if dot_git.is_dir() {
            dot_git.join("HEAD")
        } else if dot_git.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let gitdir = content.trim().strip_prefix("gitdir:")?.trim();
            let resolved = if std::path::Path::new(gitdir).is_absolute() {
                PathBuf::from(gitdir)
            } else {
                d.join(gitdir)
            };
            resolved.join("HEAD")
        } else {
            cur = d.parent();
            continue;
        };
        let head = std::fs::read_to_string(head_path).ok()?;
        let trimmed = head.trim();
        if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
            return Some(branch.to_string());
        }
        let short: String = trimmed.chars().take(7).collect();
        if short.chars().count() == 7 {
            return Some(short);
        }
        return None;
    }
    None
}
