use anyhow::{anyhow, Context, Result};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use harness_agent::session::TranscriptItem;
use harness_agent::tool::{ToolKind, ToolRoute};

use crate::state::{ToastLevel, UiState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPasteItem {
    FilePaths(Vec<PathBuf>),
    Image { bytes: Vec<u8>, label: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyTarget {
    LastAssistant,
    LastCodeBlock,
    LastTool,
    All,
}

impl UiState {
    pub fn copy_text_with_label(&mut self, label: &'static str, text: String) {
        if text.is_empty() {
            self.show_toast("Nothing to copy yet.", ToastLevel::Warning);
            return;
        }
        match copy_to_clipboard(&text) {
            Ok(()) => {
                let chars = text.chars().count();
                self.show_toast(
                    format!("Copied {label} ({chars} chars)"),
                    ToastLevel::Success,
                );
            }
            Err(err) => {
                self.push_transcript(TranscriptItem::Error(format!(
                    "Clipboard copy failed: {err:#}"
                )));
                self.scroll_to_bottom();
            }
        }
    }

    pub fn copy_output(&mut self, target: CopyTarget) {
        match self.extract_copy_text(target) {
            Some((label, text)) => self.copy_text_with_label(label, text),
            None => {
                self.show_toast("Nothing to copy yet.", ToastLevel::Warning);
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
                        TranscriptItem::UserWithImages { text, images } => {
                            out.push_str("You:\n");
                            if !text.trim().is_empty() {
                                out.push_str(text);
                                out.push('\n');
                            }
                            for img in images {
                                out.push_str(&format!("[image: {}]\n", img.format_badge()));
                            }
                            out.push('\n');
                        }
                        TranscriptItem::Assistant(t) => {
                            out.push_str(&format!("Assistant:\n{t}\n\n"))
                        }
                        TranscriptItem::ToolResult {
                            kind,
                            command,
                            output,
                            images,
                            ..
                        } => {
                            let lang = match kind {
                                ToolRoute::Builtin(ToolKind::Bash) => "bash",
                                ToolRoute::Builtin(ToolKind::ExecuteCode) => "python",
                                ToolRoute::Builtin(ToolKind::ToolSearch) => "text",
                                ToolRoute::Builtin(ToolKind::Skill | ToolKind::Tasks)
                                | ToolRoute::Mcp { .. } => "json",
                            };
                            out.push_str(&format!(
                                "{}:\n```{lang}\n{command}\n```\n{}\n",
                                kind.display_name(),
                                output.format_for_llm()
                            ));
                            for img in images {
                                out.push_str(&format!("[image: {}]\n", img.format_badge()));
                            }
                        }
                        TranscriptItem::ToolDeclined { kind, command } => {
                            out.push_str(&format!(
                                "{} (declined):\n{command}\n\n",
                                kind.display_name()
                            ));
                        }
                        TranscriptItem::ToolBlocked {
                            kind,
                            command,
                            reason,
                        } => {
                            out.push_str(&format!(
                                "{} (blocked in Plan Mode):\n{command}\nReason: {reason}\n\n",
                                kind.display_name()
                            ));
                        }
                        TranscriptItem::ToolBlockedByHook { tool_name, reason } => {
                            out.push_str(&format!(
                                "{tool_name} (blocked by hook):\nReason: {reason}\n\n"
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
    let stdout = std::io::stdout();
    let prefer_osc52 = harness_agent::browser::is_remote_terminal_session();
    if stdout.is_terminal() {
        let mut handle = stdout.lock();
        return copy_to_clipboard_with_osc52(
            text,
            prefer_osc52,
            Some(&mut handle),
            run_local_clipboard,
        );
    }
    copy_to_clipboard_with_osc52::<std::io::Sink>(text, prefer_osc52, None, run_local_clipboard)
}

pub(crate) fn copy_to_clipboard_with_osc52<W: Write>(
    text: &str,
    prefer_osc52: bool,
    osc52_writer: Option<&mut W>,
    run_local: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    if prefer_osc52 {
        if let Some(writer) = osc52_writer {
            if harness_agent::osc::write_osc52(writer, text).is_ok() {
                return Ok(());
            }
        }
        return run_local(text);
    }

    match run_local(text) {
        Ok(()) => Ok(()),
        Err(local_err) => {
            if let Some(writer) = osc52_writer {
                if harness_agent::osc::write_osc52(writer, text).is_ok() {
                    return Ok(());
                }
            }
            Err(local_err)
        }
    }
}

fn run_local_clipboard(text: &str) -> Result<()> {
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
            .stderr(Stdio::null())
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

pub fn read_clipboard_image_or_files() -> Result<Option<ClipboardPasteItem>> {
    #[cfg(target_os = "macos")]
    {
        read_macos_clipboard_image_or_files()
    }
    #[cfg(not(target_os = "macos"))]
    {
        read_linux_clipboard_image()
    }
}

#[cfg(target_os = "macos")]
fn read_macos_clipboard_image_or_files() -> Result<Option<ClipboardPasteItem>> {
    let tmp = std::env::temp_dir().join(format!(
        "harness-clip-{}-{}.png",
        std::process::id(),
        harness_agent::session::unix_now()
    ));
    let tmp_str = tmp.to_string_lossy().into_owned();
    let script = r#"
function run(argv) {
  ObjC.import("AppKit");
  const outPath = argv[0];
  const pb = $.NSPasteboard.generalPasteboard;
  const classes = $.NSArray.arrayWithObject($.NSURL);
  const opts = $.NSDictionary.dictionaryWithObjectForKey(true, $.NSPasteboardURLReadingFileURLsOnlyKey);
  const urls = pb.readObjectsForClassesOptions(classes, opts);
  if (urls && urls.count > 0) {
    const out = [];
    for (let i = 0; i < urls.count; i++) {
      const p = ObjC.unwrap(urls.objectAtIndex(i).path);
      if (p) out.push(p);
    }
    if (out.length > 0) return "FILES\n" + out.join("\n");
  }
  let data = pb.dataForType($.NSPasteboardTypePNG);
  if (!data) {
    const tiff = pb.dataForType($.NSPasteboardTypeTIFF);
    if (tiff) {
      const rep = $.NSBitmapImageRep.imageRepWithData(tiff);
      if (rep) {
        data = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $());
      }
    }
  }
  if (data) {
    if (data.writeToFileAtomically(outPath, true)) {
      return "IMAGE";
    }
    return "ERR:failed to write clipboard PNG";
  }
  return "NONE";
}
"#;

    let output = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", script, "--", &tmp_str])
        .stdin(Stdio::null())
        .output()
        .context("Failed to launch osascript for clipboard read")?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&tmp);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("Clipboard read failed: {}", stderr.trim()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if let Some(rest) = stdout.strip_prefix("FILES\n") {
        let _ = std::fs::remove_file(&tmp);
        let mut paths = Vec::new();
        for line in rest.lines() {
            if line.chars().any(|c| c.is_control()) {
                return Err(anyhow!("Clipboard file path contains control characters"));
            }
            if !line.trim().is_empty() {
                paths.push(PathBuf::from(line));
            }
        }
        return Ok((!paths.is_empty()).then_some(ClipboardPasteItem::FilePaths(paths)));
    }
    if stdout == "IMAGE" {
        let bytes = std::fs::read(&tmp)
            .with_context(|| format!("Failed to read clipboard image temp file {}", tmp.display()));
        let _ = std::fs::remove_file(&tmp);
        let bytes = bytes?;
        if bytes.is_empty() {
            return Ok(None);
        }
        return Ok(Some(ClipboardPasteItem::Image {
            bytes,
            label: "clipboard.png".to_string(),
        }));
    }
    let _ = std::fs::remove_file(&tmp);
    if let Some(msg) = stdout.strip_prefix("ERR:") {
        return Err(anyhow!("{msg}"));
    }
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
fn read_linux_clipboard_image() -> Result<Option<ClipboardPasteItem>> {
    const MIME_CANDIDATES: &[(&str, &str)] = &[
        ("image/png", "clipboard.png"),
        ("image/jpeg", "clipboard.jpg"),
        ("image/webp", "clipboard.webp"),
        ("image/gif", "clipboard.gif"),
    ];
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if has_wayland {
        if let Ok(list) = Command::new("wl-paste").arg("--list-types").output() {
            if list.status.success() {
                let types = String::from_utf8_lossy(&list.stdout);
                for (mime, label) in MIME_CANDIDATES {
                    if types.lines().any(|t| t.trim().eq_ignore_ascii_case(mime)) {
                        let data = Command::new("wl-paste")
                            .args(["--no-newline", "--type", mime])
                            .output()
                            .with_context(|| format!("Failed to run wl-paste for {mime}"))?;
                        if data.status.success() && !data.stdout.is_empty() {
                            return Ok(Some(ClipboardPasteItem::Image {
                                bytes: data.stdout,
                                label: (*label).to_string(),
                            }));
                        }
                    }
                }
                return Ok(None);
            }
        }
    }
    if let Ok(targets) = Command::new("xclip")
        .args(["-selection", "clipboard", "-t", "TARGETS", "-o"])
        .output()
    {
        if targets.status.success() {
            let types = String::from_utf8_lossy(&targets.stdout);
            for (mime, label) in MIME_CANDIDATES {
                if types.lines().any(|t| t.trim().eq_ignore_ascii_case(mime)) {
                    let data = Command::new("xclip")
                        .args(["-selection", "clipboard", "-t", mime, "-o"])
                        .output()
                        .with_context(|| format!("Failed to run xclip for {mime}"))?;
                    if data.status.success() && !data.stdout.is_empty() {
                        return Ok(Some(ClipboardPasteItem::Image {
                            bytes: data.stdout,
                            label: (*label).to_string(),
                        }));
                    }
                }
            }
        }
    }
    Ok(None)
}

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
