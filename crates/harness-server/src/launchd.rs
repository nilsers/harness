//! macOS `launchd` service installer and Tailscale HTTPS URL discovery helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, Context, Result};

pub const LAUNCHD_LABEL: &str = "dev.harness.serve";

pub fn launchd_plist_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

pub fn render_launchd_plist(
    harness_bin: &Path,
    bind: &str,
    roots: &[PathBuf],
    log_dir: &Path,
) -> String {
    let mut args = vec![
        harness_bin.display().to_string(),
        "serve".to_string(),
        "--bind".to_string(),
        bind.to_string(),
    ];
    for root in roots {
        args.push("--root".to_string());
        args.push(root.display().to_string());
    }
    let args_xml: String = args
        .iter()
        .map(|a| format!("        <string>{}</string>\n", xml_escape(a)))
        .collect();
    let stdout_log = xml_escape(&log_dir.join("serve.stdout.log").display().to_string());
    let stderr_log = xml_escape(&log_dir.join("serve.stderr.log").display().to_string());
    let path_env = std::env::var("PATH")
        .unwrap_or_else(|_| "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin".to_string());

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCHD_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
{args_xml}    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>{}</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{stdout_log}</string>
    <key>StandardErrorPath</key>
    <string>{stderr_log}</string>
</dict>
</plist>
"#,
        xml_escape(&path_env)
    )
}

pub fn install_launchd_service(bind: &str, roots: &[PathBuf]) -> Result<PathBuf> {
    let exe = std::env::current_exe().context("Failed to locate current harness binary")?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME environment variable is not set"))?;
    let log_dir = home.join(".harness").join("logs");
    fs::create_dir_all(&log_dir)
        .with_context(|| format!("Failed to create log directory {}", log_dir.display()))?;

    let plist_path = launchd_plist_path()?;
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let content = render_launchd_plist(&exe, bind, roots, &log_dir);
    fs::write(&plist_path, content)
        .with_context(|| format!("Failed to write {}", plist_path.display()))?;

    if cfg!(target_os = "macos") {
        let _ = Command::new("launchctl")
            .args(["unload", "-w"])
            .arg(&plist_path)
            .output();
        let out = Command::new("launchctl")
            .args(["load", "-w"])
            .arg(&plist_path)
            .output()
            .context("Failed to run launchctl load")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(anyhow!("launchctl load failed: {}", stderr.trim()));
        }
    }
    Ok(plist_path)
}

pub fn uninstall_launchd_service() -> Result<PathBuf> {
    let plist_path = launchd_plist_path()?;
    if cfg!(target_os = "macos") && plist_path.exists() {
        let _ = Command::new("launchctl")
            .args(["unload", "-w"])
            .arg(&plist_path)
            .output();
    }
    if plist_path.exists() {
        fs::remove_file(&plist_path)
            .with_context(|| format!("Failed to remove {}", plist_path.display()))?;
    }
    Ok(plist_path)
}

/// Detect the local machine's Tailscale MagicDNS HTTPS URL via `tailscale status --json`.
pub fn detect_tailscale_https_url() -> Option<String> {
    let output = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let dns = parsed
        .get("Self")
        .and_then(|s| s.get("DNSName"))
        .and_then(serde_json::Value::as_str)?
        .trim()
        .trim_end_matches('.');
    if dns.is_empty() {
        return None;
    }
    Some(format!("https://{dns}"))
}

pub fn local_hostname() -> String {
    Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "laptop".to_string())
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
