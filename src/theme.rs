use clap::ValueEnum;
use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;

static CACHED_OSC11_THEME: OnceLock<Option<Theme>> = OnceLock::new();

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Ansi,
    Dark,
    Light,
}

impl Theme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ansi => "ansi",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub const fn palette(self) -> Palette {
        match self {
            Theme::Ansi => Palette::ansi(),
            Theme::Dark => Palette::dark(),
            Theme::Light => Palette::light(),
        }
    }
}

impl fmt::Display for Theme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Theme {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ansi" => Ok(Self::Ansi),
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            other => Err(format!(
                "Invalid theme '{other}'. Expected one of: ansi, dark, light."
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub cyan: Color,
    pub green: Color,
    pub yellow: Color,
    pub red: Color,
    pub magenta: Color,
    pub blue: Color,
    pub user_bg: Color,
    pub tool_ok_bg: Color,
    pub tool_err_bg: Color,
    pub code_bg: Color,
    pub inline_code_bg: Color,
    pub code_muted_fg: Color,
    pub heading_fg: [Color; 6],
    pub heading_bg: [Color; 6],
}

impl Palette {
    pub const fn ansi() -> Self {
        Self {
            cyan: Color::Cyan,
            green: Color::Green,
            yellow: Color::Yellow,
            red: Color::Red,
            magenta: Color::Magenta,
            blue: Color::Blue,
            user_bg: Color::Reset,
            tool_ok_bg: Color::Reset,
            tool_err_bg: Color::Reset,
            code_bg: Color::Reset,
            inline_code_bg: Color::Reset,
            code_muted_fg: Color::DarkGray,
            heading_fg: [
                Color::Blue,
                Color::Cyan,
                Color::Green,
                Color::Yellow,
                Color::Magenta,
                Color::Cyan,
            ],
            heading_bg: [
                Color::Reset,
                Color::Reset,
                Color::Reset,
                Color::Reset,
                Color::Reset,
                Color::Reset,
            ],
        }
    }

    pub const fn dark() -> Self {
        Self {
            cyan: Color::LightCyan,
            green: Color::LightGreen,
            yellow: Color::LightYellow,
            red: Color::LightRed,
            magenta: Color::LightMagenta,
            blue: Color::LightBlue,
            user_bg: Color::Rgb(40, 44, 56),
            tool_ok_bg: Color::Rgb(28, 44, 24),
            tool_err_bg: Color::Rgb(52, 26, 28),
            code_bg: Color::Rgb(24, 27, 36),
            inline_code_bg: Color::Rgb(38, 43, 56),
            code_muted_fg: Color::Gray,
            heading_fg: [
                Color::LightBlue,
                Color::LightCyan,
                Color::LightGreen,
                Color::LightYellow,
                Color::LightMagenta,
                Color::LightCyan,
            ],
            heading_bg: [
                Color::Rgb(32, 42, 68),
                Color::Rgb(24, 48, 56),
                Color::Rgb(26, 48, 36),
                Color::Rgb(52, 44, 24),
                Color::Rgb(48, 30, 54),
                Color::Rgb(36, 38, 46),
            ],
        }
    }

    pub const fn light() -> Self {
        Self {
            cyan: Color::Cyan,
            green: Color::Green,
            yellow: Color::Yellow,
            red: Color::Red,
            magenta: Color::Magenta,
            blue: Color::Blue,
            user_bg: Color::Gray,
            tool_ok_bg: Color::Rgb(226, 242, 224),
            tool_err_bg: Color::Rgb(248, 226, 226),
            code_bg: Color::Rgb(236, 239, 244),
            inline_code_bg: Color::Rgb(224, 229, 238),
            code_muted_fg: Color::DarkGray,
            heading_fg: [
                Color::Blue,
                Color::Cyan,
                Color::Green,
                Color::Yellow,
                Color::Magenta,
                Color::Cyan,
            ],
            heading_bg: [
                Color::Rgb(222, 233, 252),
                Color::Rgb(220, 242, 246),
                Color::Rgb(224, 244, 228),
                Color::Rgb(250, 240, 214),
                Color::Rgb(244, 226, 248),
                Color::Rgb(234, 236, 242),
            ],
        }
    }

    pub fn is_band_bg(&self, color: Color) -> bool {
        if color == Color::Reset {
            return false;
        }
        color == self.user_bg
            || color == self.tool_ok_bg
            || color == self.tool_err_bg
            || color == self.code_bg
            || self.heading_bg.contains(&color)
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::ansi()
    }
}

/// Detect whether the controlling terminal uses a dark or light background.
///
/// Queries the terminal via OSC 11 (cached for the process lifetime), falls back
/// to `COLORFGBG`, and defaults to [`Theme::Dark`] when background luminance
/// cannot be determined. Call only before the TUI event loop starts reading stdin.
pub fn detect_terminal_theme() -> Theme {
    if let Some(theme) = *CACHED_OSC11_THEME.get_or_init(probe_osc11_theme) {
        return theme;
    }
    detect_theme_from_env().unwrap_or(Theme::Dark)
}

/// Resolve the auto-detected theme without probing `/dev/tty`.
///
/// Safe to invoke while the TUI event stream owns stdin; reuses the startup
/// OSC 11 result when available, then falls back to `COLORFGBG` or [`Theme::Dark`].
pub fn resolve_auto_theme() -> Theme {
    if let Some(theme) = CACHED_OSC11_THEME.get().copied().flatten() {
        return theme;
    }
    detect_theme_from_env().unwrap_or(Theme::Dark)
}

fn detect_theme_from_env() -> Option<Theme> {
    let raw = std::env::var("COLORFGBG").ok()?;
    parse_colorfgbg(&raw)
}

fn should_skip_osc11_for_env(term: Option<&str>, in_gnu_screen: bool) -> bool {
    if in_gnu_screen {
        return true;
    }
    match term.map(str::trim) {
        None | Some("") => true,
        Some(t) => t.eq_ignore_ascii_case("dumb"),
    }
}

#[cfg(unix)]
const fn unix_o_nonblock() -> Option<i32> {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        Some(0x0004)
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "riscv32",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "loongarch64"
        )
    ))]
    {
        Some(0x0800)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd",
        all(
            any(target_os = "linux", target_os = "android"),
            any(
                target_arch = "x86",
                target_arch = "x86_64",
                target_arch = "arm",
                target_arch = "aarch64",
                target_arch = "riscv32",
                target_arch = "riscv64",
                target_arch = "s390x",
                target_arch = "powerpc",
                target_arch = "powerpc64",
                target_arch = "loongarch64"
            )
        )
    )))]
    {
        None
    }
}

