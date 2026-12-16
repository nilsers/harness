#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

const MAX_WALK_ENTRIES: usize = 20_000;
const MAX_CANDIDATES: usize = 10;
const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", "dist", "build", ".venv"];

pub struct MentionMatches {
    pub token_start: usize,
    pub query: String,
    pub candidates: Vec<PathBuf>,
}

pub fn find_mention(input: &str, cursor: usize) -> Option<MentionMatches> {
    let chars: Vec<char> = input.chars().collect();
    let mut at = None;
    let mut k = cursor.min(chars.len());
    while k > 0 {
        let c = chars[k - 1];
        if c == '@' {
            at = Some(k - 1);
            break;
        }
        if c.is_whitespace() || c == '@' {
            return None;
        }
        k -= 1;
    }
    let at = at?;
    if at > 0 && !chars[at - 1].is_whitespace() && chars[at - 1] != '(' && chars[at - 1] != '"' {
        return None;
    }
    let mut end = at + 1;
    while end < chars.len() && !chars[end].is_whitespace() {
        end += 1;
    }
    let query: String = chars[at + 1..end.min(cursor)].iter().collect();
    if looks_like_email(&query) {
        return None;
    }
    Some(MentionMatches {
        token_start: at,
        query,
        candidates: Vec::new(),
    })
}

fn looks_like_email(query: &str) -> bool {
    let local: Vec<char> = query.chars().take_while(|c| *c != '@').collect();
    let domain: Vec<char> = query.chars().skip_while(|c| *c != '@').skip(1).collect();
    if local.is_empty() || domain.is_empty() || !domain.contains(&'.') {
        return false;
    }
    local
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-' | '$'))
}

fn dir_children(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        out.push(path);
    }
    out
}

fn is_dir(path: &Path) -> bool {
    path.is_dir()
}

fn score(path: &str, query: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    let q: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    let p: Vec<char> = path.chars().flat_map(|c| c.to_lowercase()).collect();
    if p.len() < q.len() {
        return None;
    }
    let mut best_sub: Option<u32> = None;
    for window_start in 0..=(p.len() - q.len()) {
        if !p[window_start..window_start + q.len()].iter().eq(q.iter()) {
            continue;
        }
        if window_start == 0 {
            return Some(0);
        }
        let prev_sep = matches!(p[window_start - 1], '/' | '_' | '-' | '.' | ' ');
        let s = if prev_sep { 1 } else { 2 };
        best_sub = Some(best_sub.map_or(s, |b: u32| b.min(s)));
    }
    if let Some(s) = best_sub {
        return Some(100 + s);
    }
    let mut qi = 0usize;
    let mut last: Option<usize> = None;
    let mut total: u32 = 0;
    for (pi, c) in p.iter().enumerate() {
        if qi < q.len() && *c == q[qi] {
            if let Some(l) = last {
                total = total.saturating_add((pi - l) as u32);
            }
            last = Some(pi);
            qi += 1;
        }
    }
    if qi == q.len() {
        Some(10_000 + total)
    } else {
        None
    }
}

pub fn candidates_for(workdir: &Path, query: &str) -> Vec<PathBuf> {
    let mut results: Vec<(u32, usize, PathBuf)> = Vec::new();
    let mut stack = vec![(workdir.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if visited >= MAX_WALK_ENTRIES || depth > 8 {
            break;
        }
        for child in dir_children(&dir) {
            visited += 1;
            let rel = child.strip_prefix(workdir).unwrap_or(&child);
            let rel_str = rel.to_string_lossy();
            let is_dir = is_dir(&child);
            let is_hidden = rel_str.starts_with('.') || rel_str.contains("/.");
            if !is_hidden {
                if let Some(s) = score(&rel_str, query) {
                    let key = if is_dir { 0 } else { 1 };
                    results.push((s, key, child.clone()));
                }
            }
            if is_dir && visited < MAX_WALK_ENTRIES {
                stack.push((child, depth + 1));
            }
        }
    }
    results.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    results
        .into_iter()
        .take(MAX_CANDIDATES)
        .map(|r| r.2)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_token_at_start() {
        let m = find_mention("@sr", 3).unwrap();
        assert_eq!(m.token_start, 0);
        assert_eq!(m.query, "sr");
    }

    #[test]
    fn finds_token_after_space() {
        let m = find_mention("read @src/ma", 12).unwrap();
        assert_eq!(m.token_start, 5);
        assert_eq!(m.query, "src/ma");
    }

    #[test]
    fn inner_at_sign_breaks_token() {
        assert!(find_mention("@src@main", 9).is_none());
    }

    #[test]
    fn rejects_email_like() {
        assert!(find_mention("user@example.com", 17).is_none());
    }

    #[test]
    fn rejects_after_word_char() {
        assert!(find_mention("mail@file", 9).is_none());
    }

    #[test]
    fn stops_at_whitespace() {
        assert!(find_mention("look @a b", 9).is_none());
    }

    #[test]
    fn scores_prefix_first() {
        let a = score("src/main.rs", "src");
        let b = score("lib/src/main.rs", "src");
        assert!(a < b);
        assert!(score("notes.txt", "zzz").is_none());
        assert!(score("src/main.rs", "smr").is_some());
    }

    #[test]
    fn email_detection_variants() {
        assert!(looks_like_email("a@b.com"));
        assert!(looks_like_email("first.last@host.co"));
        assert!(!looks_like_email("src/main"));
        assert!(!looks_like_email("a@b"));
    }
}
