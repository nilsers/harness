//! Rich MCP server inventory and human-readable list formatting shared by CLI and TUI.

use serde_json::Value;

use super::config::{ConfigSource, McpSkipReason, SkippedMcpServer};
use super::types::{McpHttpAuthKind, McpTransportInfo};

/// Connection/readiness state of a configured MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum McpServerStateKind {
    Up,
    NeedsSignIn,
    AwaitingTrust,
    Down,
}

impl McpServerStateKind {
    /// Short human-readable badge label for this state.
    pub fn label(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::NeedsSignIn => "needs sign-in",
            Self::AwaitingTrust => "awaiting trust",
            Self::Down => "down",
        }
    }
}

/// Summary of an advertised MCP tool.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct McpToolSummary {
    pub name: String,
    pub wire_name: String,
    pub description: String,
}

impl McpToolSummary {
    pub fn new(
        name: impl Into<String>,
        wire_name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            wire_name: wire_name.into(),
            description: description.into(),
        }
    }
}

/// Summary of an advertised MCP resource.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct McpResourceSummary {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub mime_type: String,
}

impl McpResourceSummary {
    pub fn new(
        uri: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
        mime_type: impl Into<String>,
    ) -> Self {
        Self {
            uri: uri.into(),
            name: name.into(),
            description: description.into(),
            mime_type: mime_type.into(),
        }
    }
}

/// Summary of an advertised MCP prompt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct McpPromptSummary {
    pub name: String,
    pub description: String,
    pub arguments: Vec<String>,
}

impl McpPromptSummary {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        arguments: Vec<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            arguments,
        }
    }
}

/// Complete, secret-redacted runtime snapshot of one configured MCP server.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct McpServerDetail {
    pub name: String,
    pub state: McpServerStateKind,
    pub status_detail: Option<String>,
    pub source: ConfigSource,
    pub transport: McpTransportInfo,
    pub timeout_secs: u64,
    pub requires_approval: bool,
    pub read_only: bool,
    pub protocol_version: Option<String>,
    pub tools: Vec<McpToolSummary>,
    pub resources: Vec<McpResourceSummary>,
    pub prompts: Vec<McpPromptSummary>,
    pub stderr_tail: Vec<String>,
}

impl McpServerDetail {
    /// Construct a server detail record with default optional fields.
    pub fn new(
        name: impl Into<String>,
        state: McpServerStateKind,
        source: ConfigSource,
        transport: McpTransportInfo,
    ) -> Self {
        Self {
            name: name.into(),
            state,
            status_detail: None,
            source,
            transport,
            timeout_secs: 30,
            requires_approval: false,
            read_only: false,
            protocol_version: None,
            tools: Vec::new(),
            resources: Vec::new(),
            prompts: Vec::new(),
            stderr_tail: Vec::new(),
        }
    }

    /// Format transport summary with secret-free command or URL.
    pub fn transport_label(&self) -> String {
        match &self.transport {
            McpTransportInfo::Stdio { command, args } => {
                if args.is_empty() {
                    format!("stdio ({command})")
                } else {
                    let full = format!("{command} {}", args.join(" "));
                    format!("stdio ({})", truncate_chars(&full, 48))
                }
            }
            McpTransportInfo::Http { url, auth } => {
                let auth_label = match auth {
                    McpHttpAuthKind::OAuth => "oauth",
                    McpHttpAuthKind::StaticHeader => "header",
                };
                format!("http ({auth_label} {})", truncate_chars(url, 56))
            }
        }
    }

    /// Policy flags configured on this server.
    pub fn flags(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.requires_approval {
            out.push("requires-approval");
        }
        if self.read_only {
            out.push("read-only");
        }
        out
    }
}

/// Full inventory of active and skipped MCP servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct McpInventory {
    pub servers: Vec<McpServerDetail>,
    pub skipped: Vec<SkippedMcpServer>,
    pub env_filter: Option<String>,
}

impl McpInventory {
    /// Empty inventory with no active or skipped servers.
    pub fn empty() -> Self {
        Self::default()
    }

    /// True when neither active nor skipped servers exist.
    pub fn is_empty(&self) -> bool {
        self.servers.is_empty() && self.skipped.is_empty()
    }

    pub fn count_by_state(&self, target: McpServerStateKind) -> usize {
        self.servers.iter().filter(|s| s.state == target).count()
    }

