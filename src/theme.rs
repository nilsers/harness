use clap::ValueEnum;
use ratatui::style::Color;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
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
            user_bg: Color::DarkGray,
            tool_ok_bg: Color::Rgb(28, 44, 24),
            tool_err_bg: Color::Rgb(52, 26, 28),
            code_bg: Color::Rgb(24, 27, 36),
            inline_code_bg: Color::Rgb(38, 43, 56),
            code_muted_fg: Color::Gray,
            heading_fg: [
                Color::Blue,
                Color::Cyan,
                Color::Green,
                Color::Yellow,
                Color::Magenta,
                Color::Cyan,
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
