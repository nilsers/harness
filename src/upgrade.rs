use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::debug_log;

pub const GITHUB_REPO: &str = "nilsers/harness";
const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
const CHECK_TIMEOUT_SECS: u64 = 4;
const DOWNLOAD_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let without_build = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            _ => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts
            .next()
            .ok_or_else(|| anyhow!("Invalid version '{raw}'"))?
            .parse::<u64>()
            .with_context(|| format!("Invalid major version in '{raw}'"))?;
        let minor = parts
            .next()
            .ok_or_else(|| anyhow!("Invalid version '{raw}'"))?
            .parse::<u64>()
            .with_context(|| format!("Invalid minor version in '{raw}'"))?;
        let patch = parts
            .next()
            .ok_or_else(|| anyhow!("Invalid version '{raw}'"))?
            .parse::<u64>()
            .with_context(|| format!("Invalid patch version in '{raw}'"))?;
        if parts.next().is_some() {
            bail!("Invalid version '{raw}': too many numeric components");
        }
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("CARGO_PKG_VERSION must be valid semver")
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(ref pre) = self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeOutcome {
    AlreadyUpToDate {
        current: SemVer,
        latest: SemVer,
    },
    UpdateAvailable {
        current: SemVer,
        latest: SemVer,
    },
    Upgraded {
        from: SemVer,
        to: SemVer,
        exe_path: PathBuf,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UpdateCheckCache {
    checked_at: u64,
    latest_version: String,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    url: String,
}

impl GitHubRelease {
    fn find_asset(&self, name: &str) -> Result<&GitHubAsset> {
        self.assets
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| anyhow!("Release {} does not contain asset '{name}'", self.tag_name))
    }
}

fn resolve_github_token() -> Option<String> {
    resolve_token_from_values(
        std::env::var("GITHUB_TOKEN").ok(),
        std::env::var("GH_TOKEN").ok(),
    )
}

fn resolve_token_from_values(
    github_token: Option<String>,
    gh_token: Option<String>,
) -> Option<String> {
    [github_token, gh_token]
        .into_iter()
        .flatten()
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
}

pub fn platform_asset_name() -> Result<&'static str> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok("harness-macos-aarch64")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Ok("harness-linux-x86_64")
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
        bail!(
            "Prebuilt binaries are not available for {}/{}. Install from source with `cargo install --path .`.",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    }
}

fn cache_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    Some(home.join(".harness").join("update_check.json"))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_cache(path: &Path) -> Option<UpdateCheckCache> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_cache(path: &Path, cache: &UpdateCheckCache) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(cache)?;
    fs::write(&tmp, json)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("harness/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .context("Failed to construct HTTP client")
}

async fn fetch_release(
    client: &reqwest::Client,
    target_version: Option<&SemVer>,
    token: Option<&str>,
) -> Result<GitHubRelease> {
    let url = match target_version {
        Some(ver) => format!("https://api.github.com/repos/{GITHUB_REPO}/releases/tags/v{ver}"),
        None => format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest"),
    };
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
    }

    let resp = req
        .send()
        .await
        .context("Failed to query GitHub Releases API")?;

    if !resp.status().is_success() {
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND && token.is_none() {
            bail!(
                "GitHub Releases API returned HTTP 404. If {GITHUB_REPO} is private, set GITHUB_TOKEN or GH_TOKEN (e.g. `GITHUB_TOKEN=$(gh auth token) harness upgrade`)."
            );
        }
        bail!("GitHub Releases API returned HTTP {status} while fetching release metadata");
    }

    resp.json()
        .await
        .context("Failed to parse GitHub release metadata")
}

async fn download_asset(
    client: &reqwest::Client,
    asset: &GitHubAsset,
    token: Option<&str>,
) -> Result<Vec<u8>> {
    let mut req = client
        .get(&asset.url)
        .header("Accept", "application/octet-stream")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
    }

    let resp = req
        .send()
        .await
        .with_context(|| format!("Failed to download release asset '{}'", asset.name))?;
    if !resp.status().is_success() {
        bail!(
            "Failed to download release asset '{}': HTTP {}",
            asset.name,
            resp.status()
        );
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .with_context(|| format!("Failed to read bytes for release asset '{}'", asset.name))
}

pub async fn fetch_latest_version(timeout_secs: u64) -> Result<SemVer> {
    let client = http_client(timeout_secs)?;
    let token = resolve_github_token();
    let release = fetch_release(&client, None, token.as_deref()).await?;
    SemVer::parse(&release.tag_name)
}