    pub fn total_tools(&self) -> usize {
        self.servers.iter().map(|s| s.tools.len()).sum()
    }

    pub fn total_resources(&self) -> usize {
        self.servers.iter().map(|s| s.resources.len()).sum()
    }

    pub fn total_prompts(&self) -> usize {
        self.servers.iter().map(|s| s.prompts.len()).sum()
    }

    pub fn find_server(&self, name: &str) -> Option<&McpServerDetail> {
        let needle = name.trim();
        self.servers.iter().find(|s| s.name == needle)
    }

    pub fn find_skipped(&self, name: &str) -> Option<&SkippedMcpServer> {
        let needle = name.trim();
        self.skipped.iter().find(|s| s.name == needle)
    }
}

/// Options controlling text output for `mcp list`.
#[derive(Debug, Clone, Copy, Default)]
pub struct McpListFormatOptions<'a> {
    /// Use `harness mcp ...` hints instead of `/mcp ...`.
    pub cli_mode: bool,
    /// Expand tools, resources, prompts, and diagnostics for every listed server.
    pub show_tools: bool,
    /// Optional server name filter; when set, shows full details for that server.
    pub server_filter: Option<&'a str>,
}

/// Format an `McpInventory` for CLI stdout or TUI transcript display.
pub fn format_mcp_inventory(inv: &McpInventory, opts: McpListFormatOptions<'_>) -> String {
    if inv.is_empty() {
        return "No MCP servers configured. Add entries to ~/.harness/mcp.json or .harness/mcp.json."
            .to_string();
    }

    let cmd_prefix = if opts.cli_mode { "harness mcp" } else { "/mcp" };

    if let Some(target) = opts.server_filter.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(detail) = inv.find_server(target) {
            return format_single_server_detail(detail, cmd_prefix);
        }
        if let Some(skipped) = inv.find_skipped(target) {
            return format_skipped_server_detail(skipped, inv.env_filter.as_deref());
        }
        let known: Vec<&str> = inv
            .servers
            .iter()
            .map(|s| s.name.as_str())
            .chain(inv.skipped.iter().map(|s| s.name.as_str()))
            .collect();
        return format!(
            "MCP server '{target}' not found. Configured servers: {}",
            known.join(", ")
        );
    }

    if opts.show_tools {
        return format_expanded_inventory(inv, cmd_prefix);
    }

    format_compact_inventory(inv, cmd_prefix)
}

fn format_summary_header(inv: &McpInventory) -> String {
    let mut state_parts = Vec::new();
    let up = inv.count_by_state(McpServerStateKind::Up);
    let sign_in = inv.count_by_state(McpServerStateKind::NeedsSignIn);
    let trust = inv.count_by_state(McpServerStateKind::AwaitingTrust);
    let down = inv.count_by_state(McpServerStateKind::Down);

    if up > 0 {
        state_parts.push(format!("{up} up"));
    }
    if sign_in > 0 {
        state_parts.push(format!("{sign_in} needs sign-in"));
    }
    if trust > 0 {
        state_parts.push(format!("{trust} awaiting trust"));
    }
    if down > 0 {
        state_parts.push(format!("{down} down"));
    }
    if !inv.skipped.is_empty() {
        state_parts.push(format!("{} skipped", inv.skipped.len()));
    }

    let mut cap_parts = Vec::new();
    let tools = inv.total_tools();
    let resources = inv.total_resources();
    let prompts = inv.total_prompts();
    if tools > 0 {
        cap_parts.push(plural(tools, "tool", "tools"));
    }
    if resources > 0 {
        cap_parts.push(plural(resources, "resource", "resources"));
    }
    if prompts > 0 {
        cap_parts.push(plural(prompts, "prompt", "prompts"));
    }

    let mut header = format!("MCP servers ({} active", inv.servers.len());
    if !state_parts.is_empty() {
        header.push_str(": ");
        header.push_str(&state_parts.join(", "));
    }
    if !cap_parts.is_empty() {
        header.push_str(" · ");
        header.push_str(&cap_parts.join(", "));
    }
    header.push(')');
    if let Some(ref filter) = inv.env_filter {
        header.push_str(&format!(" [HARNESS_MCP={filter}]"));
    }
    header
}

