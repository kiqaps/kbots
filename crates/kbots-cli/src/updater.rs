use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use flate2::read::GzDecoder;
use futures::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tar::Archive;
use tempfile::Builder as TempFileBuilder;

/// Default GitHub repository (`owner/repo`) queried for kbots releases.
pub const DEFAULT_REPO: &str = "kiqaps/kbots";
/// Default GitHub REST API base URL.
pub const DEFAULT_API_BASE: &str = "https://api.github.com";

/// Environment variable overriding the GitHub `owner/repo` slug.
pub const ENV_UPDATE_REPO: &str = "KBOTS_UPDATE_REPO";
/// Environment variable overriding the GitHub API base URL (useful for mocks/enterprise).
pub const ENV_UPDATE_API_BASE: &str = "KBOTS_UPDATE_API_BASE";
/// Environment variable disabling startup auto-updates.
pub const ENV_NO_AUTO_UPDATE: &str = "KBOTS_NO_AUTO_UPDATE";
/// Internal loop-guard environment variable set when re-executing after an update.
pub const ENV_REEXEC_GUARD: &str = "KBOTS_AUTO_UPDATE_REEXEC";
/// Optional GitHub token environment variables for higher API rate limits.
pub const ENV_KBOTS_GITHUB_TOKEN: &str = "KBOTS_GITHUB_TOKEN";
pub const ENV_GITHUB_TOKEN: &str = "GITHUB_TOKEN";

/// Short timeout for the release metadata check so offline startups fail fast.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// Longer timeout once a newer release has been detected and is being downloaded.
pub const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Upper bound on downloaded release archive / binary size (256 MiB).
const MAX_ASSET_BYTES: u64 = 256 * 1024 * 1024;
/// Upper bound on `SHA256SUMS.txt` response size (1 MiB).
const MAX_CHECKSUMS_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub repo: String,
    pub api_base: String,
    pub current_version: String,
    pub github_token: Option<String>,
    pub target_os: String,
    pub target_arch: String,
    pub connect_timeout: Duration,
    pub check_timeout: Duration,
    pub download_timeout: Duration,
}