/// Non-blocking startup update check (throttled to once every 24 hours).
/// Returns `Some(latest)` if a newer release is available, or `None` on
/// up-to-date / network errors. Never prints to stdout or stderr.
pub async fn check_for_update_background() -> Option<SemVer> {
    let current = SemVer::current();
    let now = now_unix_secs();
    let path = cache_path();

    if let Some(ref p) = path {
        if let Some(cached) = load_cache(p) {
            if now.saturating_sub(cached.checked_at) < CHECK_INTERVAL_SECS {
                let latest = SemVer::parse(&cached.latest_version).ok()?;
                return (latest > current).then_some(latest);
            }
        }
    }

    match fetch_latest_version(CHECK_TIMEOUT_SECS).await {
        Ok(latest) => {
            if let Some(ref p) = path {
                let _ = save_cache(
                    p,
                    &UpdateCheckCache {
                        checked_at: now,
                        latest_version: latest.to_string(),
                    },
                );
            }
            (latest > current).then_some(latest)
        }
        Err(err) => {
            debug_log::log("upgrade", &format!("background check failed: {err}"));
            None
        }
    }
}

pub async fn run_upgrade(
    check_only: bool,
    target_version: Option<&str>,
    force: bool,
) -> Result<UpgradeOutcome> {
    let current = SemVer::current();
    let requested = target_version.map(SemVer::parse).transpose()?;
    let client = http_client(DOWNLOAD_TIMEOUT_SECS)?;
    let token = resolve_github_token();

    let release = fetch_release(&client, requested.as_ref(), token.as_deref()).await?;
    let target = SemVer::parse(&release.tag_name)?;

    if let Some(path) = cache_path() {
        if requested.is_none() {
            let _ = save_cache(
                &path,
                &UpdateCheckCache {
                    checked_at: now_unix_secs(),
                    latest_version: target.to_string(),
                },
            );
        }
    }

    if !force && target <= current {
        return Ok(UpgradeOutcome::AlreadyUpToDate {
            current,
            latest: target,
        });
    }

    if check_only {
        return Ok(UpgradeOutcome::UpdateAvailable {
            current,
            latest: target,
        });
    }

    let asset = platform_asset_name()?;
    let archive_name = format!("{asset}.tar.gz");
    let checksum_name = format!("{archive_name}.sha256");

    let checksum_asset = release.find_asset(&checksum_name)?;
    let archive_asset = release.find_asset(&archive_name)?;

    let checksum_bytes = download_asset(&client, checksum_asset, token.as_deref()).await?;
    let checksum_text =
        String::from_utf8(checksum_bytes).context("Checksum file is not valid UTF-8")?;
    let expected_sha256 = parse_sha256_file(&checksum_text)?;

    let archive_bytes = download_asset(&client, archive_asset, token.as_deref()).await?;

    let actual_sha256 = sha256_hex(&archive_bytes);
    if !actual_sha256.eq_ignore_ascii_case(&expected_sha256) {
        bail!(
            "SHA-256 checksum mismatch for {archive_name}: expected {expected_sha256}, got {actual_sha256}"
        );
    }

    let current_exe = std::env::current_exe()
        .context("Failed to resolve current executable path")?
        .canonicalize()
        .context("Failed to canonicalize current executable path")?;

    install_archive_atomically(&archive_bytes, asset, &current_exe)?;

    Ok(UpgradeOutcome::Upgraded {
        from: current,
        to: target,
        exe_path: current_exe,
    })
}

pub fn parse_sha256_file(contents: &str) -> Result<String> {
    let token = contents
        .split_whitespace()
        .next()
        .ok_or_else(|| anyhow!("Empty SHA-256 checksum file"))?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Invalid SHA-256 digest in checksum file: '{token}'");
    }
    Ok(token.to_ascii_lowercase())
}

fn install_archive_atomically(
    archive_bytes: &[u8],
    asset_name: &str,
    target_exe: &Path,
) -> Result<()> {
    let extract_dir = std::env::temp_dir().join(format!(
        "harness-upgrade-{}-{}",
        std::process::id(),
        now_unix_secs()
    ));
    fs::create_dir_all(&extract_dir).with_context(|| {
        format!(
            "Failed to create temporary extraction directory {}",
            extract_dir.display()
        )
    })?;

    let result = (|| -> Result<()> {
        let archive_path = extract_dir.join(format!("{asset_name}.tar.gz"));
        fs::write(&archive_path, archive_bytes)
            .with_context(|| format!("Failed to write temp archive {}", archive_path.display()))?;

        let status = Command::new("tar")
            .arg("-xzf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&extract_dir)
            .status()
            .context("Failed to invoke `tar` to extract release archive")?;
        if !status.success() {
            bail!("`tar` failed to extract release archive (exit status: {status})");
        }

        let extracted_bin = extract_dir.join(asset_name);
        if !extracted_bin.is_file() {
            bail!("Expected binary '{asset_name}' not found inside release archive");
        }

        replace_binary_atomically(&extracted_bin, target_exe)
    })();

    let _ = fs::remove_dir_all(&extract_dir);
    result
}

fn replace_binary_atomically(new_binary: &Path, target_exe: &Path) -> Result<()> {
    let parent = target_exe.parent().ok_or_else(|| {
        anyhow!(
            "Executable has no parent directory: {}",
            target_exe.display()
        )
    })?;
    let staged = parent.join(format!(".harness-upgrade-{}.tmp", std::process::id()));

    if let Err(err) = fs::copy(new_binary, &staged) {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            bail!(
                "Permission denied writing to {}. Try running with elevated permissions (e.g. `sudo harness upgrade`).",
                parent.display()
            );
        }
        return Err(err)
            .with_context(|| format!("Failed to stage upgraded binary at {}", staged.display()));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        if let Err(err) = fs::set_permissions(&staged, perms) {
            let _ = fs::remove_file(&staged);
            return Err(err).context("Failed to mark upgraded binary as executable");
        }
    }

    if let Err(err) = fs::rename(&staged, target_exe) {
        let _ = fs::remove_file(&staged);
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            bail!(
                "Permission denied replacing {}. Try running with elevated permissions (e.g. `sudo harness upgrade`).",
                target_exe.display()
            );
        }
        return Err(err).with_context(|| {
            format!(
                "Failed to replace {} with staged binary",
                target_exe.display()
            )
        });
    }

    Ok(())
}