fn format_compact_inventory(inv: &McpInventory, cmd_prefix: &str) -> String {
    let mut lines = vec![format_summary_header(inv)];
    let name_width = inv
        .servers
        .iter()
        .map(|s| s.name.chars().count())
        .max()
        .unwrap_or(0)
        .clamp(8, 24);

    for s in &inv.servers {
        let mut meta = vec![s.transport_label(), s.source.as_str().to_string()];
        if s.state == McpServerStateKind::Up {
            meta.push(plural(s.tools.len(), "tool", "tools"));
            if !s.resources.is_empty() {
                meta.push(plural(s.resources.len(), "resource", "resources"));
            }
            if !s.prompts.is_empty() {
                meta.push(plural(s.prompts.len(), "prompt", "prompts"));
            }
            if let Some(ref proto) = s.protocol_version {
                meta.push(format!("proto {proto}"));
            }
        }
        for flag in s.flags() {
            meta.push(flag.to_string());
        }

        lines.push(format!(
            "  {:<width$}  [{}]  {}",
            s.name,
            s.state.label(),
            meta.join(" · "),
            width = name_width
        ));

        let indent = " ".repeat(name_width + 4);
        match s.state {
            McpServerStateKind::Up => {}
            McpServerStateKind::NeedsSignIn => {
                lines.push(format!("{indent}Action: {cmd_prefix} login {}", s.name));
            }
            McpServerStateKind::AwaitingTrust => {
                lines.push(format!("{indent}Action: {cmd_prefix} trust {}", s.name));
            }
            McpServerStateKind::Down => {
                let err = s
                    .status_detail
                    .as_deref()
                    .map(|e| truncate_chars(e, 100))
                    .unwrap_or_else(|| "unavailable".to_string());
                lines.push(format!("{indent}Error: {err}"));
            }
        }
    }

    append_skipped_lines(&mut lines, &inv.skipped);

    if !inv.servers.is_empty() {
        let detail_hint = if cmd_prefix == "harness mcp" {
            "harness mcp list <server> (or --tools)"
        } else {
            "/mcp list <server> (or `/mcp` for interactive browser)"
        };
        lines.push(format!("  Tip: use {detail_hint} to inspect tools & logs."));
    }
    lines.join("\n")
}

fn format_expanded_inventory(inv: &McpInventory, cmd_prefix: &str) -> String {
    let mut lines = vec![format_summary_header(inv)];
    for (idx, s) in inv.servers.iter().enumerate() {
        if idx > 0 {
            lines.push(String::new());
        }
        lines.extend(render_server_detail_lines(s, cmd_prefix, true));
    }
    append_skipped_lines(&mut lines, &inv.skipped);
    lines.join("\n")
}

fn format_single_server_detail(s: &McpServerDetail, cmd_prefix: &str) -> String {
    render_server_detail_lines(s, cmd_prefix, false).join("\n")
}

