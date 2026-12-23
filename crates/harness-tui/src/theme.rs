use ratatui::style::Color;

pub use harness_agent::theme::{detect_terminal_theme, resolve_auto_theme, Theme};

pub fn init_theme_detection() {
    harness_agent::theme::set_osc11_probe(probe_osc11_theme);
}

fn probe_osc11_theme() -> Option<Theme> {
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
    harness_agent::theme::probe_osc11_theme()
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

pub fn palette_for(theme: Theme) -> Palette {
    match theme {
        Theme::Ansi => Palette::ansi(),
        Theme::Dark => Palette::dark(),
        Theme::Light => Palette::light(),
    }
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
}