impl UpdateConfig {
    pub fn from_env() -> Self {
        let repo = non_empty_env(ENV_UPDATE_REPO).unwrap_or_else(|| DEFAULT_REPO.to_string());
        let api_base =
            non_empty_env(ENV_UPDATE_API_BASE).unwrap_or_else(|| DEFAULT_API_BASE.to_string());
        let github_token =
            non_empty_env(ENV_KBOTS_GITHUB_TOKEN).or_else(|| non_empty_env(ENV_GITHUB_TOKEN));

        Self {
            repo,
            api_base,
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            github_token,
            target_os: std::env::consts::OS.to_string(),
            target_arch: std::env::consts::ARCH.to_string(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            check_timeout: DEFAULT_CHECK_TIMEOUT,
            download_timeout: DEFAULT_DOWNLOAD_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub current_version: Version,
    pub latest_version: Version,
    pub tag_name: String,
    pub asset_name: String,
    pub download_url: String,
    pub asset_digest: Option<String>,
    pub checksums_url: Option<String>,
    pub is_tar_gz: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckResult {
    UpToDate {
        current_version: Version,
        latest_version: Option<Version>,
    },
    UpdateAvailable(AvailableUpdate),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    UpToDate {
        current_version: Version,
        latest_version: Option<Version>,
    },
    Updated {
        from_version: Version,
        to_version: Version,
        tag_name: String,
        installed_path: PathBuf,
    },
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Returns `true` when this process was re-executed immediately after a self-update.
pub fn is_reexec_invocation() -> bool {
    std::env::var_os(ENV_REEXEC_GUARD).is_some()
}

/// Parse a semver version string, stripping an optional leading `v` or `V`.
pub fn parse_version(raw: &str) -> Result<Version> {
    let trimmed = raw.trim();
    let normalized = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    Version::parse(normalized).with_context(|| format!("invalid semantic version '{raw}'"))
}

/// Check GitHub Releases for a version strictly newer than `config.current_version`.
pub async fn check_for_update(config: &UpdateConfig) -> Result<CheckResult> {
    let current_version = parse_version(&config.current_version)?;
    let client = build_http_client(&config.current_version, config.connect_timeout)?;

    let url = format!(
        "{}/repos/{}/releases/latest",
        config.api_base.trim_end_matches('/'),
        config.repo.trim_matches('/')
    );

    let mut req = client
        .get(&url)
        .header(ACCEPT, "application/vnd.github+json")
        .timeout(config.check_timeout);

    if let Some(token) = &config.github_token {
        req = req.header(AUTHORIZATION, format!("Bearer {token}"));
    }

    let resp = req
        .send()
        .await
        .with_context(|| format!("failed to query GitHub releases at {url}"))?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(CheckResult::UpToDate {
            current_version,
            latest_version: None,
        });
    }

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(200).collect();
        bail!("GitHub releases API returned HTTP {status}: {snippet}");
    }

    let release: GitHubRelease = resp
        .json()
        .await
        .context("failed to parse GitHub latest release JSON")?;

    if release.draft || release.prerelease {
        return Ok(CheckResult::UpToDate {
            current_version,
            latest_version: None,
        });
    }

    let latest_version = parse_version(&release.tag_name)?;
    if latest_version <= current_version {
        return Ok(CheckResult::UpToDate {
            current_version,
            latest_version: Some(latest_version),
        });
    }

    let (asset, is_tar_gz) = select_release_asset(
        &release.tag_name,
        &latest_version,
        &config.target_os,
        &config.target_arch,
        &release.assets,
    )
    .ok_or_else(|| {
        anyhow!(
            "release {} does not contain an asset for {}-{}",
            release.tag_name,
            config.target_os,
            config.target_arch
        )
    })?;

    let checksums_url =
        find_checksums_asset(&release.assets, &asset.name).map(|a| a.browser_download_url.clone());
    let asset_digest = asset.digest.as_deref().and_then(parse_github_digest);

    Ok(CheckResult::UpdateAvailable(AvailableUpdate {
        current_version,
        latest_version,
        tag_name: release.tag_name,
        asset_name: asset.name.clone(),
        download_url: asset.browser_download_url.clone(),
        asset_digest,
        checksums_url,
        is_tar_gz,
    }))
}

/// Check for a newer release and, if available, download, verify, extract, and
/// atomically replace `target_exe`.
pub async fn check_and_install_update(
    config: &UpdateConfig,
    target_exe: &Path,
) -> Result<UpdateOutcome> {
    cleanup_stale_old_binary(target_exe);

    match check_for_update(config).await? {
        CheckResult::UpToDate {
            current_version,
            latest_version,
        } => Ok(UpdateOutcome::UpToDate {
            current_version,
            latest_version,
        }),
        CheckResult::UpdateAvailable(update) => {
            install_available_update(config, &update, target_exe).await
        }
    }
}

/// Download, verify, extract, and atomically install a known `AvailableUpdate` over `target_exe`.
pub async fn install_available_update(
    config: &UpdateConfig,
    update: &AvailableUpdate,
    target_exe: &Path,
) -> Result<UpdateOutcome> {
    let resolved_target = resolve_executable_path(target_exe);
    let target_dir = resolved_target.parent().ok_or_else(|| {
        anyhow!(
            "cannot determine parent directory of {}",
            resolved_target.display()
        )
    })?;

    let client = build_http_client(&config.current_version, config.connect_timeout)?;

    // Resolve expected SHA-256 from SHA256SUMS.txt (if present) and/or GitHub API digest.
    let expected_sha256 = resolve_expected_sha256(&client, config, update).await?;

    // Stream download to a temporary file while computing SHA-256 incrementally.
    let mut download_req = client
        .get(&update.download_url)
        .timeout(config.download_timeout);
    if should_send_auth(&config.api_base, &update.download_url)
        && let Some(token) = &config.github_token
    {
        download_req = download_req.header(AUTHORIZATION, format!("Bearer {token}"));
    }

    let resp = download_req
        .send()
        .await
        .with_context(|| format!("failed to download release asset {}", update.download_url))?;

    if !resp.status().is_success() {
        bail!(
            "release asset download {} failed with HTTP {}",
            update.download_url,
            resp.status()
        );
    }

    let mut download_file = TempFileBuilder::new()
        .prefix(".kbots-download-")
        .tempfile_in(target_dir)
        .with_context(|| {
            format!(
                "cannot create temporary download file in {} (check write permissions)",
                target_dir.display()
            )
        })?;

    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;
    let mut stream = resp.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("error while streaming release asset download")?;
        total_bytes = total_bytes.saturating_add(chunk.len() as u64);
        if total_bytes > MAX_ASSET_BYTES {
            bail!(
                "release asset {} exceeds maximum allowed size ({MAX_ASSET_BYTES} bytes)",
                update.asset_name
            );
        }
        hasher.update(&chunk);
        download_file
            .write_all(&chunk)
            .context("failed to write downloaded release bytes to temporary file")?;
    }

    if total_bytes == 0 {
        bail!("downloaded release asset {} is empty", update.asset_name);
    }

    download_file
        .flush()
        .context("failed to flush downloaded release file")?;

    let actual_sha256 = hex::encode(hasher.finalize());
    if let Some(expected) = expected_sha256 {
        if actual_sha256 != expected {
            bail!(
                "SHA-256 checksum mismatch for {}: expected {}, got {}",
                update.asset_name,
                expected,
                actual_sha256
            );
        }
    } else {
        tracing::warn!(
            asset = %update.asset_name,
            "release did not publish a SHA-256 checksum; proceeding without checksum verification"
        );
    }

    let download_path = download_file.into_temp_path();
    let target_os = config.target_os.clone();
    let is_tar_gz = update.is_tar_gz;
    let resolved_target_clone = resolved_target.clone();

    let installed_path = tokio::task::spawn_blocking(move || {
        install_downloaded_asset(
            &download_path,
            &resolved_target_clone,
            &target_os,
            is_tar_gz,
        )
    })
    .await
    .context("binary installation task panicked")??;

    Ok(UpdateOutcome::Updated {
        from_version: update.current_version.clone(),
        to_version: update.latest_version.clone(),
        tag_name: update.tag_name.clone(),
        installed_path,
    })
}

/// Resolve the real path of the currently running executable (following symlinks).
pub fn resolve_current_exe_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("failed to locate current executable")?;
    Ok(resolve_executable_path(&exe))
}

/// Canonicalize an executable path so symlinked installations update the target binary
/// while keeping the symlink intact.
pub fn resolve_executable_path(exe_path: &Path) -> PathBuf {
    fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf())
}

