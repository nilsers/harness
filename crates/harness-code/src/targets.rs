/// Parsed `show` target: `file:symbol` or `file:line`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeShowTarget {
    Line(usize),
    Symbol(String),
}

/// Parse `<file>:<symbol_or_line>` into a file and selector.
pub fn parse_show_target(target: &str) -> Option<(String, CodeShowTarget)> {
    let (path, rest) = target.rsplit_once(':')?;
    if path.is_empty() || rest.is_empty() {
        return None;
    }
    if let Ok(line) = rest.parse::<usize>() {
        if line > 0 {
            return Some((path.to_string(), CodeShowTarget::Line(line)));
        }
    }
    Some((path.to_string(), CodeShowTarget::Symbol(rest.to_string())))
}

/// Parsed `def` target: a `file:line[:col]` cursor or a bare symbol name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeLocateTarget {
    Location {
        path: String,
        line: usize,
        col: usize,
    },
    Symbol(String),
}

/// Parse `<file>:<line>[:<col>]` or a bare symbol name.
pub fn parse_locate_target(target: &str) -> Option<CodeLocateTarget> {
    let mut parts = target.split(':');
    let path = parts.next()?;
    if path.is_empty() {
        return None;
    }
    let line = parts.next()?.parse::<usize>().ok()?;
    if line == 0 {
        return None;
    }
    let col = match parts.next() {
        Some(col) => col.parse::<usize>().ok()?,
        None => 1,
    };
    Some(CodeLocateTarget::Location {
        path: path.to_string(),
        line,
        col: col.max(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_show_and_locate_targets() {
        assert_eq!(
            parse_show_target("src/lib.rs:42"),
            Some(("src/lib.rs".to_string(), CodeShowTarget::Line(42)))
        );
        assert_eq!(
            parse_show_target("src/lib.rs:extract_outline"),
            Some((
                "src/lib.rs".to_string(),
                CodeShowTarget::Symbol("extract_outline".to_string())
            ))
        );
        assert_eq!(parse_show_target("missing"), None);
        assert_eq!(
            parse_locate_target("src/lib.rs:12:3"),
            Some(CodeLocateTarget::Location {
                path: "src/lib.rs".to_string(),
                line: 12,
                col: 3,
            })
        );
        assert_eq!(
            parse_locate_target("src/lib.rs:12"),
            Some(CodeLocateTarget::Location {
                path: "src/lib.rs".to_string(),
                line: 12,
                col: 1,
            })
        );
        assert_eq!(parse_locate_target("src/lib.rs:0"), None);
        assert_eq!(parse_locate_target("src/lib.rs:x"), None);
    }
}
