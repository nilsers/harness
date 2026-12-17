use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconMode {
    #[default]
    Nerd,
    Unicode,
}

impl IconMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nerd => "nerd",
            Self::Unicode => "unicode",
        }
    }
}

impl fmt::Display for IconMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for IconMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "nerd" => Ok(Self::Nerd),
            "unicode" => Ok(Self::Unicode),
            other => Err(format!(
                "Invalid icon mode '{other}'. Expected one of: nerd, unicode."
            )),
        }
    }
}

const NERD_HEADINGS: [&str; 6] = ["󰲡 ", "󰲣 ", "󰲥 ", "󰲧 ", "󰲩 ", "󰲫 "];
const UNICODE_HEADINGS: [&str; 6] = ["◈ ", "◆ ", "◇ ", "▸ ", "▹ ", "· "];
const LIST_BULLETS: [&str; 4] = ["●", "○", "◆", "◇"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckboxKind {
    Unchecked,
    Checked,
    Todo,
    Cancelled,
    Important,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkIconKind {
    Web,
    Hyperlink,
    Image,
    Email,
    Wiki,
}

pub fn heading_icon(level: usize, mode: IconMode) -> &'static str {
    let idx = level.saturating_sub(1).min(5);
    match mode {
        IconMode::Nerd => NERD_HEADINGS[idx],
        IconMode::Unicode => UNICODE_HEADINGS[idx],
    }
}

pub fn bullet_icon(depth: usize) -> &'static str {
    LIST_BULLETS[depth % LIST_BULLETS.len()]
}

pub fn checkbox_icon(kind: CheckboxKind, mode: IconMode) -> &'static str {
    match (kind, mode) {
        (CheckboxKind::Unchecked, IconMode::Nerd) => "󰄱 ",
        (CheckboxKind::Unchecked, IconMode::Unicode) => "☐ ",
        (CheckboxKind::Checked, IconMode::Nerd) => "󰱒 ",
        (CheckboxKind::Checked, IconMode::Unicode) => "☑ ",
        (CheckboxKind::Todo, IconMode::Nerd) => "󰥔 ",
        (CheckboxKind::Todo, IconMode::Unicode) => "◷ ",
        (CheckboxKind::Cancelled, IconMode::Nerd) => "󰰱 ",
        (CheckboxKind::Cancelled, IconMode::Unicode) => "☒ ",
        (CheckboxKind::Important, IconMode::Nerd) => "󰀪 ",
        (CheckboxKind::Important, IconMode::Unicode) => "⚠ ",
    }
}

pub fn lang_icon(lang: &str, mode: IconMode) -> &'static str {
    if mode == IconMode::Unicode {
        return "";
    }
    match lang.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => " ",
        "python" | "py" | "python3" => " ",
        "bash" | "sh" | "zsh" | "shell" => " ",
        "js" | "jsx" | "javascript" => " ",
        "ts" | "tsx" | "typescript" => " ",
        "go" | "golang" => " ",
        "json" | "jsonc" => " ",
        "toml" | "yaml" | "yml" => " ",
        "md" | "markdown" => " ",
        "diff" | "patch" => " ",
        "html" | "htm" => " ",
        "css" | "scss" | "sass" => " ",
        "sql" => " ",
        "c" | "h" => " ",
        "cpp" | "cc" | "cxx" | "hpp" | "c++" => " ",
        "lua" => " ",
        _ => "󰅩 ",
    }
}

pub fn footnote_icon(mode: IconMode) -> &'static str {
    match mode {
        IconMode::Nerd => "󰯔 ",
        IconMode::Unicode => "¶ ",
    }
}

pub fn link_icon(kind: LinkIconKind, mode: IconMode) -> &'static str {
    match (kind, mode) {
        (LinkIconKind::Web, IconMode::Nerd) => "󰖟 ",
        (LinkIconKind::Web, IconMode::Unicode) => "↗ ",
        (LinkIconKind::Hyperlink, IconMode::Nerd) => "󰌹 ",
        (LinkIconKind::Hyperlink, IconMode::Unicode) => "↗ ",
        (LinkIconKind::Image, IconMode::Nerd) => "󰥶 ",
        (LinkIconKind::Image, IconMode::Unicode) => "▣ ",
        (LinkIconKind::Email, IconMode::Nerd) => "󰀓 ",
        (LinkIconKind::Email, IconMode::Unicode) => "✉ ",
        (LinkIconKind::Wiki, IconMode::Nerd) => "󱗖 ",
        (LinkIconKind::Wiki, IconMode::Unicode) => "",
    }
}
