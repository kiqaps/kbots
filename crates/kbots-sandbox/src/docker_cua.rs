use std::collections::{BTreeMap, HashMap};
use std::error::Error as StdError;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use bollard::Docker;
use bollard::container::{
    Config as ContainerConfig, CreateContainerOptions, ListContainersOptions,
    RemoveContainerOptions, StartContainerOptions, StopContainerOptions,
};
use bollard::errors::Error as BollardError;
use bollard::exec::{CreateExecOptions, ResizeExecOptions, StartExecOptions, StartExecResults};
use bollard::image::CreateImageOptions;
use bollard::models::{HostConfig, PortBinding};
use bollard::volume::CreateVolumeOptions;
use futures::StreamExt;
use kbots_core::{
    CoreError, DEFAULT_CUA_IMAGE_AMD64, DEFAULT_CUA_IMAGE_ARM64, DEFAULT_CUA_PORT,
    DEFAULT_CUA_WORKSPACE_DIR, DesktopInput, ExecOutput, FileEntry, PtyInput, PtyStream, Result,
    SandboxHandle, SandboxHealth, SandboxKind, SandboxProvider, SandboxSpec, SandboxState,
};
use kbots_emulators::StreamableHttpMcpClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use utoipa::ToSchema;

const MAX_SANDBOX_FILE_BYTES: usize = 10 * 1024 * 1024; // 10 MiB
const CUA_IMAGE_TAG: &str = "ghcr.io/trycua/linux:24.04";
const DEFAULT_UNIX_DOCKER_SOCKET: &str = "/var/run/docker.sock";
const DOCKER_CLIENT_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SandboxSystemProbe {
    pub docker_available: bool,
    pub docker_version: Option<String>,
    pub docker_endpoint: Option<String>,
    pub cua_image_present: bool,
    pub default_image: String,
    pub emulator_available: bool,
    pub message: Option<String>,
    #[serde(default)]
    pub pull_in_progress: bool,
    #[serde(default)]
    pub pull_status: Option<String>,
    #[serde(default)]
    pub pull_progress_pct: Option<u8>,
    #[serde(default)]
    pub pull_error: Option<String>,
    #[serde(default = "default_idle_timeout_secs_value")]
    pub default_idle_timeout_secs: u64,
}

fn default_idle_timeout_secs_value() -> u64 {
    crate::DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS
}

#[derive(Debug, Clone, Default)]
struct ImagePullSnapshot {
    in_progress: bool,
    status: Option<String>,
    progress_pct: Option<u8>,
    error: Option<String>,
}

type PullOutcome = std::result::Result<(), String>;
type PullKey = (String, String);

struct InFlightPull {
    done_rx: watch::Receiver<Option<PullOutcome>>,
}

#[derive(Default)]
struct PullTrackerInner {
    snapshots: HashMap<PullKey, ImagePullSnapshot>,
    in_flight: HashMap<PullKey, InFlightPull>,
}

/// Deduplicates concurrent Docker image pulls per `(endpoint_uri, image)` and
/// tracks live progress so `/api/system/sandboxes` can report pull status.
#[derive(Default)]
struct ImagePullTracker {
    inner: StdMutex<PullTrackerInner>,
}

fn global_pull_tracker() -> Arc<ImagePullTracker> {
    static TRACKER: OnceLock<Arc<ImagePullTracker>> = OnceLock::new();
    TRACKER
        .get_or_init(|| Arc::new(ImagePullTracker::default()))
        .clone()
}

impl ImagePullTracker {
    fn snapshot_for(&self, endpoint_uri: &str, candidates: &[&str]) -> Option<ImagePullSnapshot> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Prefer any actively running pull among candidates
        for img in candidates {
            if let Some(snap) = guard
                .snapshots
                .get(&(endpoint_uri.to_string(), (*img).to_string()))
                && snap.in_progress
            {
                return Some(snap.clone());
            }
        }
        // Otherwise return the first recorded snapshot
        for img in candidates {
            if let Some(snap) = guard
                .snapshots
                .get(&(endpoint_uri.to_string(), (*img).to_string()))
            {
                return Some(snap.clone());
            }
        }
        None
    }

    fn clear_snapshot(&self, endpoint_uri: &str, image: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .snapshots
            .remove(&(endpoint_uri.to_string(), image.to_string()));
    }

    fn update_progress(&self, key: &PullKey, status: Option<String>, progress_pct: Option<u8>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.snapshots.entry(key.clone()).or_default();
        entry.in_progress = true;
        if let Some(s) = status {
            entry.status = Some(s);
        }
        if let Some(p) = progress_pct {
            entry.progress_pct = Some(p);
        }
        entry.error = None;
    }

    /// Starts pulling `image` on `endpoint` if not already in flight, returning a
    /// `watch::Receiver` that resolves when the pull finishes.
    fn start_or_join_pull(
        self: &Arc<Self>,
        docker: Docker,
        endpoint: DockerEndpoint,
        image: String,
    ) -> watch::Receiver<Option<PullOutcome>> {
        let key = (endpoint.display_uri(), image.clone());
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(in_flight) = guard.in_flight.get(&key) {
            return in_flight.done_rx.clone();
        }

        let (done_tx, done_rx) = watch::channel(None);
        guard.in_flight.insert(
            key.clone(),
            InFlightPull {
                done_rx: done_rx.clone(),
            },
        );
        guard.snapshots.insert(
            key.clone(),
            ImagePullSnapshot {
                in_progress: true,
                status: Some(format!("Starting pull for {image}...")),
                progress_pct: Some(0),
                error: None,
            },
        );
        drop(guard);

        let tracker = self.clone();
        tokio::spawn(async move {
            let result = run_docker_image_pull(&docker, &endpoint, &image, &tracker, &key).await;
            let outcome: PullOutcome = match &result {
                Ok(()) => Ok(()),
                Err(e) => Err(unwrap_sandbox_message_ref(e)),
            };
            {
                let mut g = tracker.inner.lock().unwrap_or_else(|e| e.into_inner());
                g.in_flight.remove(&key);
                let snap = match &outcome {
                    Ok(()) => ImagePullSnapshot {
                        in_progress: false,
                        status: Some(format!("Pulled {image}")),
                        progress_pct: Some(100),
                        error: None,
                    },
                    Err(msg) => ImagePullSnapshot {
                        in_progress: false,
                        status: Some("Pull failed".to_string()),
                        progress_pct: None,
                        error: Some(msg.clone()),
                    },
                };
                g.snapshots.insert(key, snap);
            }
            let _ = done_tx.send(Some(outcome));
        });

        done_rx
    }

    async fn pull_and_wait(
        self: &Arc<Self>,
        docker: Docker,
        endpoint: DockerEndpoint,
        image: String,
    ) -> Result<()> {
        let mut rx = self.start_or_join_pull(docker, endpoint, image);
        loop {
            if let Some(outcome) = rx.borrow().clone() {
                return match outcome {
                    Ok(()) => Ok(()),
                    Err(msg) => Err(CoreError::Sandbox(msg)),
                };
            }
            if rx.changed().await.is_err() {
                return Err(CoreError::Sandbox(
                    "Docker image pull task terminated unexpectedly".to_string(),
                ));
            }
        }
    }
}

/// Splits a Docker/OCI image reference into `(from_image, tag)` query parameters
/// for Docker Engine's `POST /images/create` API.
///
/// Always returns a non-empty `tag` (explicit digest, explicit tag, or `"latest"`)
/// so Docker never defaults to pulling all tags of a repository.
pub fn parse_image_pull_ref(image: &str) -> (String, String) {
    let trimmed = image.trim();
    if let Some((before_digest, digest)) = trimmed.split_once('@') {
        let repo = strip_image_tag(before_digest);
        return (repo.to_string(), digest.to_string());
    }
    let last_slash = trimmed.rfind('/');
    let last_colon = trimmed.rfind(':');
    match (last_slash, last_colon) {
        (Some(s), Some(c)) if c > s => (trimmed[..c].to_string(), trimmed[c + 1..].to_string()),
        (None, Some(c)) => (trimmed[..c].to_string(), trimmed[c + 1..].to_string()),
        _ => (trimmed.to_string(), "latest".to_string()),
    }
}

fn strip_image_tag(name: &str) -> &str {
    let last_slash = name.rfind('/');
    let last_colon = name.rfind(':');
    match (last_slash, last_colon) {
        (Some(s), Some(c)) if c > s => &name[..c],
        (None, Some(c)) => &name[..c],
        _ => name,
    }
}

