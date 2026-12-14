use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const OSC_APP_NAME: &str = "harness";
const OSC7501_MAX_MSG_DECODED_BYTES: usize = 2048;
const OSC7501_MAX_SEQUENCE_BYTES: usize = 4096;
const OSC7577_MAX_ARGS: usize = 64;
const OSC7577_MAX_SEQUENCE_BYTES: usize = 2048;

fn is_disallowed_control(c: char) -> bool {
    let code = c as u32;
    code <= 0x1F || code == 0x7F || (0x80..=0x9F).contains(&code)
}

fn sanitize_single_line_msg(raw: &str, max_bytes: usize) -> Option<String> {
    let mut cleaned = String::new();
    let mut prev_space = false;
    for c in raw.chars() {
        if is_disallowed_control(c) {
            if !cleaned.is_empty() && !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(c);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= max_bytes {
        return Some(trimmed.to_string());
    }
    let ellipsis = '…';
    let budget = max_bytes.saturating_sub(ellipsis.len_utf8());
    let mut end = 0;
    for (idx, ch) in trimmed.char_indices() {
        let next = idx + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    let mut out = trimmed[..end].to_string();
    out.push(ellipsis);
    Some(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedKind {
    Permission,
    #[allow(dead_code)]
    Question,
    #[allow(dead_code)]
    Auth,
}

impl BlockedKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OscStatus {
    Idle,
    Working {
        msg: Option<String>,
    },
    Blocked {
        kind: BlockedKind,
        msg: Option<String>,
    },
    Done {
        msg: Option<String>,
    },
    Error {
        msg: Option<String>,
    },
    Clear,
}

/// Format an OSC 7501 (Program Status Protocol) escape sequence.
pub fn format_osc7501(status: &OscStatus) -> String {
    let mut body = match status {
        OscStatus::Clear => return "\x1b]7501;state=clear\x1b\\".to_string(),
        OscStatus::Idle => format!("state=idle:app={OSC_APP_NAME}"),
        OscStatus::Working { .. } => format!("state=working:app={OSC_APP_NAME}"),
        OscStatus::Blocked { kind, .. } => {
            format!("state=blocked:kind={}:app={OSC_APP_NAME}", kind.as_str())
        }
        OscStatus::Done { .. } => format!("state=done:app={OSC_APP_NAME}"),
        OscStatus::Error { .. } => format!("state=error:app={OSC_APP_NAME}"),
    };

    let raw_msg = match status {
        OscStatus::Working { msg }
        | OscStatus::Blocked { msg, .. }
        | OscStatus::Done { msg }
        | OscStatus::Error { msg } => msg.as_deref(),
        OscStatus::Idle | OscStatus::Clear => None,
    };

    if let Some(clean_msg) =
        raw_msg.and_then(|m| sanitize_single_line_msg(m, OSC7501_MAX_MSG_DECODED_BYTES))
    {
        let encoded = base64_encode(clean_msg.as_bytes());
        // "\x1b]7501;" (7) + body + ":msg=" (5) + encoded + "\x1b\\" (2)
        if 7 + body.len() + 5 + encoded.len() + 2 <= OSC7501_MAX_SEQUENCE_BYTES {
            body.push_str(":msg=");
            body.push_str(&encoded);
        }
    }

    format!("\x1b]7501;{body}\x1b\\")
}

/// Deduplicating reporter for OSC 7501 (Program Status Protocol).
#[derive(Debug, Default)]
pub struct Osc7501Reporter {
    enabled: bool,
    last_sent: Option<OscStatus>,
}

impl Osc7501Reporter {
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            last_sent: None,
        }
    }

    pub fn disabled() -> Self {
        Self {
            enabled: false,
            last_sent: None,
        }
    }

    pub fn report<W: Write>(&mut self, writer: &mut W, status: OscStatus) {
        if !self.enabled {
            return;
        }
        if self.last_sent.as_ref() == Some(&status) {
            return;
        }
        let seq = format_osc7501(&status);
        if writer.write_all(seq.as_bytes()).is_ok() {
            let _ = writer.flush();
            self.last_sent = Some(status);
        }
    }

    pub fn clear<W: Write>(&mut self, writer: &mut W) {
        if !self.enabled || self.last_sent.is_none() {
            return;
        }
        self.report(writer, OscStatus::Clear);
    }
}

/// Validate that `argv[0]` is either a bare command name (not starting with `-`)
/// or an absolute path, and that no element contains disallowed control characters.
fn is_valid_osc7577_argv(argv: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return false;
    };
    if first.is_empty() || argv.len() > OSC7577_MAX_ARGS {
        return false;
    }
    let first_is_absolute = Path::new(first).is_absolute();
    let first_is_bare = !first.starts_with('-') && !first.contains('/') && !first.contains('\\');
    if !first_is_absolute && !first_is_bare {
        return false;
    }
    for arg in argv {
        if arg.chars().any(is_disallowed_control) {
            return false;
        }
    }
    true
}

fn validate_osc7577_cwd(cwd: &Path) -> Option<&str> {
    if !cwd.is_absolute() {
        return None;
    }
    let s = cwd.to_str()?;
    if s.is_empty() || s.chars().any(is_disallowed_control) {
        return None;
    }
    Some(s)
}

fn format_osc7577_signed(body_without_mac: &str, token: &str) -> String {
    let mut mac_input = String::with_capacity(body_without_mac.len() + 1 + token.len());
    mac_input.push_str(body_without_mac);
    mac_input.push(':');
    mac_input.push_str(token);
    let mac = sha256_hex(mac_input.as_bytes());
    format!("\x1b]7577;{body_without_mac}:mac={mac}\x1b\\")
}

/// Format an OSC 7577 resume report if valid and within the 2048-byte limit.
pub fn format_osc7577_report(
    pid: u32,
    unix_time: u64,
    argv: &[String],
    cwd: Option<&Path>,
    token: &str,
) -> Option<String> {
    if pid == 0 || unix_time == 0 || token.is_empty() || !is_valid_osc7577_argv(argv) {
        return None;
    }
    let encoded_args: Vec<String> = argv
        .iter()
        .map(|arg| base64_encode(arg.as_bytes()))
        .collect();
    let mut body = format!("pid={pid}:time={unix_time}:argv={}", encoded_args.join(","));
    if let Some(dir) = cwd {
        let dir_str = validate_osc7577_cwd(dir)?;
        body.push_str(":cwd=");
        body.push_str(&base64_encode(dir_str.as_bytes()));
    }
    let seq = format_osc7577_signed(&body, token);
    if seq.len() > OSC7577_MAX_SEQUENCE_BYTES {
        return None;
    }
    Some(seq)
}

/// Format an OSC 7577 clear report.
pub fn format_osc7577_clear(pid: u32, unix_time: u64, token: &str) -> Option<String> {
    if pid == 0 || unix_time == 0 || token.is_empty() {
        return None;
    }
    let body = format!("pid={pid}:time={unix_time}:clear=1");
    Some(format_osc7577_signed(&body, token))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResumeKey {
    argv: Vec<String>,
    cwd: Option<String>,
}

/// Deduplicating reporter for OSC 7577 (Program Resume Protocol).
///
/// Intentionally does NOT implement `Drop` to send `clear=1`: per the OSC 7577
/// specification, a program MUST NOT send `clear` on `SIGHUP`, `SIGTERM`, or
/// terminal loss — only when the user explicitly exits the program.
pub struct Osc7577Reporter {
    token: Option<String>,
    pid: u32,
    last_time: u64,
    last_key: Option<ResumeKey>,
    has_active_record: bool,
}

impl Osc7577Reporter {
    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var_os(k), std::process::id())
    }

    pub fn from_lookup<F>(mut get: F, pid: u32) -> Self
    where
        F: FnMut(&str) -> Option<OsString>,
    {
        let token = get("OSC7577_TOKEN")
            .and_then(|v| v.into_string().ok())
            .filter(|t| !t.is_empty());
        Self {
            token,
            pid,
            last_time: 0,
            last_key: None,
            has_active_record: false,
        }
    }

    #[cfg(test)]
    pub fn with_token(token: String, pid: u32) -> Self {
        Self {
            token: (!token.is_empty()).then_some(token),
            pid,
            last_time: 0,
            last_key: None,
            has_active_record: false,
        }
    }

    fn next_time(&mut self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1)
            .max(1);
        let next = now.max(self.last_time);
        self.last_time = next;
        next
    }

    pub fn report<W: Write>(&mut self, writer: &mut W, argv: &[String], cwd: Option<&Path>) {
        let Some(ref token) = self.token else {
            return;
        };
        let cwd_str = cwd.and_then(validate_osc7577_cwd).map(str::to_string);
        let key = ResumeKey {
            argv: argv.to_vec(),
            cwd: cwd_str,
        };
        if self.last_key.as_ref() == Some(&key) {
            return;
        }

        let token = token.clone();
        let now = self.next_time();
        match format_osc7577_report(self.pid, now, argv, cwd.filter(|p| p.is_absolute()), &token) {
            Some(seq) => {
                if writer.write_all(seq.as_bytes()).is_ok() {
                    let _ = writer.flush();
                    self.last_key = Some(key);
                    self.has_active_record = true;
                }
            }
            None => {
                // Per spec: if a program's command changes to one that cannot be
                // reported, send `clear` so the earlier command is not resumed.
                if self.has_active_record {
                    self.clear(writer);
                }
                self.last_key = Some(key);
            }
        }
    }

    pub fn clear<W: Write>(&mut self, writer: &mut W) {
        let Some(ref token) = self.token else {
            return;
        };
        if !self.has_active_record {
            return;
        }
        let token = token.clone();
        let now = self.next_time();
        if let Some(seq) = format_osc7577_clear(self.pid, now, &token) {
            if writer.write_all(seq.as_bytes()).is_ok() {
                let _ = writer.flush();
            }
        }
        self.has_active_record = false;
        self.last_key = None;
    }
}