/// Re-execute the updated binary with the original arguments and loop-guard env var.
///
/// On Unix, this uses `execve(2)` (`CommandExt::exec`) to replace the current process image
/// in-place, preserving PID, signals, and stdio. On non-Unix platforms, it spawns the updated
/// binary, waits for completion, and exits with its status code.
pub fn reexec_updated_binary(exe_path: &Path, args: &[OsString]) -> Result<()> {
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();

    let mut cmd = Command::new(exe_path);
    cmd.args(args);
    cmd.env(ENV_REEXEC_GUARD, "1");

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        Err(anyhow!(
            "failed to re-execute updated binary {}: {err}",
            exe_path.display()
        ))
    }

    #[cfg(not(unix))]
    {
        let status = cmd
            .status()
            .with_context(|| format!("failed to spawn updated binary {}", exe_path.display()))?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

fn build_http_client(current_version: &str, connect_timeout: Duration) -> Result<reqwest::Client> {
    let mut headers = HeaderMap::new();
    let ua = HeaderValue::from_str(&format!("kbots/{current_version}"))
        .unwrap_or_else(|_| HeaderValue::from_static("kbots"));
    headers.insert(USER_AGENT, ua);

    reqwest::Client::builder()
        .default_headers(headers)
        .connect_timeout(connect_timeout)
        .build()
        .context("failed to build HTTP client for auto-updater")
}

async fn resolve_expected_sha256(
    client: &reqwest::Client,
    config: &UpdateConfig,
    update: &AvailableUpdate,
) -> Result<Option<String>> {
    let sums_digest = if let Some(checksums_url) = &update.checksums_url {
        let mut req = client.get(checksums_url).timeout(config.check_timeout);
        if should_send_auth(&config.api_base, checksums_url)
            && let Some(token) = &config.github_token
        {
            req = req.header(AUTHORIZATION, format!("Bearer {token}"));
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("failed to download checksums from {checksums_url}"))?;

        if !resp.status().is_success() {
            bail!(
                "checksums download {checksums_url} failed with HTTP {}",
                resp.status()
            );
        }

        let bytes = resp
            .bytes()
            .await
            .context("failed to read checksums response body")?;
        if bytes.len() > MAX_CHECKSUMS_BYTES {
            bail!("checksums file exceeds maximum allowed size");
        }
        let text =
            String::from_utf8(bytes.to_vec()).context("checksums file is not valid UTF-8")?;

        parse_sha256_from_sums(&text, &update.asset_name)
    } else {
        None
    };

    match (sums_digest, &update.asset_digest) {
        (Some(from_sums), Some(from_api)) => {
            if from_sums != *from_api {
                bail!(
                    "conflicting SHA-256 digests for {}: SHA256SUMS has {}, GitHub API has {}",
                    update.asset_name,
                    from_sums,
                    from_api
                );
            }
            Ok(Some(from_sums))
        }
        (Some(from_sums), None) => Ok(Some(from_sums)),
        (None, Some(from_api)) => Ok(Some(from_api.clone())),
        (None, None) => Ok(None),
    }
}

fn should_send_auth(api_base: &str, url: &str) -> bool {
    let Ok(base) = reqwest::Url::parse(api_base) else {
        return false;
    };
    let Ok(target) = reqwest::Url::parse(url) else {
        return false;
    };
    base.scheme() == target.scheme()
        && base.host_str() == target.host_str()
        && base.port_or_known_default() == target.port_or_known_default()
}

fn os_aliases(os: &str) -> Vec<&str> {
    match os {
        "linux" => vec!["linux"],
        "macos" | "darwin" => vec!["macos", "darwin"],
        "windows" => vec!["windows", "win64", "win32"],
        other => vec![other],
    }
}

fn arch_aliases(arch: &str) -> Vec<&str> {
    match arch {
        "x86_64" | "amd64" => vec!["x86_64", "amd64", "x64"],
        "aarch64" | "arm64" => vec!["aarch64", "arm64"],
        other => vec![other],
    }
}

fn expected_binary_name(target_os: &str) -> &'static str {
    if target_os.eq_ignore_ascii_case("windows") {
        "kbots.exe"
    } else {
        "kbots"
    }
}