fn compute_pull_progress_pct(layers: &HashMap<String, (u64, u64)>) -> Option<u8> {
    if layers.is_empty() {
        return None;
    }
    let mut current_sum: u128 = 0;
    let mut total_sum: u128 = 0;
    for &(cur, tot) in layers.values() {
        current_sum += cur as u128;
        total_sum += tot as u128;
    }
    if total_sum == 0 {
        return None;
    }
    let pct = ((current_sum * 100) / total_sum).min(99) as u8;
    Some(pct)
}

fn is_manifest_not_found_error(err: &CoreError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("manifest unknown") || lower.contains("not found") || lower.contains("http 404")
}

async fn run_docker_image_pull(
    docker: &Docker,
    endpoint: &DockerEndpoint,
    image: &str,
    tracker: &ImagePullTracker,
    key: &PullKey,
) -> Result<()> {
    let (from_image, tag) = parse_image_pull_ref(image);
    tracing::info!(
        image = %image,
        from_image = %from_image,
        tag = %tag,
        endpoint = %endpoint.display_uri(),
        "pulling Docker Cua sandbox image"
    );

    let mut stream = docker.create_image(
        Some(CreateImageOptions {
            from_image,
            tag,
            ..Default::default()
        }),
        None,
        None,
    );

    // Track per-layer progress across download (first half) and extract (second half).
    let mut layers: HashMap<String, (u64, u64)> = HashMap::new();
    let mut last_logged_pct: Option<u8> = None;

    while let Some(item) = stream.next().await {
        match item {
            Ok(info) => {
                if let Some(err_msg) = info
                    .error
                    .or_else(|| info.error_detail.and_then(|d| d.message))
                    .filter(|s| !s.trim().is_empty())
                {
                    return Err(format_docker_error(
                        "pull_image",
                        endpoint,
                        &BollardError::DockerStreamError { error: err_msg },
                    ));
                }

                let status_str = info.status.as_deref().unwrap_or("");
                if let Some(layer_id) = info.id.as_deref() {
                    if let Some(detail) = info.progress_detail {
                        let current = detail.current.unwrap_or(0).max(0) as u64;
                        let total = detail.total.unwrap_or(0).max(0) as u64;
                        if total > 0 {
                            let scaled_total = total.saturating_mul(2);
                            let entry = layers
                                .entry(layer_id.to_string())
                                .or_insert((0, scaled_total));
                            entry.1 = scaled_total;
                            let scaled_cur = if status_str.eq_ignore_ascii_case("Extracting") {
                                total.saturating_add(current.min(total))
                            } else {
                                current.min(total)
                            };
                            entry.0 = entry.0.max(scaled_cur).min(scaled_total);
                        }
                    } else if status_str.eq_ignore_ascii_case("Download complete") {
                        if let Some(entry) = layers.get_mut(layer_id) {
                            entry.0 = entry.0.max(entry.1 / 2);
                        }
                    } else if status_str.eq_ignore_ascii_case("Pull complete")
                        || status_str.eq_ignore_ascii_case("Already exists")
                    {
                        let entry = layers.entry(layer_id.to_string()).or_insert((1, 1));
                        entry.0 = entry.1.max(1);
                        entry.1 = entry.1.max(1);
                    }
                }

                let pct = compute_pull_progress_pct(&layers);
                let display_status = if !status_str.is_empty() {
                    if let Some(ref prog) = info.progress
                        && !prog.trim().is_empty()
                    {
                        format!("{status_str} {}", prog.trim())
                    } else if let Some(ref id) = info.id
                        && !id.trim().is_empty()
                    {
                        format!("{status_str} ({id})")
                    } else {
                        status_str.to_string()
                    }
                } else {
                    String::new()
                };

                if let Some(p) = pct
                    && last_logged_pct.is_none_or(|prev| p >= prev.saturating_add(10))
                {
                    last_logged_pct = Some(p);
                    tracing::info!(
                        image = %image,
                        progress_pct = p,
                        status = %status_str,
                        "Docker Cua image pull progress"
                    );
                }

                if !display_status.is_empty() || pct.is_some() {
                    tracker.update_progress(
                        key,
                        if display_status.is_empty() {
                            None
                        } else {
                            Some(display_status)
                        },
                        pct,
                    );
                }
            }
            Err(e) => {
                return Err(format_docker_error("pull_image", endpoint, &e));
            }
        }
    }

    tracing::info!(
        image = %image,
        endpoint = %endpoint.display_uri(),
        "Docker Cua sandbox image pull complete"
    );
    Ok(())
}

/// Environment inputs used to discover the Docker daemon endpoint.
/// Separated from `std::env` so discovery can be unit-tested deterministically.
#[derive(Debug, Clone, Default)]
pub struct DockerDiscoveryEnv {
    pub docker_host: Option<String>,
    pub docker_context: Option<String>,
    pub docker_config_dir: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub xdg_runtime_dir: Option<PathBuf>,
    pub default_unix_socket: Option<PathBuf>,
}

impl DockerDiscoveryEnv {
    pub fn from_process_env() -> Self {
        Self {
            docker_host: non_empty_env("DOCKER_HOST"),
            docker_context: non_empty_env("DOCKER_CONTEXT"),
            docker_config_dir: non_empty_env("DOCKER_CONFIG").map(PathBuf::from),
            home_dir: non_empty_env("HOME").map(PathBuf::from),
            xdg_runtime_dir: non_empty_env("XDG_RUNTIME_DIR").map(PathBuf::from),
            default_unix_socket: Some(PathBuf::from(DEFAULT_UNIX_DOCKER_SOCKET)),
        }
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// A resolved Docker daemon connection endpoint along with where it was discovered from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerEndpoint {
    Unix { path: PathBuf, source: String },
    Http { url: String, source: String },
}

impl DockerEndpoint {
    pub fn parse(raw: &str, source: impl Into<String>) -> Result<Self> {
        let source = source.into();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Sandbox(format!(
                "Empty Docker endpoint configured via {source}. Set DOCKER_HOST to a unix://, tcp://, or http:// URI, or switch this bot's sandbox provider to 'emulator_cua'."
            )));
        }

        if let Some(rest) = trimmed.strip_prefix("unix://") {
            if rest.is_empty() {
                return Err(CoreError::Sandbox(format!(
                    "Invalid Docker Unix socket URI '{trimmed}' ({source}): socket path is empty."
                )));
            }
            return Ok(Self::Unix {
                path: PathBuf::from(rest),
                source,
            });
        }

        if trimmed.starts_with('/') {
            return Ok(Self::Unix {
                path: PathBuf::from(trimmed),
                source,
            });
        }

        if trimmed.starts_with("tcp://") || trimmed.starts_with("http://") {
            return Ok(Self::Http {
                url: trimmed.to_string(),
                source,
            });
        }

        if trimmed.starts_with("https://") {
            return Err(CoreError::Sandbox(format!(
                "Unsupported Docker endpoint '{trimmed}' ({source}): HTTPS/TLS Docker endpoints are not currently supported. Use a Unix socket (unix://...) or HTTP/TCP endpoint (http://... / tcp://...), or switch this bot's sandbox provider to 'emulator_cua'."
            )));
        }

        Err(CoreError::Sandbox(format!(
            "Unsupported Docker endpoint '{trimmed}' ({source}): expected a unix://, tcp://, or http:// URI, or switch this bot's sandbox provider to 'emulator_cua'."
        )))
    }

    pub fn display_uri(&self) -> String {
        match self {
            Self::Unix { path, .. } => format!("unix://{}", path.display()),
            Self::Http { url, .. } => url.clone(),
        }
    }

    pub fn source(&self) -> &str {
        match self {
            Self::Unix { source, .. } | Self::Http { source, .. } => source,
        }
    }
}

fn resolve_docker_cli_context_host(env: &DockerDiscoveryEnv) -> Option<(String, String)> {
    let config_dir = env
        .docker_config_dir
        .clone()
        .or_else(|| env.home_dir.as_ref().map(|h| h.join(".docker")))?;

    let context_name = if let Some(ctx) = env
        .docker_context
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if ctx == "default" {
            return None;
        }
        ctx.to_string()
    } else {
        let cfg_bytes = std::fs::read(config_dir.join("config.json")).ok()?;
        let cfg: Value = serde_json::from_slice(&cfg_bytes).ok()?;
        let ctx = cfg
            .get("currentContext")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default")?;
        ctx.to_string()
    };

    let meta_root = config_dir.join("contexts").join("meta");
    let digest = hex::encode(Sha256::digest(context_name.as_bytes()));
    let direct_meta = meta_root.join(&digest).join("meta.json");

    if let Some(host) = read_context_meta_host(&direct_meta, None) {
        return Some((context_name, host));
    }

    // Fallback scan in case metadata directory uses a different naming convention
    if let Ok(entries) = std::fs::read_dir(&meta_root) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("meta.json");
            if let Some(host) = read_context_meta_host(&candidate, Some(&context_name)) {
                return Some((context_name, host));
            }
        }
    }

    None
}

