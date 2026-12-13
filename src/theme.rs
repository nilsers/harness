use clap::ValueEnum;
use ratatui::style::Color;
use std::fmt;
use std::str::FromStr;

/// TUI themes. All three use only the 16 standard ANSI colours (0–7 normal +
/// 8–15 bright). No true-color or 256-color escapes are ever emitted, so the
/// UI works in every terminal emulator without configuration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum Theme {
    /// The default — 16 standard ANSI colours.
    #[default]
    Ansi,
    /// Dark theme — bright 16-color ANSI palette tuned for dark terminals.
    Dark,
    /// Light theme — normal 16-color ANSI palette tuned for light terminals.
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

    /// Resolve a [`Theme`] into a [`Palette`].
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

/// Semantic color palette for every UI element.
/// The same palette is used by `ui.rs` and `markdown.rs`.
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
}

impl Palette {
    /// 16 standard ANSI foreground colours with subtle tinted backgrounds for user/tool bands.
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
        }
    }

    /// Dark theme — bright 16-color ANSI palette tuned for dark terminals.
    pub const fn dark() -> Self {
        Self {
            cyan: Color::LightCyan,
            green: Color::LightGreen,
            yellow: Color::LightYellow,
            red: Color::LightRed,
            magenta: Color::LightMagenta,
            blue: Color::LightBlue,
            user_bg: Color::DarkGray,
            tool_ok_bg: Color::Rgb(28, 44, 24),
            tool_err_bg: Color::Rgb(52, 26, 28),
        }
    }

    /// Light theme — normal 16-color ANSI palette tuned for light terminals.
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
        }
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::ansi()
    }
}