fn select_release_asset<'a>(
    tag_name: &str,
    version: &Version,
    target_os: &str,
    target_arch: &str,
    assets: &'a [GitHubAsset],
) -> Option<(&'a GitHubAsset, bool)> {
    let os_list = os_aliases(target_os);
    let arch_list = arch_aliases(target_arch);
    let ver_str = version.to_string();
    let exe_ext = if target_os.eq_ignore_ascii_case("windows") {
        ".exe"
    } else {
        ""
    };

    // 1. Preferred exact `.tar.gz` patterns (matching `kbots-v1.1.0-linux-x86_64.tar.gz`)
    for os in &os_list {
        for arch in &arch_list {
            let candidates = [
                format!("kbots-{tag_name}-{os}-{arch}.tar.gz"),
                format!("kbots-v{ver_str}-{os}-{arch}.tar.gz"),
                format!("kbots-{ver_str}-{os}-{arch}.tar.gz"),
                format!("kbots-{os}-{arch}.tar.gz"),
            ];
            for candidate in &candidates {
                if let Some(asset) = assets
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(candidate))
                {
                    return Some((asset, true));
                }
            }
        }
    }

    // 2. Fallback heuristic for `.tar.gz` archives mentioning both OS and arch
    for asset in assets {
        let lower = asset.name.to_ascii_lowercase();
        if lower.starts_with("kbots")
            && lower.ends_with(".tar.gz")
            && os_list.iter().any(|os| lower.contains(os))
            && arch_list.iter().any(|arch| lower.contains(arch))
        {
            return Some((asset, true));
        }
    }

    // 3. Raw binary fallback (non-archived executable)
    for os in &os_list {
        for arch in &arch_list {
            let candidates = [
                format!("kbots-{tag_name}-{os}-{arch}{exe_ext}"),
                format!("kbots-v{ver_str}-{os}-{arch}{exe_ext}"),
                format!("kbots-{ver_str}-{os}-{arch}{exe_ext}"),
                format!("kbots-{os}-{arch}{exe_ext}"),
            ];
            for candidate in &candidates {
                if let Some(asset) = assets
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(candidate))
                {
                    return Some((asset, false));
                }
            }
        }
    }

    None
}