/// Pure-Rust SHA-256 (FIPS 180-4) returning a lowercase 64-char hex digest.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let (full_chunks, remainder) = data.as_chunks::<64>();
    let mut tail = [0u8; 128];
    let rem_len = remainder.len();
    tail[..rem_len].copy_from_slice(remainder);
    tail[rem_len] = 0x80;
    let tail_blocks = if rem_len + 1 + 8 <= 64 { 1 } else { 2 };
    let tail_total = tail_blocks * 64;
    tail[tail_total - 8..tail_total].copy_from_slice(&bit_len.to_be_bytes());
    let tail_chunks = tail[..tail_total].as_chunks::<64>().0;

    for chunk in full_chunks.iter().chain(tail_chunks.iter()) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Relaunches the current executable with the same arguments.
/// The current process exits immediately after spawning the child.
pub fn self_relaunch() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let args: Vec<String> = std::env::args().collect();
    std::process::Command::new(&exe).args(&args[1..]).spawn()?;
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_orders_semver_correctly() {
        let v010 = SemVer::parse("v0.1.0").unwrap();
        let v011 = SemVer::parse("0.1.1").unwrap();
        let v020 = SemVer::parse("V0.2.0").unwrap();
        let v010_rc1 = SemVer::parse("v0.1.0-rc.1").unwrap();
        let v010_build = SemVer::parse("0.1.0+20261213").unwrap();

        assert_eq!(v010.to_string(), "0.1.0");
        assert_eq!(v010, v010_build);
        assert!(v010_rc1 < v010);
        assert!(v010 < v011);
        assert!(v011 < v020);
        assert!(SemVer::parse("0.1.10").unwrap() > SemVer::parse("0.1.9").unwrap());

        assert!(SemVer::parse("invalid").is_err());
        assert!(SemVer::parse("1.2").is_err());
        assert!(SemVer::parse("1.2.3.4").is_err());
    }

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn parses_sha256_checksum_files() {
        let valid = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  harness-macos-aarch64.tar.gz\n";
        assert_eq!(
            parse_sha256_file(valid).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(parse_sha256_file("").is_err());
        assert!(parse_sha256_file("not-a-sha256  file.tar.gz").is_err());
    }

    #[test]
    fn replaces_binary_atomically_with_executable_permissions() {
        let dir = std::env::temp_dir().join(format!(
            "harness_upgrade_replace_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target = dir.join("harness");
        let new_bin = dir.join("harness-new");
        fs::write(&target, b"old-binary").unwrap();
        fs::write(&new_bin, b"new-binary").unwrap();

        replace_binary_atomically(&new_bin, &target).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new-binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saves_and_loads_update_check_cache() {
        let dir =
            std::env::temp_dir().join(format!("harness_upgrade_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("update_check.json");

        let cache = UpdateCheckCache {
            checked_at: 1_700_000_000,
            latest_version: "0.2.0".to_string(),
        };
        save_cache(&path, &cache).unwrap();
        assert_eq!(load_cache(&path), Some(cache));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_github_token_with_precedence_and_trimming() {
        assert_eq!(
            resolve_token_from_values(Some(" ghp_primary ".into()), Some("ghp_fallback".into())),
            Some("ghp_primary".into())
        );
        assert_eq!(
            resolve_token_from_values(Some("   ".into()), Some("ghp_fallback".into())),
            Some("ghp_fallback".into())
        );
        assert_eq!(resolve_token_from_values(None, Some("".into())), None);
        assert_eq!(resolve_token_from_values(None, None), None);
    }

    #[test]
    fn deserializes_release_and_finds_assets() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "assets": [
                {
                    "name": "harness-macos-aarch64.tar.gz",
                    "url": "https://api.github.com/repos/nilsers/harness/releases/assets/1"
                },
                {
                    "name": "harness-macos-aarch64.tar.gz.sha256",
                    "url": "https://api.github.com/repos/nilsers/harness/releases/assets/2"
                }
            ]
        }"#;
        let release: GitHubRelease = serde_json::from_str(json).unwrap();
        assert_eq!(
            release
                .find_asset("harness-macos-aarch64.tar.gz")
                .unwrap()
                .url,
            "https://api.github.com/repos/nilsers/harness/releases/assets/1"
        );
        assert!(release.find_asset("missing.tar.gz").is_err());
    }
}