fn read_context_meta_host(meta_path: &Path, expected_name: Option<&str>) -> Option<String> {
    let bytes = std::fs::read(meta_path).ok()?;
    let json: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(expected) = expected_name
        && json.get("Name").and_then(|v| v.as_str()) != Some(expected)
    {
        return None;
    }
    json.pointer("/Endpoints/docker/Host")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// Discovers the Docker daemon endpoint following standard Docker precedence:
/// 1. `DOCKER_HOST` environment variable (Unix socket, `tcp://`, or `http://`)
/// 2. Active Docker CLI context (`DOCKER_CONTEXT` or `~/.docker/config.json` `currentContext`)
/// 3. Rootless Docker socket (`$XDG_RUNTIME_DIR/docker.sock`) when present
/// 4. Default Unix socket (`/var/run/docker.sock`) when present
pub fn discover_docker_endpoint(env: &DockerDiscoveryEnv) -> Result<DockerEndpoint> {
    if let Some(host) = env
        .docker_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return DockerEndpoint::parse(host, "DOCKER_HOST");
    }

    if let Some((ctx_name, host)) = resolve_docker_cli_context_host(env) {
        return DockerEndpoint::parse(&host, format!("Docker CLI context '{ctx_name}'"));
    }

    let mut checked = Vec::new();

    if let Some(xdg) = &env.xdg_runtime_dir {
        let rootless = xdg.join("docker.sock");
        checked.push(format!("unix://{}", rootless.display()));
        if rootless.exists() {
            return Ok(DockerEndpoint::Unix {
                path: rootless,
                source: "rootless Docker socket ($XDG_RUNTIME_DIR/docker.sock)".to_string(),
            });
        }
    }

    let default_sock = env
        .default_unix_socket
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_UNIX_DOCKER_SOCKET));
    checked.push(format!("unix://{}", default_sock.display()));
    if default_sock.exists() {
        return Ok(DockerEndpoint::Unix {
            path: default_sock,
            source: "default Docker socket".to_string(),
        });
    }

    Err(CoreError::Sandbox(format!(
        "No Docker daemon socket found (checked {}). Start the Docker daemon (or Docker Desktop / Colima / rootless Docker), set DOCKER_HOST, disable Bot Computer ('none'), or switch this bot's sandbox provider to 'emulator_cua' (no Docker required).",
        checked.join(", ")
    )))
}

fn connect_docker_endpoint(endpoint: &DockerEndpoint) -> Result<Docker> {
    match endpoint {
        DockerEndpoint::Unix { path, source } => {
            if !path.exists() {
                return Err(CoreError::Sandbox(format!(
                    "Docker socket not found at unix://{} ({source}). Start the Docker daemon (or Docker Desktop / Colima / rootless Docker), check DOCKER_HOST, or switch this bot's sandbox provider to 'emulator_cua' (no Docker required).",
                    path.display()
                )));
            }
            #[cfg(unix)]
            {
                let path_str = path.to_string_lossy();
                Docker::connect_with_unix(
                    &path_str,
                    DOCKER_CLIENT_TIMEOUT_SECS,
                    bollard::API_DEFAULT_VERSION,
                )
                .map_err(|e| format_docker_error("connect", endpoint, &e))
            }
            #[cfg(not(unix))]
            {
                Err(CoreError::Sandbox(format!(
                    "Unix Docker socket unix://{} ({source}) is not supported on this platform. Configure DOCKER_HOST or switch this bot's sandbox provider to 'emulator_cua'.",
                    path.display()
                )))
            }
        }
        DockerEndpoint::Http { url, .. } => Docker::connect_with_http(
            url,
            DOCKER_CLIENT_TIMEOUT_SECS,
            bollard::API_DEFAULT_VERSION,
        )
        .map_err(|e| format_docker_error("connect", endpoint, &e)),
    }
}