fn render_server_detail_lines(
    s: &McpServerDetail,
    cmd_prefix: &str,
    indented_header: bool,
) -> Vec<String> {
    let pad = if indented_header { "  " } else { "" };
    let inner = if indented_header { "    " } else { "  " };
    let mut lines = vec![format!("{pad}MCP server: {} [{}]", s.name, s.state.label())];

    let mut meta = vec![
        format!("Source: {}", s.source.as_str()),
        format!("Transport: {}", s.transport_label()),
        format!("Timeout: {}s", s.timeout_secs),
    ];
    if let Some(ref proto) = s.protocol_version {
        meta.push(format!("Protocol: {proto}"));
    }
    lines.push(format!("{inner}{}", meta.join(" · ")));

    let flags = s.flags();
    if !flags.is_empty() {
        lines.push(format!("{inner}Flags: {}", flags.join(", ")));
    }

    match s.state {
        McpServerStateKind::Up => {}
        McpServerStateKind::NeedsSignIn => {
            lines.push(format!("{inner}Action: {cmd_prefix} login {}", s.name));
        }
        McpServerStateKind::AwaitingTrust => {
            lines.push(format!("{inner}Action: {cmd_prefix} trust {}", s.name));
        }
        McpServerStateKind::Down => {
            if let Some(ref err) = s.status_detail {
                lines.push(format!("{inner}Error: {err}"));
            }
        }
    }

    if !s.tools.is_empty() {
        lines.push(format!("{inner}Tools ({}):", s.tools.len()));
        let max_name = s
            .tools
            .iter()
            .map(|t| t.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(32);
        for tool in &s.tools {
            let wire_note = if tool.wire_name != tool.name {
                format!(" ({})", tool.wire_name)
            } else {
                String::new()
            };
            let desc = if tool.description.trim().is_empty() {
                String::new()
            } else {
                format!(" — {}", truncate_chars(&tool.description, 72))
            };
            lines.push(format!(
                "{inner}  {:<width$}{wire_note}{desc}",
                tool.name,
                width = max_name
            ));
        }
    } else if s.state == McpServerStateKind::Up {
        lines.push(format!("{inner}Tools: none"));
    }

    if !s.resources.is_empty() {
        lines.push(format!("{inner}Resources ({}):", s.resources.len()));
        for res in &s.resources {
            let mime = if res.mime_type.is_empty() {
                String::new()
            } else {
                format!(" [{}]", res.mime_type)
            };
            let desc = if res.description.trim().is_empty() {
                String::new()
            } else {
                format!(" — {}", truncate_chars(&res.description, 60))
            };
            lines.push(format!("{inner}  {} ({}){mime}{desc}", res.name, res.uri));
        }
    }

    if !s.prompts.is_empty() {
        lines.push(format!("{inner}Prompts ({}):", s.prompts.len()));
        for p in &s.prompts {
            let args = if p.arguments.is_empty() {
                String::new()
            } else {
                format!(" (args: {})", p.arguments.join(", "))
            };
            let desc = if p.description.trim().is_empty() {
                String::new()
            } else {
                format!(" — {}", truncate_chars(&p.description, 60))
            };
            lines.push(format!("{inner}  {}{args}{desc}", p.name));
        }
    }

    if !s.stderr_tail.is_empty() {
        lines.push(format!("{inner}Recent stderr:"));
        for line in s.stderr_tail.iter().rev().take(5).rev() {
            lines.push(format!("{inner}  {line}"));
        }
    }

    lines
}

fn format_skipped_server_detail(skipped: &SkippedMcpServer, env_filter: Option<&str>) -> String {
    let reason = match skipped.reason {
        McpSkipReason::Disabled => "disabled in mcp.json".to_string(),
        McpSkipReason::EnvFiltered => match env_filter {
            Some(f) => format!("excluded by HARNESS_MCP={f}"),
            None => "excluded by HARNESS_MCP filter".to_string(),
        },
    };
    format!(
        "MCP server: {} [skipped]\n  Source: {} · Reason: {reason}",
        skipped.name,
        skipped.source.as_str()
    )
}

fn append_skipped_lines(lines: &mut Vec<String>, skipped: &[SkippedMcpServer]) {
    if skipped.is_empty() {
        return;
    }
    let items: Vec<String> = skipped
        .iter()
        .map(|s| {
            let reason = match s.reason {
                McpSkipReason::Disabled => "disabled",
                McpSkipReason::EnvFiltered => "filtered",
            };
            format!("{} ({reason}, {})", s.name, s.source.as_str())
        })
        .collect();
    lines.push(format!(
        "  Skipped ({}): {}",
        skipped.len(),
        items.join(", ")
    ));
}

pub(crate) fn prompt_argument_names(arguments: &[Value]) -> Vec<String> {
    arguments
        .iter()
        .filter_map(|a| a.get("name").and_then(Value::as_str))
        .map(String::from)
        .collect()
}

/// Truncate `s` to at most `max_chars` Unicode scalar values on a valid UTF-8
/// boundary, collapsing embedded whitespace/newlines to single spaces.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let trimmed: String = head.chars().take(max_chars - 1).collect();
        format!("{trimmed}…")
    } else {
        head
    }
}

