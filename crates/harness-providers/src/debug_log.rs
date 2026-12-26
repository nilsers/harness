#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

struct DebugLogger {
    path: PathBuf,
    writer: BufWriter<File>,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static LOGGER: OnceLock<Mutex<Option<DebugLogger>>> = OnceLock::new();

fn logger_slot() -> &'static Mutex<Option<DebugLogger>> {
    LOGGER.get_or_init(|| Mutex::new(None))
}

pub fn default_log_path() -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".harness").join("logs"))
        .unwrap_or_else(|| std::env::temp_dir().join("harness-logs"));
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let pid = std::process::id();
    base.join(format!("debug-{ts}-{pid}.log"))
}

pub fn init(path: PathBuf) -> Result<PathBuf> {
    enable(Some(path))
}

pub fn enable(custom_path: Option<PathBuf>) -> Result<PathBuf> {
    let mut guard = logger_slot().lock().unwrap_or_else(|e| e.into_inner());

    let need_open = match (&*guard, &custom_path) {
        (Some(existing), None) => {
            let p = existing.path.clone();
            ENABLED.store(true, Ordering::Release);
            return Ok(p);
        }
        (Some(existing), Some(new_path)) if existing.path == *new_path => {
            let p = existing.path.clone();
            ENABLED.store(true, Ordering::Release);
            return Ok(p);
        }
        (_, Some(new_path)) => new_path.clone(),
        (None, None) => default_log_path(),
    };

    if let Some(parent) = need_open.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create debug log dir {}", parent.display()))?;
            if custom_path.is_none() {
                prune_old_logs(parent, 20);
            }
        }
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&need_open)
        .with_context(|| format!("Failed to open debug log file {}", need_open.display()))?;

    *guard = Some(DebugLogger {
        path: need_open.clone(),
        writer: BufWriter::new(file),
    });
    ENABLED.store(true, Ordering::Release);
    Ok(need_open)
}

pub fn disable() {
    let mut guard = logger_slot().lock().unwrap_or_else(|e| e.into_inner());
    if ENABLED.load(Ordering::Acquire) {
        if let Some(ref mut logger) = *guard {
            write_entry(&mut logger.writer, "debug", "Debug mode disabled", None);
        }
    }
    ENABLED.store(false, Ordering::Release);
    *guard = None;
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

pub fn log_path() -> Option<PathBuf> {
    if !is_enabled() {
        return None;
    }
    let guard = logger_slot().lock().ok()?;
    if !ENABLED.load(Ordering::Acquire) {
        return None;
    }
    guard.as_ref().map(|l| l.path.clone())
}

pub fn log(category: &str, message: &str) {
    if !is_enabled() {
        return;
    }
    if let Ok(mut guard) = logger_slot().lock() {
        if !ENABLED.load(Ordering::Acquire) {
            return;
        }
        if let Some(ref mut logger) = *guard {
            write_entry(&mut logger.writer, category, message, None);
        }
    }
}

pub fn log_block(category: &str, header: &str, body: &str) {
    if !is_enabled() {
        return;
    }
    if let Ok(mut guard) = logger_slot().lock() {
        if !ENABLED.load(Ordering::Acquire) {
            return;
        }
        if let Some(ref mut logger) = *guard {
            write_entry(&mut logger.writer, category, header, Some(body));
        }
    }
}

fn write_entry(writer: &mut BufWriter<File>, category: &str, header: &str, body: Option<&str>) {
    let ts = format_timestamp_utc();
    let _ = writeln!(writer, "[{ts}] [{category}] {header}");
    if let Some(content) = body {
        if !content.is_empty() {
            let _ = writeln!(writer, "  ┌───");
            for line in content.lines() {
                let _ = writeln!(writer, "  │ {line}");
            }
            let _ = writeln!(writer, "  └───");
        }
    }
    let _ = writer.flush();
}

fn format_timestamp_utc() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    format_epoch_utc(secs, millis)
}

fn format_epoch_utc(secs: u64, millis: u32) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

fn prune_old_logs(dir: &std::path::Path, keep_newest: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.starts_with("debug-") || !name_str.ends_with(".log") {
                return None;
            }
            let modified = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(UNIX_EPOCH);
            Some((modified, e.path()))
        })
        .collect();
    if logs.len() <= keep_newest {
        return;
    }
    logs.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, path) in logs.into_iter().skip(keep_newest) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
fn write_entry_to_path(path: &std::path::Path, category: &str, header: &str, body: Option<&str>) {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    let mut writer = BufWriter::new(file);
    write_entry(&mut writer, category, header, body);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_epoch_accurately() {
        assert_eq!(format_epoch_utc(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_epoch_utc(1_767_270_896, 789),
            "2026-01-01T12:34:56.789Z"
        );
    }

    #[test]
    fn writes_single_and_multiline_entries_to_file() {
        let path =
            std::env::temp_dir().join(format!("harness_debug_log_test_{}.log", std::process::id()));
        let _ = fs::remove_file(&path);

        write_entry_to_path(&path, "startup", "model=gpt-4o", None);
        write_entry_to_path(
            &path,
            "llm.request",
            "POST /chat/completions",
            Some("line1\nline2"),
        );

        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("[startup] model=gpt-4o"));
        assert!(content.contains("[llm.request] POST /chat/completions"));
        assert!(content.contains("  │ line1"));
        assert!(content.contains("  │ line2"));

        let _ = fs::remove_file(&path);
    }
}
