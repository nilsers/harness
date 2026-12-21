use ratatui::style::Color;

use crate::theme::Palette;

use super::icons::IconMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CalloutTone {
    Info,
    Hint,
    Success,
    Warn,
    Error,
    Quote,
}

impl CalloutTone {
    pub(super) fn color(self, palette: &Palette) -> Color {
        match self {
            Self::Info => palette.blue,
            Self::Hint => palette.cyan,
            Self::Success => palette.green,
            Self::Warn => palette.yellow,
            Self::Error => palette.red,
            Self::Quote => palette.magenta,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CalloutSpec {
    pub nerd_icon: &'static str,
    pub unicode_icon: &'static str,
    pub default_title: &'static str,
    pub tone: CalloutTone,
}

impl CalloutSpec {
    pub(super) fn icon(self, mode: IconMode) -> &'static str {
        match mode {
            IconMode::Nerd => self.nerd_icon,
            IconMode::Unicode => self.unicode_icon,
        }
    }
}

pub(super) fn parse_callout_header(content: &str) -> Option<(CalloutSpec, Option<&str>)> {
    let trimmed = content.trim_start();
    let after_open = trimmed.strip_prefix("[!")?;
    let close = after_open.find(']')?;
    let kind = after_open[..close].trim();
    let spec = lookup_callout(kind)?;

    let mut rest = &after_open[close + 1..];
    if let Some(stripped) = rest.strip_prefix('+').or_else(|| rest.strip_prefix('-')) {
        rest = stripped;
    }
    let custom_title = rest.trim();
    let title = if custom_title.is_empty() {
        None
    } else {
        Some(custom_title)
    };
    Some((spec, title))
}

fn lookup_callout(kind: &str) -> Option<CalloutSpec> {
    match kind.to_ascii_uppercase().as_str() {
        "NOTE" => Some(CalloutSpec {
            nerd_icon: "󰋽 ",
            unicode_icon: "ℹ ",
            default_title: "Note",
            tone: CalloutTone::Info,
        }),
        "TIP" => Some(CalloutSpec {
            nerd_icon: "󰌶 ",
            unicode_icon: "✦ ",
            default_title: "Tip",
            tone: CalloutTone::Success,
        }),
        "HINT" => Some(CalloutSpec {
            nerd_icon: "󰌶 ",
            unicode_icon: "✦ ",
            default_title: "Hint",
            tone: CalloutTone::Success,
        }),
        "IMPORTANT" => Some(CalloutSpec {
            nerd_icon: "󰅾 ",
            unicode_icon: "★ ",
            default_title: "Important",
            tone: CalloutTone::Hint,
        }),
        "WARNING" => Some(CalloutSpec {
            nerd_icon: "󰀪 ",
            unicode_icon: "⚠ ",
            default_title: "Warning",
            tone: CalloutTone::Warn,
        }),
        "ATTENTION" => Some(CalloutSpec {
            nerd_icon: "󰀪 ",
            unicode_icon: "⚠ ",
            default_title: "Attention",
            tone: CalloutTone::Warn,
        }),
        "CAUTION" => Some(CalloutSpec {
            nerd_icon: "󰳦 ",
            unicode_icon: "⊘ ",
            default_title: "Caution",
            tone: CalloutTone::Error,
        }),
        "INFO" => Some(CalloutSpec {
            nerd_icon: "󰋽 ",
            unicode_icon: "ℹ ",
            default_title: "Info",
            tone: CalloutTone::Info,
        }),
        "TODO" => Some(CalloutSpec {
            nerd_icon: "󰗡 ",
            unicode_icon: "☐ ",
            default_title: "Todo",
            tone: CalloutTone::Info,
        }),
        "ABSTRACT" => Some(CalloutSpec {
            nerd_icon: "󰨸 ",
            unicode_icon: "▤ ",
            default_title: "Abstract",
            tone: CalloutTone::Info,
        }),
        "SUMMARY" => Some(CalloutSpec {
            nerd_icon: "󰨸 ",
            unicode_icon: "▤ ",
            default_title: "Summary",
            tone: CalloutTone::Info,
        }),
        "TLDR" => Some(CalloutSpec {
            nerd_icon: "󰨸 ",
            unicode_icon: "▤ ",
            default_title: "Tldr",
            tone: CalloutTone::Info,
        }),
        "SUCCESS" => Some(CalloutSpec {
            nerd_icon: "󰄬 ",
            unicode_icon: "✓ ",
            default_title: "Success",
            tone: CalloutTone::Success,
        }),
        "CHECK" => Some(CalloutSpec {
            nerd_icon: "󰄬 ",
            unicode_icon: "✓ ",
            default_title: "Check",
            tone: CalloutTone::Success,
        }),
        "DONE" => Some(CalloutSpec {
            nerd_icon: "󰄬 ",
            unicode_icon: "✓ ",
            default_title: "Done",
            tone: CalloutTone::Success,
        }),
        "QUESTION" => Some(CalloutSpec {
            nerd_icon: "󰘥 ",
            unicode_icon: "? ",
            default_title: "Question",
            tone: CalloutTone::Warn,
        }),
        "HELP" => Some(CalloutSpec {
            nerd_icon: "󰘥 ",
            unicode_icon: "? ",
            default_title: "Help",
            tone: CalloutTone::Warn,
        }),
        "FAQ" => Some(CalloutSpec {
            nerd_icon: "󰘥 ",
            unicode_icon: "? ",
            default_title: "Faq",
            tone: CalloutTone::Warn,
        }),
        "FAILURE" => Some(CalloutSpec {
            nerd_icon: "󰅖 ",
            unicode_icon: "✗ ",
            default_title: "Failure",
            tone: CalloutTone::Error,
        }),
        "FAIL" => Some(CalloutSpec {
            nerd_icon: "󰅖 ",
            unicode_icon: "✗ ",
            default_title: "Fail",
            tone: CalloutTone::Error,
        }),
        "MISSING" => Some(CalloutSpec {
            nerd_icon: "󰅖 ",
            unicode_icon: "✗ ",
            default_title: "Missing",
            tone: CalloutTone::Error,
        }),
        "DANGER" => Some(CalloutSpec {
            nerd_icon: "󱐌 ",
            unicode_icon: "⚡ ",
            default_title: "Danger",
            tone: CalloutTone::Error,
        }),
        "ERROR" => Some(CalloutSpec {
            nerd_icon: "󱐌 ",
            unicode_icon: "⚡ ",
            default_title: "Error",
            tone: CalloutTone::Error,
        }),
        "BUG" => Some(CalloutSpec {
            nerd_icon: "󰨰 ",
            unicode_icon: "● ",
            default_title: "Bug",
            tone: CalloutTone::Error,
        }),
        "EXAMPLE" => Some(CalloutSpec {
            nerd_icon: "󰉹 ",
            unicode_icon: "▸ ",
            default_title: "Example",
            tone: CalloutTone::Hint,
        }),
        "QUOTE" => Some(CalloutSpec {
            nerd_icon: "󱆨 ",
            unicode_icon: "❝ ",
            default_title: "Quote",
            tone: CalloutTone::Quote,
        }),
        "CITE" => Some(CalloutSpec {
            nerd_icon: "󱆨 ",
            unicode_icon: "❝ ",
            default_title: "Cite",
            tone: CalloutTone::Quote,
        }),
        _ => None,
    }
}