fn plural(n: usize, singular: &str, plural_word: &str) -> String {
    if n == 1 {
        format!("{n} {singular}")
    } else {
        format!("{n} {plural_word}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_inventory() -> McpInventory {
        McpInventory {
            servers: vec![
                McpServerDetail {
                    name: "playwright".to_string(),
                    state: McpServerStateKind::Up,
                    status_detail: None,
                    source: ConfigSource::Global,
                    transport: McpTransportInfo::Stdio {
                        command: "npx".to_string(),
                        args: vec!["@playwright/mcp".to_string()],
                    },
                    timeout_secs: 30,
                    requires_approval: false,
                    read_only: true,
                    protocol_version: Some("2025-03-26".to_string()),
                    tools: vec![McpToolSummary {
                        name: "snap".to_string(),
                        wire_name: "mcp_playwright_snap".to_string(),
                        description: "Take\naccessibility  snapshot".to_string(),
                    }],
                    resources: vec![McpResourceSummary {
                        uri: "console://logs".to_string(),
                        name: "logs".to_string(),
                        description: "Browser logs".to_string(),
                        mime_type: "text/plain".to_string(),
                    }],
                    prompts: vec![McpPromptSummary {
                        name: "inspect".to_string(),
                        description: "Inspect page".to_string(),
                        arguments: vec!["url".to_string()],
                    }],
                    stderr_tail: Vec::new(),
                },
                McpServerDetail {
                    name: "remote".to_string(),
                    state: McpServerStateKind::NeedsSignIn,
                    status_detail: Some("OAuth required".to_string()),
                    source: ConfigSource::Project,
                    transport: McpTransportInfo::Http {
                        url: "https://mcp.example.com/mcp".to_string(),
                        auth: McpHttpAuthKind::OAuth,
                    },
                    timeout_secs: 45,
                    requires_approval: true,
                    read_only: false,
                    protocol_version: None,
                    tools: Vec::new(),
                    resources: Vec::new(),
                    prompts: Vec::new(),
                    stderr_tail: Vec::new(),
                },
            ],
            skipped: vec![SkippedMcpServer {
                name: "legacy".to_string(),
                source: ConfigSource::Global,
                reason: McpSkipReason::Disabled,
            }],
            env_filter: None,
        }
    }

    #[test]
    fn compact_and_expanded_formatting_include_summary_sources_and_skipped() {
        let inv = sample_inventory();
        let compact_cli = format_mcp_inventory(
            &inv,
            McpListFormatOptions {
                cli_mode: true,
                show_tools: false,
                server_filter: None,
            },
        );
        assert!(compact_cli.contains("MCP servers (2 active: 1 up, 1 needs sign-in, 1 skipped · 1 tool, 1 resource, 1 prompt)"));
        assert!(compact_cli.contains("playwright"));
        assert!(compact_cli.contains("[up]"));
        assert!(compact_cli.contains("proto 2025-03-26"));
        assert!(compact_cli.contains("Action: harness mcp login remote"));
        assert!(compact_cli.contains("Skipped (1): legacy (disabled, global)"));
        assert!(!compact_cli.contains("mcp_playwright_snap"));

        let detail_tui = format_mcp_inventory(
            &inv,
            McpListFormatOptions {
                cli_mode: false,
                show_tools: false,
                server_filter: Some("playwright"),
            },
        );
        assert!(detail_tui.contains("MCP server: playwright [up]"));
        assert!(detail_tui.contains("snap (mcp_playwright_snap) — Take accessibility snapshot"));
        assert!(detail_tui.contains("logs (console://logs) [text/plain]"));
        assert!(detail_tui.contains("inspect (args: url)"));

        let skipped_detail = format_mcp_inventory(
            &inv,
            McpListFormatOptions {
                cli_mode: false,
                show_tools: false,
                server_filter: Some("legacy"),
            },
        );
        assert!(skipped_detail.contains("MCP server: legacy [skipped]"));
        assert!(skipped_detail.contains("disabled in mcp.json"));

        let missing = format_mcp_inventory(
            &inv,
            McpListFormatOptions {
                cli_mode: true,
                show_tools: false,
                server_filter: Some("nope"),
            },
        );
        assert!(missing.contains("MCP server 'nope' not found"));
        assert!(missing.contains("playwright, remote, legacy"));
    }

    #[test]
    fn truncate_chars_cuts_on_valid_utf8_boundaries() {
        let s = "日本語テスト🚀✨\nsecond line";
        let truncated = truncate_chars(s, 8);
        assert!(truncated.ends_with('…'));
        assert_eq!(truncated.chars().count(), 8);
        assert_eq!(truncate_chars("abc", 10), "abc");
        assert_eq!(truncate_chars("abc", 0), "");
        assert_eq!(truncate_chars("abc", 1), "…");
        assert_eq!(truncate_chars("abc", 2), "a…");
    }
}