fn find_checksums_asset<'a>(
    assets: &'a [GitHubAsset],
    asset_name: &str,
) -> Option<&'a GitHubAsset> {
    let per_asset = format!("{asset_name}.sha256");
    let candidates = ["SHA256SUMS.txt", "SHA256SUMS", per_asset.as_str()];
    for candidate in candidates {
        if let Some(found) = assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(candidate))
        {
            return Some(found);
        }
    }
    None
}

/// Parse a GitHub release asset `digest` field of the form `"sha256:<64-hex>"`.
pub fn parse_github_digest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex_part = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))?;
    normalize_sha256_hex(hex_part)
}

/// Parse a `SHA256SUMS.txt` file and return the lowercase 64-char hex digest matching `asset_name`.
pub fn parse_sha256_from_sums(sums_text: &str, asset_name: &str) -> Option<String> {
    let target_basename = Path::new(asset_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(asset_name);

    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash_raw) = parts.next() else {
            continue;
        };
        let Some(file_raw) = parts.next() else {
            continue;
        };
        let Some(hash) = normalize_sha256_hex(hash_raw) else {
            continue;
        };
        // Strip GNU coreutils binary mode prefix `*` and optional `./`
        let file_clean = file_raw.trim_start_matches('*').trim_start_matches("./");
        let file_basename = Path::new(file_clean)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(file_clean);

        if file_clean == asset_name || file_basename == target_basename {
            return Some(hash);
        }
    }
    None
}

fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

/// Extract (if `.tar.gz`) and atomically install `downloaded_asset` over `target_exe`.
pub fn install_downloaded_asset(
    downloaded_asset: &Path,
    target_exe: &Path,
    target_os: &str,
    is_tar_gz: bool,
) -> Result<PathBuf> {
    let resolved_target = resolve_executable_path(target_exe);
    let target_dir = resolved_target.parent().ok_or_else(|| {
        anyhow!(
            "cannot determine parent directory of {}",
            resolved_target.display()
        )
    })?;

    let mut staged = TempFileBuilder::new()
        .prefix(".kbots-update-")
        .tempfile_in(target_dir)
        .with_context(|| format!("cannot create staging file in {}", target_dir.display()))?;

    if is_tar_gz {
        extract_binary_from_tar_gz(downloaded_asset, staged.as_file_mut(), target_os)?;
    } else {
        let mut src = File::open(downloaded_asset).with_context(|| {
            format!(
                "failed to open downloaded binary {}",
                downloaded_asset.display()
            )
        })?;
        let copied = io::copy(&mut src, staged.as_file_mut())
            .context("failed to copy downloaded binary to staging file")?;
        if copied == 0 {
            bail!("downloaded binary is empty");
        }
    }

    staged
        .as_file_mut()
        .flush()
        .context("failed to flush staged binary")?;

    apply_executable_permissions(staged.path(), &resolved_target)?;

    staged
        .as_file()
        .sync_all()
        .context("failed to sync staged binary to disk")?;

    replace_executable(staged, &resolved_target)?;

    Ok(resolved_target)
}

/// Extract the `kbots` executable from a `.tar.gz` archive into `dest`.
pub fn extract_binary_from_tar_gz<W: Write>(
    archive_path: &Path,
    dest: &mut W,
    target_os: &str,
) -> Result<u64> {
    let binary_name = expected_binary_name(target_os);
    let file = File::open(archive_path)
        .with_context(|| format!("failed to open archive {}", archive_path.display()))?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    let entries = archive
        .entries()
        .context("failed to read entries from .tar.gz archive")?;

    for entry in entries {
        let entry = entry.context("failed to read entry from .tar.gz archive")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }

        let entry_path = entry
            .path()
            .context("failed to read entry path in .tar.gz archive")?;

        if !is_safe_binary_archive_path(&entry_path, binary_name) {
            continue;
        }

        let mut limited = entry.take(MAX_ASSET_BYTES + 1);
        let copied = io::copy(&mut limited, dest)
            .context("failed to extract kbots binary from .tar.gz archive")?;

        if copied == 0 {
            bail!("extracted {binary_name} binary from archive is empty");
        }
        if copied > MAX_ASSET_BYTES {
            bail!(
                "extracted {binary_name} binary exceeds maximum allowed size ({MAX_ASSET_BYTES} bytes)"
            );
        }

        return Ok(copied);
    }

    bail!("release archive did not contain a regular '{binary_name}' executable entry")
}