pub fn is_docker_not_found(err: &BollardError) -> bool {
    matches!(
        err,
        BollardError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

fn is_docker_conflict(err: &BollardError) -> bool {
    matches!(
        err,
        BollardError::DockerResponseServerError {
            status_code: 409,
            ..
        }
    )
}

/// Walks the `std::error::Error::source()` chain to extract the deepest root cause
/// and any underlying `std::io::ErrorKind` (e.g. `PermissionDenied`, `ConnectionRefused`).
fn inspect_error_chain(err: &(dyn StdError + 'static)) -> (Option<ErrorKind>, String) {
    let mut io_kind: Option<ErrorKind> = None;
    let mut io_msg: Option<String> = None;
    let mut deepest_non_generic: Option<String> = None;
    let mut cur: Option<&(dyn StdError + 'static)> = Some(err);

    while let Some(e) = cur {
        if let Some(io_err) = e.downcast_ref::<std::io::Error>() {
            io_kind = Some(io_err.kind());
            io_msg = Some(io_err.to_string());
        }
        let msg = e.to_string();
        if !msg.is_empty()
            && !msg.starts_with("Error in the hyper legacy client:")
            && msg != "client error (Connect)"
        {
            deepest_non_generic = Some(msg);
        }
        cur = e.source();
    }

    let detail = io_msg
        .or(deepest_non_generic)
        .unwrap_or_else(|| "connection failed".to_string());
    (io_kind, detail)
}

/// Formats a `bollard` error into a clear, actionable user-facing message that includes
/// the attempted endpoint, underlying OS/API cause, and remediation steps.
pub fn format_docker_error_message(
    operation: &str,
    endpoint: &DockerEndpoint,
    err: &BollardError,
) -> String {
    let uri = endpoint.display_uri();
    let src = endpoint.source();

    match err {
        BollardError::SocketNotFoundError(_) => format!(
            "Docker socket not found at {uri} ({src}). Start the Docker daemon (or Docker Desktop / Colima / rootless Docker), set DOCKER_HOST, or switch this bot's sandbox provider to 'emulator_cua' (no Docker required)."
        ),
        BollardError::DockerStreamError { error } => {
            if operation == "pull_image" {
                format!(
                    "Failed to pull Docker image on {uri}: {error}. Check internet/registry access (or run `docker pull {CUA_IMAGE_TAG}` manually), or switch this bot's sandbox provider to 'emulator_cua'."
                )
            } else {
                format!("Docker stream error during {operation} ({uri}): {error}")
            }
        }
        BollardError::DockerResponseServerError {
            status_code,
            message,
        } if operation == "pull_image" => {
            format!(
                "Failed to pull Docker image on {uri} (HTTP {status_code}): {message}. Check the image name and registry access (or run `docker pull {CUA_IMAGE_TAG}` manually), or switch this bot's sandbox provider to 'emulator_cua'."
            )
        }
        BollardError::DockerResponseServerError {
            status_code: 404,
            message,
        } if operation == "create_container"
            || message.to_ascii_lowercase().contains("no such image") =>
        {
            format!(
                "Docker image not found on {uri}: {message}. Verify the image name and registry access (or run `docker pull {CUA_IMAGE_TAG}` manually), or switch this bot's sandbox provider to 'emulator_cua'."
            )
        }
        BollardError::DockerResponseServerError {
            status_code,
            message,
        } => format!("Docker API error during {operation} ({uri}, HTTP {status_code}): {message}"),
        BollardError::RequestTimeoutError => format!(
            "Timed out communicating with Docker daemon at {uri} ({src}) during {operation}. Verify the Docker daemon is responsive, check DOCKER_HOST, or switch this bot's sandbox provider to 'emulator_cua'."
        ),
        BollardError::HyperLegacyError { err: hyper_err } => {
            let (io_kind, detail) = inspect_error_chain(hyper_err);
            format_transport_error(operation, &uri, src, io_kind, &detail)
        }
        BollardError::IOError { err: io_err } => format_transport_error(
            operation,
            &uri,
            src,
            Some(io_err.kind()),
            &io_err.to_string(),
        ),
        BollardError::HyperResponseError { err: hyper_err } => {
            let (io_kind, detail) = inspect_error_chain(hyper_err);
            format_transport_error(operation, &uri, src, io_kind, &detail)
        }
        other => {
            let (io_kind, detail) = inspect_error_chain(other);
            if io_kind.is_some() {
                format_transport_error(operation, &uri, src, io_kind, &detail)
            } else {
                format!("Docker {operation} failed at {uri} ({src}): {detail}")
            }
        }
    }
}

fn format_transport_error(
    operation: &str,
    uri: &str,
    source: &str,
    io_kind: Option<ErrorKind>,
    detail: &str,
) -> String {
    let lower = detail.to_ascii_lowercase();
    if io_kind == Some(ErrorKind::PermissionDenied) || lower.contains("permission denied") {
        format!(
            "Cannot connect to Docker daemon at {uri} ({source}): {detail}. Check socket permissions or add your user to the 'docker' group (then log out and back in), use rootless Docker, set DOCKER_HOST, disable Bot Computer ('none'), or switch this bot's sandbox provider to 'emulator_cua' (no Docker required)."
        )
    } else if io_kind == Some(ErrorKind::ConnectionRefused) || lower.contains("connection refused")
    {
        format!(
            "Cannot connect to Docker daemon at {uri} ({source}): {detail}. Start the Docker daemon (e.g. `sudo systemctl start docker`, Docker Desktop, or Colima), verify DOCKER_HOST, disable Bot Computer ('none'), or switch this bot's sandbox provider to 'emulator_cua' (no Docker required)."
        )
    } else if io_kind == Some(ErrorKind::NotFound) || lower.contains("no such file or directory") {
        format!(
            "Docker socket not found at {uri} ({source}): {detail}. Start the Docker daemon (or Docker Desktop / Colima / rootless Docker), configure DOCKER_HOST, or switch this bot's sandbox provider to 'emulator_cua' (no Docker required)."
        )
    } else {
        format!(
            "Cannot connect to Docker daemon at {uri} ({source}) during {operation}: {detail}. Verify the Docker daemon is running and reachable, check DOCKER_HOST, or switch this bot's sandbox provider to 'emulator_cua' (no Docker required)."
        )
    }
}

pub fn format_docker_error(
    operation: &str,
    endpoint: &DockerEndpoint,
    err: &BollardError,
) -> CoreError {
    CoreError::Sandbox(format_docker_error_message(operation, endpoint, err))
}

fn unwrap_sandbox_message(err: CoreError) -> String {
    match err {
        CoreError::Sandbox(msg) => msg,
        other => other.to_string(),
    }
}

fn unwrap_sandbox_message_ref(err: &CoreError) -> String {
    match err {
        CoreError::Sandbox(msg) => msg.clone(),
        other => other.to_string(),
    }
}

fn is_no_such_image_error(err: &BollardError) -> bool {
    matches!(
        err,
        BollardError::DockerResponseServerError {
            status_code: 404,
            message,
        } if message.to_ascii_lowercase().contains("no such image")
    )
}

pub fn default_pinned_cua_image() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        DEFAULT_CUA_IMAGE_ARM64
    } else {
        DEFAULT_CUA_IMAGE_AMD64
    }
}

/// Pure, unit-testable container spec builder enforcing all ADR-004 / SPEC-003 security invariants:
/// - `3211/tcp` bound strictly to `127.0.0.1` ephemeral port (never `0.0.0.0`)
/// - Persistent volume mounted at `/home/cua/workspace`
/// - `ShmSize = 1 GiB`, `no-new-privileges:true`, optional memory/CPU caps
/// - Labels `kbots.managed=true`, `kbots.workspace_id`, `kbots.bot_id`
pub fn build_cua_container_config(spec: &SandboxSpec, image: &str) -> ContainerConfig<String> {
    let mut labels = HashMap::new();
    labels.insert("kbots.managed".to_string(), "true".to_string());
    labels.insert("kbots.workspace_id".to_string(), spec.workspace_id.clone());
    labels.insert("kbots.bot_id".to_string(), spec.bot_id.clone());

    let port_key = format!("{DEFAULT_CUA_PORT}/tcp");
    let mut exposed_ports = HashMap::new();
    exposed_ports.insert(port_key.clone(), HashMap::new());

    let mut port_bindings = HashMap::new();
    port_bindings.insert(
        port_key,
        Some(vec![PortBinding {
            host_ip: Some("127.0.0.1".to_string()),
            host_port: Some("0".to_string()),
        }]),
    );

    let host_config = HostConfig {
        binds: Some(vec![format!(
            "{}:{DEFAULT_CUA_WORKSPACE_DIR}",
            spec.volume_name
        )]),
        port_bindings: Some(port_bindings),
        shm_size: Some(1024 * 1024 * 1024), // 1 GiB
        memory: spec.memory_mb.map(|mb| (mb * 1024 * 1024) as i64),
        nano_cpus: spec.cpu_cores.map(|c| (c * 1_000_000_000.0) as i64),
        security_opt: Some(vec!["no-new-privileges:true".to_string()]),
        ..Default::default()
    };

    ContainerConfig {
        image: Some(image.to_string()),
        env: Some(vec![format!("CUA_ENV_TOKEN={}", spec.cua_env_token)]),
        labels: Some(labels),
        exposed_ports: Some(exposed_ports),
        host_config: Some(host_config),
        ..Default::default()
    }
}

pub fn validate_workspace_relative_path(path: &str) -> Result<String> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == "/"
        || trimmed == DEFAULT_CUA_WORKSPACE_DIR
    {
        return Ok(String::new());
    }
    let stripped = trimmed
        .strip_prefix(&format!("{DEFAULT_CUA_WORKSPACE_DIR}/"))
        .or_else(|| trimmed.strip_prefix(DEFAULT_CUA_WORKSPACE_DIR))
        .unwrap_or(trimmed);
    if stripped.starts_with('/') {
        return Err(CoreError::Forbidden(format!(
            "path '{path}' escapes {DEFAULT_CUA_WORKSPACE_DIR}"
        )));
    }
    let mut clean_parts = Vec::new();
    for part in stripped.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(CoreError::Forbidden(format!(
                    "path traversal rejected for '{path}'"
                )));
            }
            seg => clean_parts.push(seg),
        }
    }
    Ok(clean_parts.join("/"))
}

enum DockerBackend {
    Fixed {
        docker: Docker,
        endpoint: DockerEndpoint,
    },
    Auto,
}

struct CachedDockerMcpClient {
    mcp_url: String,
    cua_env_token: String,
    client: StreamableHttpMcpClient,
}

type DockerMcpSlot = Arc<AsyncMutex<Option<CachedDockerMcpClient>>>;

pub struct DockerCuaProvider {
    backend: DockerBackend,
    http: reqwest::Client,
    pull_tracker: Arc<ImagePullTracker>,
    mcp_clients: AsyncMutex<HashMap<String, DockerMcpSlot>>,
}

