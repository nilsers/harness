use std::process::Stdio;

pub fn try_open_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = url;
        return false;
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }
}

pub fn is_ssh_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some()
}

pub fn is_rex_session() -> bool {
    is_rex_env(|k| std::env::var_os(k))
}

pub fn is_rex_env<F>(mut get: F) -> bool
where
    F: FnMut(&str) -> Option<std::ffi::OsString>,
{
    if get("REX_BLOCK").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    get("TERM_PROGRAM")
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("rex"))
}

pub fn is_remote_terminal_session() -> bool {
    is_ssh_session() || is_rex_session()
}

#[cfg(test)]
mod tests {
    use super::is_rex_env;
    use std::collections::HashMap;
    use std::ffi::OsString;

    #[test]
    fn detects_rex_session_from_rex_block_or_term_program() {
        let mut vars: HashMap<&str, &str> = HashMap::new();
        assert!(!is_rex_env(|k| vars.get(k).map(OsString::from)));

        vars.insert("REX_BLOCK", "block:123");
        assert!(is_rex_env(|k| vars.get(k).map(OsString::from)));

        vars.clear();
        vars.insert("REX_BLOCK", "");
        vars.insert("TERM_PROGRAM", "Rex");
        assert!(is_rex_env(|k| vars.get(k).map(OsString::from)));

        vars.insert("TERM_PROGRAM", "iTerm.app");
        assert!(!is_rex_env(|k| vars.get(k).map(OsString::from)));
    }
}
