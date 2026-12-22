#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub args: &'static str,
    pub description: &'static str,
    pub takes_args: bool,
}

pub const SLASH_COMMANDS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        name: "/plan",
        args: "[on|off|<task>]",
        description: "Enter/exit Plan Mode (read-only research)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/execute",
        args: "[notes]",
        description: "Exit Plan Mode and implement the plan",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/goal",
        args: "<objective>",
        description: "Run autonomous goal mode",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/model",
        args: "[name]",
        description: "Select or switch the active LLM model",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/context",
        args: "[<tokens>|auto]",
        description: "Inspect or override the active model's context window",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/effort",
        args: "[default|none|minimal|low|medium|high]",
        description: "Select or set reasoning effort level",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/resume",
        args: "[id]",
        description: "List and resume saved sessions",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/sessions",
        args: "",
        description: "Toggle recent sessions sidebar (Ctrl+S)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/new",
        args: "",
        description: "Start a new session (preserves prior session tasks)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/rename",
        args: "<title>",
        description: "Rename current session",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/clear",
        args: "",
        description: "Clear conversation history and delete current session tasks",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/compact",
        args: "",
        description: "Compact conversation history",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/copy",
        args: "[code|tool|all]",
        description: "Copy output or code block to clipboard",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/auto",
        args: "",
        description: "Toggle auto-approve (Ctrl+A)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/yolo",
        args: "[on|off]",
        description: "Enable or disable YOLO mode (no guardrails)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/jobs",
        args: "[list|log <id>|kill <id>]",
        description: "List, inspect logs, or kill background jobs",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/debug",
        args: "[on|off|status|<path>]",
        description: "Toggle verbose debug logging (~/.harness/logs/)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/stats",
        args: "",
        description: "Show message count and token usage",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/upgrade",
        args: "[--install]",
        description: "Check for newer versions (--install to auto-apply)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/mcp",
        args: "[list [<name>|--tools] | inspect|login|logout|trust|untrust|reconnect <name> | callback <url> | cancel]",
        description: "Browse MCP servers, inspect tools, sign in/out, or manage trust",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/help",
        args: "",
        description: "Show available commands",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/history",
        args: "[count]",
        description: "Show recent input history",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/skills",
        args: "[<name> [prompt]]",
        description: "Browse, inspect, or invoke user & project skills",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/vim",
        args: "[on|off]",
        description: "Toggle vim-style editing and navigation",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/icons",
        args: "[nerd|unicode]",
        description: "Inspect or switch Markdown icon set (nerd or unicode)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/theme",
        args: "[auto|ansi|dark|light]",
        description: "Inspect or switch color theme (auto, ansi, dark, or light)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/notify",
        args: "[bell|system|off]",
        description: "Set turn-completion notification mode",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/undo",
        args: "[turns]",
        description: "Restore files changed by the last N turns",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/diff",
        args: "[turns] [path]",
        description: "Show changes since the last checkpoint (or N turns ago)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/code",
        args: "[status|map|outline|show|search|def|refs|impls|check|index|auto on|off]",
        description: "Code intelligence: outlines, search, refs, index, auto-index",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/tasks",
        args: "[on|off|show|hide|clear|path]",
        description: "Inspect, toggle, clear, or locate session task tracking",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/image",
        args: "[paste|<path>|list|rm <n>|clear]",
        description: "Attach, inspect, or remove pending image attachments",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/paste",
        args: "",
        description: "Attach an image from the system clipboard (Ctrl+V)",
        takes_args: false,
    },
    SlashCommandSpec {
        name: "/mouse",
        args: "[on|off]",
        description: "Toggle mouse capture (off lets the terminal select/copy natively)",
        takes_args: true,
    },
    SlashCommandSpec {
        name: "/quit",
        args: "",
        description: "Quit harness",
        takes_args: false,
    },
];

pub fn matching_slash_commands(input: &str) -> Vec<&'static SlashCommandSpec> {
    if !input.starts_with('/') || input.contains(' ') || input.contains('\n') {
        return Vec::new();
    }
    let needle = input.to_ascii_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|spec| spec.name.starts_with(&needle))
        .collect()
}
