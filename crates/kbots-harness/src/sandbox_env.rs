use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use kbots_core::{CoreError, HostSecurityPolicy, Result};
use tokio::process::{Child, Command};

const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TERM",
    "TMPDIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];

pub fn default_scratch_root() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".kbots").join("scratch")
    } else {
        std::env::temp_dir().join("kbots-scratch")
    }
}

pub fn prepare_bot_scratch_dir(scratch_root: &Path, bot_id: &str) -> Result<PathBuf> {
    let safe_id: String = bot_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let dir = scratch_root.join(if safe_id.is_empty() {
        "default"
    } else {
        &safe_id
    });
    std::fs::create_dir_all(&dir).map_err(|e| {
        CoreError::Harness(format!(
            "failed to create bot scratch dir '{}': {e}",
            dir.display()
        ))
    })?;
    Ok(dir)
}

pub fn spawn_sandboxed_process(
    binary: &str,
    args: &[String],
    scratch_dir: &Path,
    extra_env: &BTreeMap<String, String>,
    _policy: &HostSecurityPolicy,
) -> Result<Child> {
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .current_dir(scratch_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_clear();

    for key in ENV_ALLOWLIST {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    cmd.spawn().map_err(|e| {
        CoreError::Harness(format!("failed to spawn ACP agent binary '{binary}': {e}"))
    })
}

/// Terminates the child's entire process group gracefully (SIGTERM -> wait -> SIGKILL)
/// and reaps the child so no orphan or zombie processes remain.
pub async fn terminate_process_group(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let pgid = -(pid as libc::pid_t);
        unsafe {
            libc::kill(pgid, libc::SIGTERM);
        }
        if tokio::time::timeout(Duration::from_millis(250), child.wait())
            .await
            .is_ok()
        {
            return;
        }
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

pub fn find_binary_on_path(binary: &str) -> Option<PathBuf> {
    let p = Path::new(binary);
    if p.is_absolute() || binary.contains('/') {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
