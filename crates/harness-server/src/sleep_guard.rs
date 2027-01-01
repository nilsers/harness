//! Prevents macOS idle sleep while at least one session has an active turn or goal loop.

use std::sync::{Arc, Mutex};

use tokio::process::{Child, Command};

#[derive(Debug, Default)]
struct GuardInner {
    active_count: usize,
    child: Option<Child>,
}

/// Reference-counted idle-sleep inhibitor backed by `caffeinate -i` on macOS.
#[derive(Clone, Debug, Default)]
pub struct SleepGuard {
    inner: Arc<Mutex<GuardInner>>,
    enabled: bool,
}

impl SleepGuard {
    pub fn new(enabled: bool) -> Self {
        Self {
            inner: Arc::new(Mutex::new(GuardInner::default())),
            enabled,
        }
    }

    pub fn acquire(&self) -> SleepLease {
        if self.enabled {
            if let Ok(mut guard) = self.inner.lock() {
                guard.active_count = guard.active_count.saturating_add(1);
                if guard.active_count == 1 && guard.child.is_none() {
                    guard.child = spawn_caffeinate();
                }
            }
        }
        SleepLease {
            guard: self.clone(),
            released: false,
        }
    }

    fn release_one(&self) {
        if !self.enabled {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            guard.active_count = guard.active_count.saturating_sub(1);
            if guard.active_count == 0 {
                if let Some(mut child) = guard.child.take() {
                    let _ = child.start_kill();
                }
            }
        }
    }

    pub fn active_leases(&self) -> usize {
        self.inner.lock().map(|g| g.active_count).unwrap_or(0)
    }
}

pub struct SleepLease {
    guard: SleepGuard,
    released: bool,
}

impl Drop for SleepLease {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            self.guard.release_one();
        }
    }
}

#[cfg(target_os = "macos")]
fn spawn_caffeinate() -> Option<Child> {
    Command::new("/usr/bin/caffeinate")
        .arg("-i")
        .arg("-w")
        .arg(std::process::id().to_string())
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()
}

#[cfg(not(target_os = "macos"))]
fn spawn_caffeinate() -> Option<Child> {
    None
}
