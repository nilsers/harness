use anyhow::{anyhow, Context, Result};
use std::io::Write;
use std::process::{Command, Stdio};

use crate::session::TranscriptItem;
use crate::tool::ToolKind;

use super::state::App;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyTarget {
    LastAssistant,
    LastCodeBlock,
    LastTool,
    All,
}

impl App {
    pub fn copy_text_with_label(&mut self, label: &'static str, text: String) {
        if text.is_empty() {
            self.transcript
                .push(TranscriptItem::System("Nothing to copy yet.".to_string()));
            self.scroll_to_bottom();
            return;
        }
        match copy_to_clipboard(&text) {
            Ok(()) => {
                let chars = text.chars().count();
                self.transcript.push(TranscriptItem::System(format!(
                    "Copied {label} ({chars} chars) to clipboard."
                )));
            }
            Err(err) => {
                self.transcript.push(TranscriptItem::Error(format!(
                    "Clipboard copy failed: {err:#}"
                )));
            }
        }
        self.scroll_to_bottom();
    }

    pub fn copy_output(&mut self, target: CopyTarget) {
        match self.extract_copy_text(target) {
            Some((label, text)) => self.copy_text_with_label(label, text),
            None => {
                self.transcript
                    .push(TranscriptItem::System("Nothing to copy yet.".to_string()));
                self.scroll_to_bottom();
            }
        }
    }

    pub fn extract_copy_text(&self, target: CopyTarget) -> Option<(&'static str, String)> {
        match target {
            CopyTarget::LastAssistant => {
                if !self.streaming_content.trim().is_empty() {
                    return Some(("streaming response", self.streaming_content.clone()));
                }
                if let Some(text) = self.transcript.iter().rev().find_map(|item| match item {
                    TranscriptItem::Assistant(t) if !t.trim().is_empty() => Some(t.clone()),
                    _ => None,
                }) {
                    return Some(("last assistant response", text));
                }
                self.extract_copy_text(CopyTarget::LastTool)
            }
            CopyTarget::LastCodeBlock => {
                if let Some(code) = extract_last_code_block(&self.streaming_content) {
                    return Some(("last code block", code));
                }
                self.transcript.iter().rev().find_map(|item| match item {
                    TranscriptItem::Assistant(t) => {
                        extract_last_code_block(t).map(|code| ("last code block", code))
                    }
                    _ => None,
                })
            }
            CopyTarget::LastTool => self.transcript.iter().rev().find_map(|item| match item {
                TranscriptItem::ToolResult { output, .. } => {
                    let mut combined = String::new();
                    if !output.stdout.is_empty() {
                        combined.push_str(&output.stdout);
                    }
                    if !output.stderr.is_empty() {
                        if !combined.is_empty() && !combined.ends_with('\n') {
                            combined.push('\n');
                        }
                        combined.push_str(&output.stderr);
                    }
                    if combined.is_empty() {
                        None
                    } else {
                        Some(("last tool output", combined))
                    }
                }
                _ => None,
            }),
            CopyTarget::All => {
                let mut out = String::new();
                for item in &self.transcript {
                    match item {
                        TranscriptItem::User(t) => out.push_str(&format!("You:\n{t}\n\n")),
                        TranscriptItem::Assistant(t) => {
                            out.push_str(&format!("Assistant:\n{t}\n\n"))
                        }
                        TranscriptItem::ToolResult {
                            kind,
                            command,
                            output,
                            ..
                        } => {
                            let lang = match kind {
                                ToolKind::Bash => "bash",
                                ToolKind::ExecuteCode => "python",
                            };
                            out.push_str(&format!(
                                "{}:\n```{lang}\n{command}\n```\n{}\n",
                                kind.name(),
                                output.format_for_llm()
                            ));
                        }
                        TranscriptItem::ToolDeclined { kind, command } => {
                            out.push_str(&format!("{} (declined):\n{command}\n\n", kind.name()));
                        }
                        TranscriptItem::ToolBlocked {
                            kind,
                            command,
                            reason,
                        } => {
                            out.push_str(&format!(
                                "{} (blocked in Plan Mode):\n{command}\nReason: {reason}\n\n",
                                kind.name()
                            ));
                        }
                        TranscriptItem::Error(e) => out.push_str(&format!("Error:\n{e}\n\n")),
                        TranscriptItem::System(_)
                        | TranscriptItem::Reasoning { .. }
                        | TranscriptItem::Compacted { .. } => {}
                    }
                }
                if !self.streaming_content.trim().is_empty() {
                    out.push_str(&format!("Assistant:\n{}\n", self.streaming_content));
                }
                let trimmed = out.trim_end().to_string();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(("full transcript", trimmed))
                }
            }
        }
    }
}

fn copy_to_clipboard(text: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];

    #[cfg(not(target_os = "macos"))]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];

    let mut last_err = None;
    for (bin, args) in candidates {
        match Command::new(bin)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    stdin
                        .write_all(text.as_bytes())
                        .with_context(|| format!("Failed writing to {bin} stdin"))?;
                }
                let status = child
                    .wait()
                    .with_context(|| format!("Failed waiting for {bin}"))?;
                if status.success() {
                    return Ok(());
                }
                last_err = Some(anyhow!("{bin} exited with {status}"));
            }
            Err(err) => {
                last_err = Some(anyhow!("Failed to launch {bin}: {err}"));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow!("No clipboard utility available")))
}

/// Extracts the content of the last fenced code block (` ```...``` `) from markdown text.
fn extract_last_code_block(markdown: &str) -> Option<String> {
    let mut in_block = false;
    let mut current: Vec<&str> = Vec::new();
    let mut last_block: Option<String> = None;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_block {
                let code = current.join("\n");
                if !code.trim().is_empty() {
                    last_block = Some(code);
                }
                current.clear();
                in_block = false;
            } else {
                in_block = true;
            }
        } else if in_block {
            current.push(line);
        }
    }

    if in_block && !current.is_empty() {
        let code = current.join("\n");
        if !code.trim().is_empty() {
            last_block = Some(code);
        }
    }

    last_block
}