fn is_safe_binary_archive_path(entry_path: &Path, expected_name: &str) -> bool {
    let mut normal_components = Vec::new();
    for comp in entry_path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => normal_components.push(part),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }

    // Accept `kbots` or `<top-dir>/kbots` only.
    if normal_components.is_empty() || normal_components.len() > 2 {
        return false;
    }

    normal_components
        .last()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name == expected_name)
}

#[cfg(unix)]
fn apply_executable_permissions(staged_path: &Path, existing_target: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(existing_target)
        .map(|m| m.permissions().mode() | 0o100)
        .unwrap_or(0o755);

    fs::set_permissions(staged_path, fs::Permissions::from_mode(mode)).with_context(|| {
        format!(
            "failed to set executable permissions on {}",
            staged_path.display()
        )
    })
}

#[cfg(not(unix))]
fn apply_executable_permissions(_staged_path: &Path, _existing_target: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn replace_executable(staged: tempfile::NamedTempFile, target_exe: &Path) -> Result<()> {
    staged.persist(target_exe).map_err(|err| {
        anyhow!(
            "failed to atomically replace {}: {}",
            target_exe.display(),
            err.error
        )
    })?;
    Ok(())
}

#[cfg(windows)]
fn replace_executable(staged: tempfile::NamedTempFile, target_exe: &Path) -> Result<()> {
    let backup_path = old_backup_path(target_exe);
    let _ = fs::remove_file(&backup_path);
    fs::rename(target_exe, &backup_path).with_context(|| {
        format!(
            "failed to move current executable {} to backup {}",
            target_exe.display(),
            backup_path.display()
        )
    })?;

    if let Err(err) = staged.persist(target_exe) {
        let _ = fs::rename(&backup_path, target_exe);
        bail!(
            "failed to move updated executable into {}: {}",
            target_exe.display(),
            err.error
        );
    }
    Ok(())
}

#[cfg(windows)]
fn old_backup_path(target_exe: &Path) -> PathBuf {
    let mut os_name = target_exe.as_os_str().to_os_string();
    os_name.push(".old");
    PathBuf::from(os_name)
}

#[cfg(windows)]
fn cleanup_stale_old_binary(target_exe: &Path) {
    let resolved = resolve_executable_path(target_exe);
    let backup = old_backup_path(&resolved);
    if backup.exists() {
        let _ = fs::remove_file(backup);
    }
}

#[cfg(not(windows))]
fn cleanup_stale_old_binary(_target_exe: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    fn make_asset(name: &str, digest: Option<&str>) -> GitHubAsset {
        GitHubAsset {
            name: name.to_string(),
            browser_download_url: format!("https://example.invalid/download/{name}"),
            digest: digest.map(str::to_string),
        }
    }

    fn build_tar_gz(entries: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
        let tmp = tempfile::NamedTempFile::new().expect("temp tar.gz");
        {
            let enc = GzEncoder::new(tmp.as_file(), Compression::default());
            let mut builder = tar::Builder::new(enc);
            for (path, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder
                    .append_data(&mut header, path, *data)
                    .expect("append tar entry");
            }
            let enc = builder.into_inner().expect("finish tar");
            enc.finish().expect("finish gzip");
        }
        tmp
    }

    #[test]
    fn parse_version_strips_v_prefix_and_compares_semver() {
        let v1_1 = parse_version("v1.1.0").unwrap();
        let v1_2 = parse_version("V1.2.0").unwrap();
        let v1_10 = parse_version("1.10.0").unwrap();

        assert!(v1_2 > v1_1);
        assert!(v1_10 > v1_2);
        assert_eq!(parse_version("1.1.0").unwrap(), v1_1);
        assert!(parse_version("not-a-version").is_err());
    }

    #[test]
    fn select_release_asset_matches_canonical_and_alias_names() {
        let assets = vec![
            make_asset("kbots-v1.2.0-linux-x86_64.tar.gz", None),
            make_asset("kbots-v1.2.0-darwin-arm64.tar.gz", None),
            make_asset("kbots-v1.2.0-windows-amd64.exe", None),
            make_asset("SHA256SUMS.txt", None),
        ];
        let v = Version::new(1, 2, 0);

        let (linux, is_tar) = select_release_asset("v1.2.0", &v, "linux", "x86_64", &assets)
            .expect("linux x86_64 match");
        assert_eq!(linux.name, "kbots-v1.2.0-linux-x86_64.tar.gz");
        assert!(is_tar);

        let (mac, is_tar) = select_release_asset("v1.2.0", &v, "macos", "aarch64", &assets)
            .expect("macos aarch64 alias match");
        assert_eq!(mac.name, "kbots-v1.2.0-darwin-arm64.tar.gz");
        assert!(is_tar);

        let (win, is_tar) = select_release_asset("v1.2.0", &v, "windows", "x86_64", &assets)
            .expect("windows raw binary match");
        assert_eq!(win.name, "kbots-v1.2.0-windows-amd64.exe");
        assert!(!is_tar);

        assert!(select_release_asset("v1.2.0", &v, "freebsd", "riscv64", &assets).is_none());
    }

    #[test]
    fn parse_sha256_sums_and_github_digest() {
        let hash = "5e405479a3e65d1768e4f1d0faba5d929bce3b9b613fd4bad446908568a7c9e5";
        let sums = format!(
            "# comment\n\
             {hash}  kbots-v1.1.0-linux-x86_64.tar.gz\n\
             aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa *./other.tar.gz\n"
        );

        assert_eq!(
            parse_sha256_from_sums(&sums, "kbots-v1.1.0-linux-x86_64.tar.gz").as_deref(),
            Some(hash)
        );
        assert_eq!(
            parse_sha256_from_sums(&sums, "other.tar.gz").as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(parse_sha256_from_sums(&sums, "missing.tar.gz"), None);

        assert_eq!(
            parse_github_digest(&format!("sha256:{}", hash.to_uppercase())).as_deref(),
            Some(hash)
        );
        assert_eq!(parse_github_digest("md5:1234"), None);
        assert_eq!(parse_github_digest("sha256:short"), None);
    }

    #[test]
    fn extract_binary_accepts_root_and_subdir_and_rejects_traversal() {
        let root_archive = build_tar_gz(&[("kbots", b"#!/bin/sh\necho root\n")]);
        let mut out = Vec::new();
        let n = extract_binary_from_tar_gz(root_archive.path(), &mut out, "linux").unwrap();
        assert_eq!(n as usize, out.len());
        assert_eq!(out, b"#!/bin/sh\necho root\n");

        let nested_archive = build_tar_gz(&[
            ("kbots-v1.2.0/README.md", b"docs"),
            ("kbots-v1.2.0/kbots", b"#!/bin/sh\necho nested\n"),
        ]);
        let mut out2 = Vec::new();
        extract_binary_from_tar_gz(nested_archive.path(), &mut out2, "linux").unwrap();
        assert_eq!(out2, b"#!/bin/sh\necho nested\n");

        // Path traversal entries must be ignored/rejected.
        assert!(!is_safe_binary_archive_path(Path::new("../kbots"), "kbots"));
        assert!(!is_safe_binary_archive_path(
            Path::new("/usr/bin/kbots"),
            "kbots"
        ));
        assert!(!is_safe_binary_archive_path(
            Path::new("a/b/kbots"),
            "kbots"
        ));
        assert!(is_safe_binary_archive_path(Path::new("./kbots"), "kbots"));
        assert!(is_safe_binary_archive_path(Path::new("dir/kbots"), "kbots"));
    }

    #[cfg(unix)]
    #[test]
    fn install_downloaded_asset_atomically_replaces_symlink_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let real_bin = dir.path().join("kbots-real");
        let link_bin = dir.path().join("kbots");

        fs::write(&real_bin, b"old-binary").unwrap();
        fs::set_permissions(&real_bin, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&real_bin, &link_bin).unwrap();

        let archive = build_tar_gz(&[("kbots", b"new-binary-v2")]);
        let installed = install_downloaded_asset(archive.path(), &link_bin, "linux", true).unwrap();

        assert_eq!(installed, fs::canonicalize(&real_bin).unwrap());
        assert!(
            fs::symlink_metadata(&link_bin)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&real_bin).unwrap(), b"new-binary-v2");
        assert_eq!(fs::read(&link_bin).unwrap(), b"new-binary-v2");
        let mode = fs::metadata(&real_bin).unwrap().permissions().mode();
        assert_ne!(mode & 0o100, 0, "installed binary must be executable");
    }
}