impl DockerCuaProvider {
    fn build_http_client() -> Result<reqwest::Client> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| CoreError::Sandbox(format!("failed to build HTTP client: {e}")))
    }

    pub fn connect_local() -> Result<Self> {
        Self::connect_with_env(&DockerDiscoveryEnv::from_process_env())
    }

    pub fn connect_with_env(env: &DockerDiscoveryEnv) -> Result<Self> {
        let endpoint = discover_docker_endpoint(env)?;
        let docker = connect_docker_endpoint(&endpoint)?;
        let http = Self::build_http_client()?;
        Ok(Self {
            backend: DockerBackend::Fixed { docker, endpoint },
            http,
            pull_tracker: global_pull_tracker(),
            mcp_clients: AsyncMutex::new(HashMap::new()),
        })
    }

    pub fn connect_endpoint(endpoint: DockerEndpoint) -> Result<Self> {
        let docker = connect_docker_endpoint(&endpoint)?;
        let http = Self::build_http_client()?;
        Ok(Self {
            backend: DockerBackend::Fixed { docker, endpoint },
            http,
            pull_tracker: Arc::new(ImagePullTracker::default()),
            mcp_clients: AsyncMutex::new(HashMap::new()),
        })
    }

    /// Creates a provider that resolves the Docker endpoint dynamically on demand.
    /// This allows starting `kbots serve` before Docker is running and surfaces
    /// clear endpoint discovery diagnostics if Docker is unavailable when a bot starts.
    pub fn new_auto() -> Result<Self> {
        let http = Self::build_http_client()?;
        Ok(Self {
            backend: DockerBackend::Auto,
            http,
            pull_tracker: global_pull_tracker(),
            mcp_clients: AsyncMutex::new(HashMap::new()),
        })
    }

    fn resolve_client(&self) -> Result<(Docker, DockerEndpoint)> {
        match &self.backend {
            DockerBackend::Fixed { docker, endpoint } => Ok((docker.clone(), endpoint.clone())),
            DockerBackend::Auto => {
                let endpoint = discover_docker_endpoint(&DockerDiscoveryEnv::from_process_env())?;
                let docker = connect_docker_endpoint(&endpoint)?;
                Ok((docker, endpoint))
            }
        }
    }

    pub async fn probe_system() -> SandboxSystemProbe {
        Self::probe_system_with_env(&DockerDiscoveryEnv::from_process_env()).await
    }

    pub async fn probe_system_with_env(env: &DockerDiscoveryEnv) -> SandboxSystemProbe {
        Self::probe_system_with_env_and_tracker(env, &global_pull_tracker()).await
    }

    async fn probe_system_with_env_and_tracker(
        env: &DockerDiscoveryEnv,
        tracker: &ImagePullTracker,
    ) -> SandboxSystemProbe {
        let custom_env_image = non_empty_env("KBOTS_CUA_IMAGE");
        let default_image = custom_env_image
            .clone()
            .unwrap_or_else(|| default_pinned_cua_image().to_string());

        let endpoint = match discover_docker_endpoint(env) {
            Ok(ep) => ep,
            Err(e) => {
                return SandboxSystemProbe {
                    docker_available: false,
                    docker_version: None,
                    docker_endpoint: None,
                    cua_image_present: false,
                    default_image,
                    emulator_available: true,
                    message: Some(unwrap_sandbox_message(e)),
                    pull_in_progress: false,
                    pull_status: None,
                    pull_progress_pct: None,
                    pull_error: None,
                    default_idle_timeout_secs: crate::DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS,
                };
            }
        };

        let endpoint_uri = endpoint.display_uri();
        let docker = match connect_docker_endpoint(&endpoint) {
            Ok(d) => d,
            Err(e) => {
                return SandboxSystemProbe {
                    docker_available: false,
                    docker_version: None,
                    docker_endpoint: Some(endpoint_uri),
                    cua_image_present: false,
                    default_image,
                    emulator_available: true,
                    message: Some(unwrap_sandbox_message(e)),
                    pull_in_progress: false,
                    pull_status: None,
                    pull_progress_pct: None,
                    pull_error: None,
                    default_idle_timeout_secs: crate::DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS,
                };
            }
        };

        let ver = match docker.version().await {
            Ok(v) => v.version,
            Err(e) => {
                return SandboxSystemProbe {
                    docker_available: false,
                    docker_version: None,
                    docker_endpoint: Some(endpoint_uri),
                    cua_image_present: false,
                    default_image,
                    emulator_available: true,
                    message: Some(format_docker_error_message("version", &endpoint, &e)),
                    pull_in_progress: false,
                    pull_status: None,
                    pull_progress_pct: None,
                    pull_error: None,
                    default_idle_timeout_secs: crate::DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS,
                };
            }
        };

        let img_present = if custom_env_image.is_some() {
            docker.inspect_image(&default_image).await.is_ok()
        } else {
            docker.inspect_image(&default_image).await.is_ok()
                || docker.inspect_image(CUA_IMAGE_TAG).await.is_ok()
        };

        let candidates: Vec<&str> = if custom_env_image.is_some() {
            vec![default_image.as_str()]
        } else {
            vec![default_image.as_str(), CUA_IMAGE_TAG]
        };
        let pull_snap = tracker.snapshot_for(&endpoint_uri, &candidates);

        let pull_in_progress = pull_snap.as_ref().is_some_and(|s| s.in_progress);
        let pull_status = pull_snap.as_ref().and_then(|s| {
            if s.in_progress {
                s.status.clone()
            } else {
                None
            }
        });
        let pull_progress_pct = pull_snap
            .as_ref()
            .and_then(|s| if s.in_progress { s.progress_pct } else { None });
        let pull_error = if img_present || pull_in_progress {
            None
        } else {
            pull_snap.as_ref().and_then(|s| s.error.clone())
        };

        let message = if pull_in_progress {
            let status_detail = pull_status.as_deref().unwrap_or("Downloading layers...");
            format!("Pulling Cua image ({CUA_IMAGE_TAG}): {status_detail}")
        } else if img_present {
            format!("Docker daemon ({endpoint_uri}) and Cua image ready")
        } else if let Some(ref err) = pull_error {
            format!("Last Cua image pull failed: {err}")
        } else {
            format!(
                "Docker daemon ready ({endpoint_uri}); {CUA_IMAGE_TAG} will be pulled automatically on first sandbox start"
            )
        };

        SandboxSystemProbe {
            docker_available: true,
            docker_version: ver,
            docker_endpoint: Some(endpoint_uri),
            cua_image_present: img_present,
            default_image,
            emulator_available: true,
            message: Some(message),
            pull_in_progress,
            pull_status,
            pull_progress_pct,
            pull_error,
            default_idle_timeout_secs: crate::DEFAULT_SANDBOX_IDLE_TIMEOUT_SECS,
        }
    }

    /// Triggers an idempotent background pull of the default Cua image (if not already present
    /// or currently pulling) and returns the updated [`SandboxSystemProbe`].
    pub async fn trigger_default_image_pull() -> Result<SandboxSystemProbe> {
        Self::trigger_default_image_pull_with_env(&DockerDiscoveryEnv::from_process_env()).await
    }

    pub async fn trigger_default_image_pull_with_env(
        env: &DockerDiscoveryEnv,
    ) -> Result<SandboxSystemProbe> {
        let tracker = global_pull_tracker();
        let custom_env_image = non_empty_env("KBOTS_CUA_IMAGE");
        let target_image = custom_env_image
            .clone()
            .unwrap_or_else(|| default_pinned_cua_image().to_string());

        let endpoint = discover_docker_endpoint(env)?;
        let docker = connect_docker_endpoint(&endpoint)?;
        docker
            .ping()
            .await
            .map_err(|e| format_docker_error("ping", &endpoint, &e))?;

        let already_present = if custom_env_image.is_some() {
            docker.inspect_image(&target_image).await.is_ok()
        } else {
            docker.inspect_image(&target_image).await.is_ok()
                || docker.inspect_image(CUA_IMAGE_TAG).await.is_ok()
        };

        if !already_present {
            let rx =
                tracker.start_or_join_pull(docker.clone(), endpoint.clone(), target_image.clone());
            // If using the pinned default digest and its manifest is unavailable on the
            // registry, automatically fall back to pulling `CUA_IMAGE_TAG`.
            if custom_env_image.is_none() && target_image != CUA_IMAGE_TAG {
                let tracker_fb = tracker.clone();
                let docker_fb = docker.clone();
                let endpoint_fb = endpoint.clone();
                tokio::spawn(async move {
                    let mut rx = rx;
                    loop {
                        if let Some(outcome) = rx.borrow().clone() {
                            if let Err(msg) = outcome
                                && is_manifest_not_found_error(&CoreError::Sandbox(msg.clone()))
                            {
                                tracing::warn!(
                                    pinned = %target_image,
                                    fallback = %CUA_IMAGE_TAG,
                                    error = %msg,
                                    "pinned Cua image manifest unavailable during background pull; falling back to tag pull"
                                );
                                tracker_fb
                                    .clear_snapshot(&endpoint_fb.display_uri(), &target_image);
                                let _ = tracker_fb.start_or_join_pull(
                                    docker_fb,
                                    endpoint_fb,
                                    CUA_IMAGE_TAG.to_string(),
                                );
                            }
                            break;
                        }
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                });
            }
        }

        Ok(Self::probe_system_with_env_and_tracker(env, &tracker).await)
    }

    async fn resolve_and_ensure_image(
        &self,
        docker: &Docker,
        endpoint: &DockerEndpoint,
        spec: &SandboxSpec,
    ) -> Result<String> {
        let explicit = spec
            .image
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| non_empty_env("KBOTS_CUA_IMAGE"));

        if let Some(target) = explicit {
            match docker.inspect_image(&target).await {
                Ok(_) => return Ok(target),
                Err(e) if is_docker_not_found(&e) => {
                    self.pull_tracker
                        .pull_and_wait(docker.clone(), endpoint.clone(), target.clone())
                        .await?;
                    return Ok(target);
                }
                Err(e) => return Err(format_docker_error("inspect_image", endpoint, &e)),
            }
        }

        let pinned = default_pinned_cua_image();
        match docker.inspect_image(pinned).await {
            Ok(_) => return Ok(pinned.to_string()),
            Err(e) if is_docker_not_found(&e) => {}
            Err(e) => return Err(format_docker_error("inspect_image", endpoint, &e)),
        }
        match docker.inspect_image(CUA_IMAGE_TAG).await {
            Ok(_) => return Ok(CUA_IMAGE_TAG.to_string()),
            Err(e) if is_docker_not_found(&e) => {}
            Err(e) => return Err(format_docker_error("inspect_image", endpoint, &e)),
        }

        match self
            .pull_tracker
            .pull_and_wait(docker.clone(), endpoint.clone(), pinned.to_string())
            .await
        {
            Ok(()) => Ok(pinned.to_string()),
            Err(e) if is_manifest_not_found_error(&e) => {
                tracing::warn!(
                    pinned = %pinned,
                    fallback = %CUA_IMAGE_TAG,
                    error = %e,
                    "pinned Cua image manifest unavailable; falling back to tag pull"
                );
                self.pull_tracker
                    .clear_snapshot(&endpoint.display_uri(), pinned);
                self.pull_tracker
                    .pull_and_wait(docker.clone(), endpoint.clone(), CUA_IMAGE_TAG.to_string())
                    .await?;
                Ok(CUA_IMAGE_TAG.to_string())
            }
            Err(e) => Err(e),
        }
    }

    async fn resolve_host_port(
        &self,
        docker: &Docker,
        endpoint: &DockerEndpoint,
        container_id: &str,
    ) -> Result<u16> {
        let info = docker
            .inspect_container(container_id, None)
            .await
            .map_err(|e| format_docker_error("inspect_container", endpoint, &e))?;
        let port_key = format!("{DEFAULT_CUA_PORT}/tcp");
        let port_str = info
            .network_settings
            .and_then(|ns| ns.ports)
            .and_then(|mut ports| ports.remove(&port_key))
            .flatten()
            .and_then(|bindings| bindings.into_iter().next())
            .and_then(|b| b.host_port)
            .ok_or_else(|| {
                CoreError::Sandbox(format!(
                    "container '{container_id}' has no mapped host port for {port_key}"
                ))
            })?;
        port_str
            .parse::<u16>()
            .map_err(|e| CoreError::Sandbox(format!("invalid mapped port '{port_str}': {e}")))
    }

    async fn ensure_workspace_ownership(
        &self,
        docker: &Docker,
        endpoint: &DockerEndpoint,
        container_id: &str,
    ) -> Result<()> {
        let exec = docker
            .create_exec(
                container_id,
                CreateExecOptions {
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    user: Some("root"),
                    cmd: Some(vec![
                        "sh",
                        "-c",
                        "mkdir -p /home/cua/workspace && chown -R cua:cua /home/cua/workspace",
                    ]),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| format_docker_error("create_exec", endpoint, &e))?;

        if let StartExecResults::Attached { mut output, .. } = docker
            .start_exec(&exec.id, None::<StartExecOptions>)
            .await
            .map_err(|e| format_docker_error("start_exec", endpoint, &e))?
        {
            while output.next().await.is_some() {}
        }
        Ok(())
    }

    async fn wait_for_cua_ready(&self, port: u16, token: &str) -> Result<()> {
        let health_url = format!("http://127.0.0.1:{port}/health");
        let mcp_url = format!("http://127.0.0.1:{port}/mcp");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);

        // 1. Wait for GET /health -> 204 No Content
        loop {
            if let Ok(resp) = self.http.get(&health_url).send().await
                && (resp.status().as_u16() == 204 || resp.status().is_success())
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CoreError::Timeout(format!(
                    "timed out waiting for cua-spacesd health at {health_url}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        // 2. Verify Streamable-HTTP MCP initialize + notifications/initialized
        loop {
            let mut headers = BTreeMap::new();
            headers.insert("Authorization".to_string(), format!("Bearer {token}"));
            if let Ok(mut client) = StreamableHttpMcpClient::new(mcp_url.clone(), headers)
                && client.initialize().await.is_ok()
            {
                client.close().await;
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CoreError::Timeout(format!(
                    "timed out waiting for cua-spacesd MCP readiness at {mcp_url}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn run_exec(
        &self,
        container_id: &str,
        user: &str,
        workdir: &str,
        cmd: Vec<String>,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let (docker, endpoint) = self.resolve_client()?;
        let exec = docker
            .create_exec(
                container_id,
                CreateExecOptions {
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    user: Some(user.to_string()),
                    working_dir: Some(workdir.to_string()),
                    cmd: Some(cmd),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| format_docker_error("create_exec", &endpoint, &e))?;

        let exec_id = exec.id.clone();

        let fut = async move {
            let mut stdout = String::new();
            let mut stderr = String::new();
            if let StartExecResults::Attached { mut output, .. } = docker
                .start_exec(&exec_id, None::<StartExecOptions>)
                .await
                .map_err(|e| format_docker_error("start_exec", &endpoint, &e))?
            {
                while let Some(chunk) = output.next().await {
                    match chunk {
                        Ok(bollard::container::LogOutput::StdOut { message }) => {
                            stdout.push_str(&String::from_utf8_lossy(&message));
                        }
                        Ok(bollard::container::LogOutput::StdErr { message }) => {
                            stderr.push_str(&String::from_utf8_lossy(&message));
                        }
                        Ok(bollard::container::LogOutput::Console { message }) => {
                            stdout.push_str(&String::from_utf8_lossy(&message));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            return Err(format_docker_error("exec_stream", &endpoint, &e));
                        }
                    }
                }
            }
            let inspect = docker
                .inspect_exec(&exec_id)
                .await
                .map_err(|e| format_docker_error("inspect_exec", &endpoint, &e))?;
            let exit_code = inspect.exit_code.unwrap_or(0) as i32;
            Ok(ExecOutput {
                exit_code,
                stdout,
                stderr,
            })
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| CoreError::Timeout("container exec timed out".to_string()))?
    }

    async fn mcp_client(&self, handle: &SandboxHandle) -> Result<StreamableHttpMcpClient> {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", handle.cua_env_token),
        );
        let mut client = StreamableHttpMcpClient::new(handle.mcp_url.clone(), headers)?;
        client.initialize().await?;
        Ok(client)
    }

    async fn mcp_slot(&self, external_id: &str) -> DockerMcpSlot {
        let mut guard = self.mcp_clients.lock().await;
        guard
            .entry(external_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(None)))
            .clone()
    }

    async fn evict_mcp_client(&self, external_id: &str) {
        let slot = self.mcp_clients.lock().await.remove(external_id);
        if let Some(slot) = slot
            && let Some(mut cached) = slot.lock().await.take()
        {
            cached.client.close().await;
        }
    }

    /// Calls a Cua MCP tool reusing a persistent per-container session (avoiding leaking
    /// `mcp_stdio` sessions on every screenshot/input), reconnecting once if the session went stale.
    async fn call_cua_tool_pooled(
        &self,
        handle: &SandboxHandle,
        tool: &str,
        args: Value,
    ) -> Result<Value> {
        let slot = self.mcp_slot(&handle.external_id).await;
        let mut guard = slot.lock().await;

        let needs_reconnect = match guard.as_ref() {
            Some(c) => c.mcp_url != handle.mcp_url || c.cua_env_token != handle.cua_env_token,
            None => true,
        };
        if needs_reconnect {
            if let Some(mut stale) = guard.take() {
                stale.client.close().await;
            }
            let client = self.mcp_client(handle).await?;
            *guard = Some(CachedDockerMcpClient {
                mcp_url: handle.mcp_url.clone(),
                cua_env_token: handle.cua_env_token.clone(),
                client,
            });
        }

        let res = guard
            .as_mut()
            .expect("cached MCP client initialized")
            .client
            .call_tool(tool, args.clone())
            .await;

        match res {
            Ok(v) => Ok(v),
            Err(err) => {
                let lower = err.to_string().to_ascii_lowercase();
                let is_session_err = (lower.contains("http 404")
                    || lower.contains("http 400")
                    || lower.contains("mcp error"))
                    && (lower.contains("session") || lower.contains("not initialized"));
                *guard = None;
                if is_session_err {
                    let mut fresh = self.mcp_client(handle).await?;
                    let retry = fresh.call_tool(tool, args).await;
                    if retry.is_ok() {
                        *guard = Some(CachedDockerMcpClient {
                            mcp_url: handle.mcp_url.clone(),
                            cua_env_token: handle.cua_env_token.clone(),
                            client: fresh,
                        });
                    }
                    retry
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Lists all `kbots.managed=true` containers (useful for orphan reconciliation on boot).
    pub async fn list_managed_containers(&self) -> Result<Vec<String>> {
        let (docker, endpoint) = self.resolve_client()?;
        let mut filters = HashMap::new();
        filters.insert("label", vec!["kbots.managed=true"]);
        let list = docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters,
                ..Default::default()
            }))
            .await
            .map_err(|e| format_docker_error("list_containers", &endpoint, &e))?;
        Ok(list.into_iter().filter_map(|c| c.id).collect())
    }
}

#[async_trait]
impl SandboxProvider for DockerCuaProvider {
    fn kind(&self) -> SandboxKind {
        SandboxKind::DockerCua
    }

    async fn ensure_running(&self, spec: &SandboxSpec) -> Result<SandboxHandle> {
        let (docker, endpoint) = self.resolve_client()?;
        let container_name = format!("kbots-sandbox-{}", spec.bot_id);

        // Verify Docker daemon reachability before mutating volumes/containers
        docker
            .ping()
            .await
            .map_err(|e| format_docker_error("ping", &endpoint, &e))?;

        // Ensure persistent named volume exists without swallowing connection/API errors
        if let Err(e) = docker
            .create_volume(CreateVolumeOptions {
                name: spec.volume_name.as_str(),
                ..Default::default()
            })
            .await
            && !is_docker_conflict(&e)
        {
            return Err(format_docker_error("create_volume", &endpoint, &e));
        }

        let container_id = match docker.inspect_container(&container_name, None).await {
            Ok(info) => {
                let id = info.id.unwrap_or_else(|| container_name.clone());
                let state = info.state.unwrap_or_default();
                if state.paused.unwrap_or(false) {
                    docker
                        .unpause_container(&id)
                        .await
                        .map_err(|e| format_docker_error("unpause_container", &endpoint, &e))?;
                } else if !state.running.unwrap_or(false) {
                    docker
                        .start_container(&id, None::<StartContainerOptions<String>>)
                        .await
                        .map_err(|e| format_docker_error("start_container", &endpoint, &e))?;
                }
                id
            }
            Err(e) if is_docker_not_found(&e) => {
                let image = self
                    .resolve_and_ensure_image(&docker, &endpoint, spec)
                    .await?;
                let config = build_cua_container_config(spec, &image);
                let created = match docker
                    .create_container(
                        Some(CreateContainerOptions {
                            name: container_name.as_str(),
                            platform: None,
                        }),
                        config.clone(),
                    )
                    .await
                {
                    Ok(c) => c,
                    Err(e) if is_no_such_image_error(&e) => {
                        // Image may have been pruned between inspect and create; pull and retry once.
                        self.pull_tracker
                            .pull_and_wait(docker.clone(), endpoint.clone(), image.clone())
                            .await?;
                        docker
                            .create_container(
                                Some(CreateContainerOptions {
                                    name: container_name.as_str(),
                                    platform: None,
                                }),
                                config,
                            )
                            .await
                            .map_err(|e| format_docker_error("create_container", &endpoint, &e))?
                    }
                    Err(e) => {
                        return Err(format_docker_error("create_container", &endpoint, &e));
                    }
                };
                docker
                    .start_container(&created.id, None::<StartContainerOptions<String>>)
                    .await
                    .map_err(|e| format_docker_error("start_container", &endpoint, &e))?;
                created.id
            }
            Err(e) => {
                return Err(format_docker_error("inspect_container", &endpoint, &e));
            }
        };

        // Ensure /home/cua/workspace is writable by user `cua`
        self.ensure_workspace_ownership(&docker, &endpoint, &container_id)
            .await?;

        let host_port = self
            .resolve_host_port(&docker, &endpoint, &container_id)
            .await?;
        self.wait_for_cua_ready(host_port, &spec.cua_env_token)
            .await?;

        Ok(SandboxHandle {
            provider: SandboxKind::DockerCua,
            external_id: container_id,
            volume_name: spec.volume_name.clone(),
            mcp_url: format!("http://127.0.0.1:{host_port}/mcp"),
            cua_env_token: spec.cua_env_token.clone(),
            state: SandboxState::Running,
        })
    }

    async fn stop(&self, external_id: &str) -> Result<()> {
        self.evict_mcp_client(external_id).await;
        if let Ok((docker, _)) = self.resolve_client() {
            let _ = docker
                .stop_container(external_id, Some(StopContainerOptions { t: 5 }))
                .await;
        }
        Ok(())
    }

    async fn pause(&self, external_id: &str) -> Result<()> {
        self.evict_mcp_client(external_id).await;
        if let Ok((docker, _)) = self.resolve_client() {
            let _ = docker.pause_container(external_id).await;
        }
        Ok(())
    }

    async fn destroy(&self, external_id: &str) -> Result<()> {
        self.evict_mcp_client(external_id).await;
        if let Ok((docker, _)) = self.resolve_client() {
            let _ = docker
                .remove_container(
                    external_id,
                    Some(RemoveContainerOptions {
                        force: true,
                        ..Default::default()
                    }),
                )
                .await;
        }
        Ok(())
    }

    async fn health(&self, external_id: &str) -> Result<SandboxHealth> {
        let (docker, endpoint) = match self.resolve_client() {
            Ok(pair) => pair,
            Err(e) => {
                return Ok(SandboxHealth {
                    healthy: false,
                    state: SandboxState::Error,
                    message: Some(unwrap_sandbox_message(e)),
                });
            }
        };
        match docker.inspect_container(external_id, None).await {
            Ok(info) => {
                let st = info.state.unwrap_or_default();
                let state = if st.paused.unwrap_or(false) {
                    SandboxState::Paused
                } else if st.running.unwrap_or(false) {
                    SandboxState::Running
                } else {
                    SandboxState::Stopped
                };
                Ok(SandboxHealth {
                    healthy: state == SandboxState::Running,
                    state,
                    message: None,
                })
            }
            Err(e) if is_docker_not_found(&e) => Ok(SandboxHealth {
                healthy: false,
                state: SandboxState::Stopped,
                message: Some(format!("Container '{external_id}' does not exist")),
            }),
            Err(e) => Ok(SandboxHealth {
                healthy: false,
                state: SandboxState::Error,
                message: Some(format_docker_error_message(
                    "inspect_container",
                    &endpoint,
                    &e,
                )),
            }),
        }
    }

    async fn screenshot(&self, handle: &SandboxHandle) -> Result<Vec<u8>> {
        let res = self
            .call_cua_tool_pooled(handle, "get_desktop_state", json!({}))
            .await?;
        if let Some(arr) = res.get("content").and_then(|v| v.as_array()) {
            for item in arr {
                if item.get("type").and_then(|v| v.as_str()) == Some("image")
                    && let Some(b64) = item.get("data").and_then(|v| v.as_str())
                {
                    return base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            CoreError::Sandbox(format!("invalid screenshot base64: {e}"))
                        });
                }
            }
        }
        Err(CoreError::Sandbox(
            "get_desktop_state did not return an image content block".to_string(),
        ))
    }

    async fn send_input(&self, handle: &SandboxHandle, input: DesktopInput) -> Result<()> {
        match input {
            DesktopInput::Click { x, y, .. } => {
                self.call_cua_tool_pooled(
                    handle,
                    "click",
                    json!({ "x": x, "y": y, "scope": "desktop" }),
                )
                .await?;
            }
            DesktopInput::DoubleClick { x, y } => {
                self.call_cua_tool_pooled(
                    handle,
                    "double_click",
                    json!({ "x": x, "y": y, "scope": "desktop" }),
                )
                .await?;
            }
            DesktopInput::RightClick { x, y } => {
                self.call_cua_tool_pooled(
                    handle,
                    "right_click",
                    json!({ "x": x, "y": y, "scope": "desktop" }),
                )
                .await?;
            }
            DesktopInput::TypeText { text } => {
                self.call_cua_tool_pooled(handle, "type_text", json!({ "text": text }))
                    .await?;
            }
            DesktopInput::PressKey { key } => {
                self.call_cua_tool_pooled(handle, "press_key", json!({ "key": key }))
                    .await?;
            }
        }
        Ok(())
    }

    async fn exec_command(
        &self,
        handle: &SandboxHandle,
        cmd: &str,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        self.run_exec(
            &handle.external_id,
            "cua",
            DEFAULT_CUA_WORKSPACE_DIR,
            vec!["bash".into(), "-lc".into(), cmd.to_string()],
            timeout,
        )
        .await
    }

    async fn list_files(&self, handle: &SandboxHandle, path: &str) -> Result<Vec<FileEntry>> {
        let rel = validate_workspace_relative_path(path)?;
        let py = r#"
import os, sys, json
root = os.path.realpath("/home/cua/workspace")
rel = sys.argv[1]
target = os.path.realpath(os.path.join(root, rel)) if rel else root
if target != root and not target.startswith(root + os.sep):
    sys.stderr.write("ESCAPE")
    sys.exit(43)
if not os.path.isdir(target):
    sys.stderr.write("NOT_FOUND")
    sys.exit(44)
out = []
for name in sorted(os.listdir(target)):
    full = os.path.join(target, name)
    real = os.path.realpath(full)
    if real != root and not real.startswith(root + os.sep):
        continue
    st = os.stat(full)
    out.append({
        "name": name,
        "path": os.path.relpath(full, root),
        "is_dir": os.path.isdir(full),
        "size": 0 if os.path.isdir(full) else st.st_size,
        "modified_at": None
    })
print(json.dumps(out))
"#;
        let out = self
            .run_exec(
                &handle.external_id,
                "cua",
                DEFAULT_CUA_WORKSPACE_DIR,
                vec!["python3".into(), "-c".into(), py.into(), rel],
                Duration::from_secs(15),
            )
            .await?;
        match out.exit_code {
            0 => serde_json::from_str::<Vec<FileEntry>>(&out.stdout)
                .map_err(|e| CoreError::Sandbox(format!("parse list_files output failed: {e}"))),
            43 => Err(CoreError::Forbidden(format!(
                "path '{path}' escapes {DEFAULT_CUA_WORKSPACE_DIR}"
            ))),
            44 => Err(CoreError::NotFound(format!("path not found: '{path}'"))),
            _ => Err(CoreError::Sandbox(format!(
                "list_files failed: {}",
                out.stderr
            ))),
        }
    }

    async fn read_file(&self, handle: &SandboxHandle, path: &str) -> Result<Vec<u8>> {
        let rel = validate_workspace_relative_path(path)?;
        if rel.is_empty() {
            return Err(CoreError::InvalidInput("file path required".to_string()));
        }
        let py = r#"
import os, sys, base64
root = os.path.realpath("/home/cua/workspace")
rel = sys.argv[1]
joined = os.path.join(root, rel)
if not os.path.lexists(joined):
    sys.exit(44)
target = os.path.realpath(joined)
if target != root and not target.startswith(root + os.sep):
    sys.exit(43)
if not os.path.isfile(target):
    sys.exit(44)
if os.path.getsize(target) > int(sys.argv[2]):
    sys.exit(45)
with open(target, "rb") as f:
    sys.stdout.write(base64.b64encode(f.read()).decode("ascii"))
"#;
        let out = self
            .run_exec(
                &handle.external_id,
                "cua",
                DEFAULT_CUA_WORKSPACE_DIR,
                vec![
                    "python3".into(),
                    "-c".into(),
                    py.into(),
                    rel,
                    MAX_SANDBOX_FILE_BYTES.to_string(),
                ],
                Duration::from_secs(15),
            )
            .await?;
        match out.exit_code {
            0 => base64::engine::general_purpose::STANDARD
                .decode(out.stdout.trim())
                .map_err(|e| CoreError::Sandbox(format!("decode file bytes failed: {e}"))),
            43 => Err(CoreError::Forbidden(format!(
                "symlink or path escape rejected for '{path}'"
            ))),
            44 => Err(CoreError::NotFound(format!("file not found: '{path}'"))),
            45 => Err(CoreError::InvalidInput(
                "file exceeds size limit".to_string(),
            )),
            _ => Err(CoreError::Sandbox(format!(
                "read_file failed: {}",
                out.stderr
            ))),
        }
    }

    async fn write_file(&self, handle: &SandboxHandle, path: &str, data: &[u8]) -> Result<()> {
        if data.len() > MAX_SANDBOX_FILE_BYTES {
            return Err(CoreError::InvalidInput(
                "file exceeds size limit".to_string(),
            ));
        }
        let rel = validate_workspace_relative_path(path)?;
        if rel.is_empty() {
            return Err(CoreError::InvalidInput("file path required".to_string()));
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(data);
        let py = r#"
import os, sys, base64
root = os.path.realpath("/home/cua/workspace")
rel = sys.argv[1]
data = base64.b64decode(sys.argv[2])
joined = os.path.join(root, rel)
parent = os.path.dirname(joined)
os.makedirs(parent, exist_ok=True)
real_parent = os.path.realpath(parent)
if real_parent != root and not real_parent.startswith(root + os.sep):
    sys.exit(43)
if os.path.islink(joined):
    real_target = os.path.realpath(joined)
    if real_target != root and not real_target.startswith(root + os.sep):
        sys.exit(43)
with open(joined, "wb") as f:
    f.write(data)
"#;
        let out = self
            .run_exec(
                &handle.external_id,
                "cua",
                DEFAULT_CUA_WORKSPACE_DIR,
                vec!["python3".into(), "-c".into(), py.into(), rel, b64],
                Duration::from_secs(15),
            )
            .await?;
        match out.exit_code {
            0 => Ok(()),
            43 => Err(CoreError::Forbidden(format!(
                "path escape rejected for '{path}'"
            ))),
            _ => Err(CoreError::Sandbox(format!(
                "write_file failed: {}",
                out.stderr
            ))),
        }
    }

    async fn delete_file(&self, handle: &SandboxHandle, path: &str) -> Result<()> {
        let rel = validate_workspace_relative_path(path)?;
        if rel.is_empty() {
            return Err(CoreError::Forbidden(
                "cannot delete workspace root".to_string(),
            ));
        }
        let py = r#"
import os, sys, shutil
root = os.path.realpath("/home/cua/workspace")
rel = sys.argv[1]
joined = os.path.join(root, rel)
if not os.path.lexists(joined):
    sys.exit(44)
real_parent = os.path.realpath(os.path.dirname(joined))
if real_parent != root and not real_parent.startswith(root + os.sep):
    sys.exit(43)
if os.path.isdir(joined) and not os.path.islink(joined):
    shutil.rmtree(joined)
else:
    os.unlink(joined)
"#;
        let out = self
            .run_exec(
                &handle.external_id,
                "cua",
                DEFAULT_CUA_WORKSPACE_DIR,
                vec!["python3".into(), "-c".into(), py.into(), rel],
                Duration::from_secs(15),
            )
            .await?;
        match out.exit_code {
            0 => Ok(()),
            43 => Err(CoreError::Forbidden(format!(
                "path escape rejected for '{path}'"
            ))),
            44 => Err(CoreError::NotFound(format!("path not found: '{path}'"))),
            _ => Err(CoreError::Sandbox(format!(
                "delete_file failed: {}",
                out.stderr
            ))),
        }
    }

    async fn open_pty(&self, handle: &SandboxHandle, cols: u16, rows: u16) -> Result<PtyStream> {
        let (docker, endpoint) = self.resolve_client()?;
        let exec = docker
            .create_exec(
                &handle.external_id,
                CreateExecOptions {
                    attach_stdin: Some(true),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    tty: Some(true),
                    user: Some("cua"),
                    working_dir: Some(DEFAULT_CUA_WORKSPACE_DIR),
                    cmd: Some(vec!["bash", "-l"]),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| format_docker_error("create_exec", &endpoint, &e))?;

        let exec_id = exec.id.clone();
        let started = docker
            .start_exec(&exec_id, None::<StartExecOptions>)
            .await
            .map_err(|e| format_docker_error("start_exec", &endpoint, &e))?;

        let _ = docker
            .resize_exec(
                &exec_id,
                ResizeExecOptions {
                    width: cols,
                    height: rows,
                },
            )
            .await;

        let StartExecResults::Attached {
            mut output,
            mut input,
        } = started
        else {
            return Err(CoreError::Sandbox(
                "PTY exec detached unexpectedly".to_string(),
            ));
        };

        let (in_tx, mut in_rx) = mpsc::channel::<PtyInput>(64);
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(64);
        let docker_resize = docker.clone();
        let exec_id_resize = exec_id.clone();

        tokio::spawn(async move {
            while let Some(msg) = in_rx.recv().await {
                match msg {
                    PtyInput::Data(bytes) => {
                        if input.write_all(&bytes).await.is_err() {
                            break;
                        }
                        let _ = input.flush().await;
                    }
                    PtyInput::Resize { cols, rows } => {
                        let _ = docker_resize
                            .resize_exec(
                                &exec_id_resize,
                                ResizeExecOptions {
                                    width: cols,
                                    height: rows,
                                },
                            )
                            .await;
                    }
                    PtyInput::Close => break,
                }
            }
        });

        tokio::spawn(async move {
            while let Some(Ok(chunk)) = output.next().await {
                let bytes = match chunk {
                    bollard::container::LogOutput::StdOut { message }
                    | bollard::container::LogOutput::StdErr { message }
                    | bollard::container::LogOutput::Console { message } => message.to_vec(),
                    _ => continue,
                };
                if out_tx.send(bytes).await.is_err() {
                    break;
                }
            }
        });

        Ok(PtyStream {
            tx: in_tx,
            rx: out_rx,
        })
    }
}
