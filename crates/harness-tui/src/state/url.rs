pub fn find_urls(text: &str) -> Vec<UrlMatch> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !is_scheme_start(bytes, i) {
            i += 1;
            continue;
        }
        let Some(end) = scan_url_end(bytes, i) else {
            i += 1;
            continue;
        };
        let url = &text[i..end];
        out.push(UrlMatch {
            start: i,
            end,
            url: url.to_string(),
        });
        i = end;
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlMatch {
    pub start: usize,
    pub end: usize,
    pub url: String,
}

fn is_scheme_start(bytes: &[u8], i: usize) -> bool {
    let lower = |b: u8| b.to_ascii_lowercase();
    let tail = &bytes[i..];
    tail.len() >= 7
        && lower(tail[0]) == b'h'
        && lower(tail[1]) == b't'
        && lower(tail[2]) == b't'
        && lower(tail[3]) == b'p'
        && ((tail[4] == b':' && tail[5] == b'/' && tail[6] == b'/')
            || (tail.len() >= 8
                && lower(tail[4]) == b's'
                && tail[5] == b':'
                && tail[6] == b'/'
                && tail[7] == b'/'))
}

fn scan_url_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut end = start + 7;
    let mut path_started = false;
    let mut depth = 0usize;
    while end < bytes.len() {
        let b = bytes[end];
        let keep = match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => true,
            b'-' | b'_' | b'.' | b'~' => true,
            b'/' | b'?' | b'#' | b'[' | b']' | b'@' | b'!' | b'$' | b'&' | b'\'' | b'*' | b'+'
            | b',' | b'=' | b':' | b';' | b'%' => {
                path_started = true;
                true
            }
            b'(' => {
                path_started = true;
                depth += 1;
                true
            }
            b')' => {
                path_started = true;
                depth > 0
            }
            b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'|' => false,
            0..=b' ' | 0x7f..=255 => false,
            _ => b.is_ascii(),
        };
        if !keep {
            break;
        }
        end += 1;
    }
    while end > start + 7 {
        let b = bytes[end - 1];
        let trail = matches!(b, b'.' | b',' | b':' | b';' | b'!' | b'?' | b'\'');
        if !trail {
            break;
        }
        end -= 1;
    }
    if end - start < 8 {
        return None;
    }
    if !path_started && !bytes[start..end].contains(&b'.') {
        return None;
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::{find_urls, UrlMatch};

    #[test]
    fn finds_http_and_https_urls() {
        let text = "see https://example.com/a?b=1 and http://x.io now";
        let matches = find_urls(text);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].url, "https://example.com/a?b=1");
        assert_eq!(matches[1].url, "http://x.io");
        assert_eq!(&text[matches[0].start..matches[0].end], matches[0].url);
    }

    #[test]
    fn trims_trailing_punctuation() {
        assert_eq!(
            find_urls("visit https://example.com."),
            vec![UrlMatch {
                start: 6,
                end: 25,
                url: "https://example.com".to_string(),
            }]
        );
        assert_eq!(
            find_urls("(https://example.com)"),
            vec![UrlMatch {
                start: 1,
                end: 20,
                url: "https://example.com".to_string(),
            }]
        );
        assert_eq!(
            find_urls("link https://example.com/x, ok"),
            vec![UrlMatch {
                start: 5,
                end: 26,
                url: "https://example.com/x".to_string(),
            }]
        );
    }

    #[test]
    fn keeps_balanced_parentheses() {
        assert_eq!(
            find_urls("wiki https://en.wikipedia.org/wiki/Rust_(programming)"),
            vec![UrlMatch {
                start: 5,
                end: 53,
                url: "https://en.wikipedia.org/wiki/Rust_(programming)".to_string(),
            }]
        );
    }

    #[test]
    fn ignores_bare_words_without_a_dot() {
        assert!(find_urls("the http protocol is old").is_empty());
        assert!(find_urls("see http://localhost").is_empty());
    }

    #[test]
    fn column_ranges_hit_only_matching_url() {
        let text = "see https://example.com/docs and http://x.io end";
        let matches = find_urls(text);
        let first = &matches[0];
        let second = &matches[1];
        assert_eq!(first.url, "https://example.com/docs");
        assert_eq!(&text[first.start..first.end], first.url);
        assert_eq!(&text[second.start..second.end], second.url);
        let hit = |col: usize| {
            matches
                .iter()
                .find(|m| col >= m.start && col < m.end)
                .map(|m| m.url.clone())
        };
        assert_eq!(
            hit(first.start),
            Some("https://example.com/docs".to_string())
        );
        assert_eq!(
            hit(first.end - 1),
            Some("https://example.com/docs".to_string())
        );
        assert_eq!(hit(first.end), None);
        assert_eq!(hit(second.start), Some("http://x.io".to_string()));
        assert_eq!(hit(0), None);
    }

    #[test]
    fn uppercase_scheme_is_accepted() {
        assert_eq!(
            find_urls("HTTPS://Example.COM"),
            vec![UrlMatch {
                start: 0,
                end: 19,
                url: "HTTPS://Example.COM".to_string(),
            }]
        );
    }
}

#[derive(Debug, Clone)]
pub struct UrlHit {
    pub row: usize,
    pub start: usize,
    pub end: usize,
    pub url: String,
}

pub fn compute_url_hits(rows: &[Vec<String>]) -> Vec<UrlHit> {
    let mut hits = Vec::new();
    for (row_idx, cells) in rows.iter().enumerate() {
        let text: String = cells.concat();
        let (gutter, body) = split_gutter(&text);
        for m in find_urls(body) {
            hits.push(UrlHit {
                row: row_idx,
                start: gutter + m.start,
                end: gutter + m.end,
                url: m.url,
            });
        }
    }
    hits
}

pub fn split_gutter(text: &str) -> (usize, &str) {
    if let Some(rest) = text.strip_prefix("  │ ") {
        (5, rest)
    } else if let Some(rest) = text.strip_prefix("│ ") {
        (2, rest)
    } else {
        (0, text)
    }
}

#[cfg(test)]
mod row_tests {
    use super::compute_url_hits;

    #[test]
    fn computes_row_and_gutter_offsets_for_urls() {
        let rows = vec![
            vec![
                "  │ read ".to_string(),
                "https://example.com/docs".to_string(),
            ],
            vec!["plain ".to_string(), "http://x.io".to_string()],
        ];
        let hits = compute_url_hits(&rows);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].row, 0);
        assert_eq!(hits[0].start, 10);
        assert_eq!(hits[0].end, 34);
        assert_eq!(hits[0].url, "https://example.com/docs");
        assert_eq!(hits[1].row, 1);
        assert_eq!(hits[1].start, 6);
        assert_eq!(hits[1].url, "http://x.io");
    }

    #[test]
    fn unicode_before_url_preserves_byte_offsets() {
        let rows = vec![vec!["🚀 https://example.com".to_string()]];
        let hits = compute_url_hits(&rows);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].start, 5);
        assert_eq!(hits[0].url, "https://example.com");
        assert_eq!(rows[0][0].len(), 24);
    }
}