/// Standard RFC 4648 base64 encoder with `=` padding.
pub(crate) fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// FIPS 180-4 SHA-256 returning 64 lowercase hexadecimal characters.
pub(crate) fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 72);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for block in padded.as_chunks::<64>().0 {
        for (i, &chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    #[test]
    fn base64_matches_standard_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"nvim"), "bnZpbQ==");
        assert_eq!(base64_encode(b"-S"), "LVM=");
        assert_eq!(
            base64_encode(b"Apply 3 to add, 1 to change, 0 to destroy?"),
            "QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/"
        );
    }

    #[test]
    fn sha256_matches_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn osc7577_matches_official_spec_vectors() {
        let token = "dummy-token-replace-me";

        // Vector 1: Neovim report
        let seq = format_osc7577_report(
            74877,
            1795543200,
            &[
                "nvim".to_string(),
                "-S".to_string(),
                "/home/user/.local/state/nvim/sessions/8f2c1d.vim".to_string(),
            ],
            None,
            token,
        )
        .unwrap();
        assert_eq!(
            seq,
            "\x1b]7577;pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b\x1b\\"
        );

        // Vector 2: Clear report
        let clear = format_osc7577_clear(74877, 1795543200, token).unwrap();
        assert_eq!(
            clear,
            "\x1b]7577;pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93\x1b\\"
        );

        // Vector 3: lazygit with cwd
        let lazygit = format_osc7577_report(
            74877,
            1795543200,
            &["lazygit".to_string()],
            Some(Path::new("/home/user/src/project")),
            token,
        )
        .unwrap();
        assert_eq!(
            lazygit,
            "\x1b]7577;pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1\x1b\\"
        );
    }

    #[test]
    fn osc7577_rejects_invalid_inputs_and_oversized_sequences() {
        let token = "dummy-token-replace-me";
        // Relative executable path
        assert!(
            format_osc7577_report(123, 1795543200, &["./harness".to_string()], None, token)
                .is_none()
        );
        // Leading dash in bare command name
        assert!(
            format_osc7577_report(123, 1795543200, &["-harness".to_string()], None, token)
                .is_none()
        );
        // Control char in argument
        assert!(format_osc7577_report(
            123,
            1795543200,
            &["harness".to_string(), "line1\nline2".to_string()],
            None,
            token
        )
        .is_none());
        // Relative cwd
        assert!(format_osc7577_report(
            123,
            1795543200,
            &["harness".to_string()],
            Some(Path::new("relative/dir")),
            token
        )
        .is_none());
        // Oversized (> 2048 bytes)
        assert!(format_osc7577_report(
            123,
            1795543200,
            &["harness".to_string(), "a".repeat(2000)],
            None,
            token
        )
        .is_none());
    }

    #[test]
    fn osc7501_formats_states_and_sanitizes_utf8_messages() {
        assert_eq!(
            format_osc7501(&OscStatus::Idle),
            "\x1b]7501;state=idle:app=harness\x1b\\"
        );
        assert_eq!(
            format_osc7501(&OscStatus::Working { msg: None }),
            "\x1b]7501;state=working:app=harness\x1b\\"
        );
        assert_eq!(
            format_osc7501(&OscStatus::Clear),
            "\x1b]7501;state=clear\x1b\\"
        );

        let blocked = format_osc7501(&OscStatus::Blocked {
            kind: BlockedKind::Permission,
            msg: Some("Approve\trm -rf\n/tmp".to_string()),
        });
        let expected_b64 = base64_encode(b"Approve rm -rf /tmp");
        assert_eq!(
            blocked,
            format!("\x1b]7501;state=blocked:kind=permission:app=harness:msg={expected_b64}\x1b\\")
        );

        // Long multi-byte UTF-8 message stays within byte limits and valid UTF-8
        let long_msg = "🚀".repeat(1000);
        let seq = format_osc7501(&OscStatus::Done {
            msg: Some(long_msg),
        });
        assert!(seq.len() <= OSC7501_MAX_SEQUENCE_BYTES);
        assert!(seq.starts_with("\x1b]7501;state=done:app=harness:msg="));
        assert!(seq.ends_with("\x1b\\"));
    }

    #[test]
    fn osc7501_reporter_deduplicates_and_clears() {
        let mut buf = Vec::new();
        let mut reporter = Osc7501Reporter::enabled();

        reporter.report(&mut buf, OscStatus::Idle);
        reporter.report(&mut buf, OscStatus::Idle);
        reporter.report(&mut buf, OscStatus::Working { msg: None });
        reporter.clear(&mut buf);

        let out = String::from_utf8(buf).unwrap();
        assert_eq!(
            out,
            "\x1b]7501;state=idle:app=harness\x1b\\\x1b]7501;state=working:app=harness\x1b\\\x1b]7501;state=clear\x1b\\"
        );
    }

    #[test]
    fn osc7577_reporter_deduplicates_clears_on_invalid_and_skips_without_token() {
        let vars: HashMap<&str, &str> = HashMap::new();
        let mut disabled = Osc7577Reporter::from_lookup(|k| vars.get(k).map(OsString::from), 42);
        let mut buf = Vec::new();
        disabled.report(&mut buf, &["harness".to_string()], None);
        disabled.clear(&mut buf);
        assert!(buf.is_empty());

        let mut reporter = Osc7577Reporter::with_token("dummy-token-replace-me".to_string(), 42);
        let argv = vec![
            "harness".to_string(),
            "--resume".to_string(),
            "s1".to_string(),
        ];
        let cwd = PathBuf::from("/tmp/work");

        reporter.report(&mut buf, &argv, Some(&cwd));
        let after_first = buf.len();
        assert!(after_first > 0);
        // Duplicate report is skipped
        reporter.report(&mut buf, &argv, Some(&cwd));
        assert_eq!(buf.len(), after_first);

        // Transitioning to an unreportable command clears the previous record
        reporter.report(&mut buf, &["harness".to_string(), "x".repeat(2500)], None);
        let out = String::from_utf8(buf).unwrap();
        assert!(out.contains(":clear=1:mac="));
    }
}