#[cfg(unix)]
fn probe_osc11_theme() -> Option<Theme> {
    use std::fs::OpenOptions;
    use std::io::{self, IsTerminal, Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return None;
    }
    if should_skip_osc11_for_env(
        std::env::var("TERM").ok().as_deref(),
        std::env::var_os("STY").is_some(),
    ) {
        return None;
    }

    let nonblock = unix_o_nonblock()?;
    let mut tty = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nonblock)
        .open("/dev/tty")
        .ok()?;

    let was_raw = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
    if !was_raw && crossterm::terminal::enable_raw_mode().is_err() {
        return None;
    }
    struct RawModeGuard {
        restore: bool,
    }
    impl Drop for RawModeGuard {
        fn drop(&mut self) {
            if self.restore {
                let _ = crossterm::terminal::disable_raw_mode();
            }
        }
    }
    let _raw_guard = RawModeGuard { restore: !was_raw };

    // Send OSC 11 background query followed by DA1 (`ESC [ c`) as a fast
    // completion sentinel so terminals that ignore OSC 11 return immediately.
    if tty.write_all(b"\x1b]11;?\x07\x1b[c").is_err() || tty.flush().is_err() {
        return None;
    }

    let start = Instant::now();
    let total_timeout = Duration::from_millis(80);
    let post_osc_drain = Duration::from_millis(15);
    let mut buf = Vec::with_capacity(128);
    let mut chunk = [0u8; 128];
    let mut osc_complete_at: Option<Instant> = None;

    while buf.len() < 512 && start.elapsed() < total_timeout {
        match tty.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if osc_complete_at.is_none() && parse_osc11_response(&buf).is_some() {
                    osc_complete_at = Some(Instant::now());
                }
                if contains_da1_response(&buf) {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if let Some(done_at) = osc_complete_at {
                    if done_at.elapsed() >= post_osc_drain {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    parse_osc11_response(&buf)
}

#[cfg(not(unix))]
fn probe_osc11_theme() -> Option<Theme> {
    None
}

fn theme_from_rgb_luma(r: f64, g: f64, b: f64) -> Theme {
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if luma >= 0.5 {
        Theme::Light
    } else {
        Theme::Dark
    }
}

fn parse_osc11_response(buf: &[u8]) -> Option<Theme> {
    let mut i = 0;
    while i < buf.len() {
        let prefix_len = if buf[i..].starts_with(b"\x1b]11;") {
            5
        } else if buf[i..].starts_with(b"\x9d11;") {
            4
        } else {
            i += 1;
            continue;
        };

        let payload_start = i + prefix_len;
        let mut j = payload_start;
        let mut payload_end = None;
        while j < buf.len() {
            match buf[j] {
                0x07 | 0x9c => {
                    payload_end = Some(j);
                    break;
                }
                0x1b => {
                    if j + 1 < buf.len() && buf[j + 1] == b'\\' {
                        payload_end = Some(j);
                    }
                    break;
                }
                _ => j += 1,
            }
        }

        if let Some(end) = payload_end {
            if let Some((r, g, b)) = parse_xcolor_rgb(&buf[payload_start..end]) {
                return Some(theme_from_rgb_luma(r, g, b));
            }
        }
        i = payload_start;
    }
    None
}

fn parse_xcolor_rgb(raw: &[u8]) -> Option<(f64, f64, f64)> {
    let trimmed = trim_ascii_bytes(raw);
    if trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case(b"rgb:") {
        let mut parts = trimmed[4..].split(|&b| b == b'/');
        let r = parse_xcolor_component(parts.next()?)?;
        let g = parse_xcolor_component(parts.next()?)?;
        let b = parse_xcolor_component(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        return Some((r, g, b));
    }
    if trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case(b"rgba:") {
        let mut parts = trimmed[5..].split(|&b| b == b'/');
        let r = parse_xcolor_component(parts.next()?)?;
        let g = parse_xcolor_component(parts.next()?)?;
        let b = parse_xcolor_component(parts.next()?)?;
        if let Some(alpha) = parts.next() {
            parse_xcolor_component(alpha)?;
        }
        if parts.next().is_some() {
            return None;
        }
        return Some((r, g, b));
    }
    if let Some(hex) = trimmed.strip_prefix(b"#") {
        if hex.len() == 6 || hex.len() == 12 {
            let step = hex.len() / 3;
            let r = parse_xcolor_component(&hex[..step])?;
            let g = parse_xcolor_component(&hex[step..step * 2])?;
            let b = parse_xcolor_component(&hex[step * 2..])?;
            return Some((r, g, b));
        }
    }
    None
}

fn trim_ascii_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn parse_xcolor_component(hex: &[u8]) -> Option<f64> {
    if hex.is_empty() || hex.len() > 4 {
        return None;
    }
    let mut val: u32 = 0;
    for &b in hex {
        let digit = match b {
            b'0'..=b'9' => u32::from(b - b'0'),
            b'a'..=b'f' => u32::from(b - b'a' + 10),
            b'A'..=b'F' => u32::from(b - b'A' + 10),
            _ => return None,
        };
        val = (val << 4) | digit;
    }
    let max = (1u32 << (4 * hex.len())) - 1;
    Some(f64::from(val) / f64::from(max))
}

fn contains_da1_response(buf: &[u8]) -> bool {
    let mut i = 0;
    while i < buf.len() {
        let mut j = if buf[i] == 0x1b && i + 1 < buf.len() && buf[i + 1] == b'[' {
            i + 2
        } else if buf[i] == 0x9b {
            i + 1
        } else {
            i += 1;
            continue;
        };
        if j < buf.len() && matches!(buf[j], b'?' | b'>') {
            j += 1;
        }
        let mut has_digit = false;
        while j < buf.len() {
            match buf[j] {
                b'0'..=b'9' => {
                    has_digit = true;
                    j += 1;
                }
                b';' => j += 1,
                b'c' if has_digit => return true,
                _ => break,
            }
        }
        i += 1;
    }
    false
}

fn parse_colorfgbg(raw: &str) -> Option<Theme> {
    let (_, bg_part) = raw.trim().rsplit_once(';')?;
    let bg: u8 = bg_part.trim().parse().ok()?;
    match bg {
        0..=6 | 8 => Some(Theme::Dark),
        7 | 9..=15 => Some(Theme::Light),
        16..=231 => {
            let idx = bg - 16;
            let r = f64::from(idx / 36) / 5.0;
            let g = f64::from((idx / 6) % 6) / 5.0;
            let b = f64::from(idx % 6) / 5.0;
            Some(theme_from_rgb_luma(r, g, b))
        }
        232..=255 => {
            let level = f64::from(bg - 232) / 23.0;
            Some(if level >= 0.5 {
                Theme::Light
            } else {
                Theme::Dark
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_band_bg_rejects_reset_and_matches_tinted_bands() {
        for palette in [Palette::ansi(), Palette::dark(), Palette::light()] {
            assert!(!palette.is_band_bg(Color::Reset));
        }
        for palette in [Palette::dark(), Palette::light()] {
            assert!(palette.is_band_bg(palette.user_bg));
            assert!(palette.is_band_bg(palette.tool_ok_bg));
            assert!(palette.is_band_bg(palette.tool_err_bg));
            assert!(palette.is_band_bg(palette.code_bg));
            for bg in palette.heading_bg {
                assert_ne!(bg, Color::Reset);
                assert!(palette.is_band_bg(bg));
            }
        }
    }

    #[test]
    fn parses_osc11_dark_and_light_responses() {
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\"),
            Some(Theme::Dark)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:fdfd/f6f6/e3e3\x07"),
            Some(Theme::Light)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:ff/ff/ff\x1b\\"),
            Some(Theme::Light)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:00/00/00\x07"),
            Some(Theme::Dark)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:f/f/f\x07"),
            Some(Theme::Light)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:111/222/333\x1b\\"),
            Some(Theme::Dark)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgba:ffff/ffff/ffff/ffff\x07"),
            Some(Theme::Light)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;RGB:1E1E/1E1E/2E2E\x1b\\"),
            Some(Theme::Dark)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;#ffffff\x07"),
            Some(Theme::Light)
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;#1e1e2e\x1b\\"),
            Some(Theme::Dark)
        );
        assert_eq!(
            parse_osc11_response(b"\x9d11;rgb:ffff/ffff/ffff\x9c"),
            Some(Theme::Light)
        );
    }

    #[test]
    fn handles_osc11_noise_split_chunks_and_malformed_bytes() {
        assert_eq!(
            parse_osc11_response(b"\xff\xfejunk\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\\x1b[?62;22c"),
            Some(Theme::Dark)
        );
        // Unterminated OSC 11 response must wait for more bytes rather than misparsing.
        assert_eq!(parse_osc11_response(b"\x1b]11;rgb:ffff/ffff/ffff"), None);
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:ffff/ffff/ffff\x1b"),
            None
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:zzzz/0000/0000\x07"),
            None
        );
        assert_eq!(
            parse_osc11_response(b"\x1b]11;rgb:00000/0000/0000\x07"),
            None
        );
        assert_eq!(parse_osc11_response(b"\x1b]11;rgb:0000/0000\x07"), None);
        assert_eq!(parse_osc11_response(b"\x1b[?62;22c"), None);
    }

    #[test]
    fn detects_da1_completion_sentinel() {
        assert!(contains_da1_response(b"\x1b[?62;22c"));
        assert!(contains_da1_response(b"\x1b[?1;2c"));
        assert!(contains_da1_response(b"\x1b[6c"));
        assert!(contains_da1_response(
            b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\\x1b[?62;22c"
        ));
        assert!(!contains_da1_response(b"\x1b[?62;22"));
        assert!(!contains_da1_response(b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\"));
    }

    #[test]
    fn parses_colorfgbg_variants() {
        assert_eq!(parse_colorfgbg("15;0"), Some(Theme::Dark));
        assert_eq!(parse_colorfgbg("7;0"), Some(Theme::Dark));
        assert_eq!(parse_colorfgbg("15;8"), Some(Theme::Dark));
        assert_eq!(parse_colorfgbg("0;15"), Some(Theme::Light));
        assert_eq!(parse_colorfgbg("0;default;15"), Some(Theme::Light));
        assert_eq!(parse_colorfgbg("0;7"), Some(Theme::Light));
        assert_eq!(parse_colorfgbg("0;255"), Some(Theme::Light));
        assert_eq!(parse_colorfgbg("15;234"), Some(Theme::Dark));
        assert_eq!(parse_colorfgbg("0;231"), Some(Theme::Light));
        assert_eq!(parse_colorfgbg("15;16"), Some(Theme::Dark));
        assert_eq!(parse_colorfgbg("15;default"), None);
        assert_eq!(parse_colorfgbg("15"), None);
        assert_eq!(parse_colorfgbg(""), None);
    }

    #[test]
    fn skips_osc11_for_dumb_or_gnu_screen() {
        assert!(should_skip_osc11_for_env(None, false));
        assert!(should_skip_osc11_for_env(Some(""), false));
        assert!(should_skip_osc11_for_env(Some("dumb"), false));
        assert!(should_skip_osc11_for_env(Some("DUMB"), false));
        assert!(should_skip_osc11_for_env(Some("screen-256color"), true));
        assert!(!should_skip_osc11_for_env(Some("xterm-256color"), false));
        assert!(!should_skip_osc11_for_env(Some("tmux-256color"), false));
    }
}
