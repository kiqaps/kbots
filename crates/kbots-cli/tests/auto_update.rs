use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use std::process::{Output, Stdio};
use std::sync::Arc;
#[cfg(unix)]
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use flate2::Compression;
use flate2::write::GzEncoder;
use kbots_cli::updater::{
    CheckResult, ENV_NO_AUTO_UPDATE, ENV_REEXEC_GUARD, ENV_UPDATE_API_BASE, ENV_UPDATE_REPO,
    UpdateConfig, UpdateOutcome, check_and_install_update, check_for_update,
};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Clone)]
struct MockReleaseState {
    release_status: StatusCode,
    release_json: serde_json::Value,
    archive_bytes: Vec<u8>,
    checksums_text: Option<String>,
    api_hits: Arc<AtomicUsize>,
    download_hits: Arc<AtomicUsize>,
}

async fn spawn_mock_github(state: MockReleaseState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock github server");
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");

    // Patch placeholder URLs in release_json with the real bound base URL.
    let mut patched_json = state.release_json.clone();
    if let Some(assets) = patched_json
        .get_mut("assets")
        .and_then(|a| a.as_array_mut())
    {
        for asset in assets {
            if let Some(url) = asset
                .get("browser_download_url")
                .and_then(|u| u.as_str())
                .map(|s| s.replace("BASE_URL", &base_url))
            {
                asset["browser_download_url"] = json!(url);
            }
        }
    }

    let final_state = MockReleaseState {
        release_json: patched_json,
        ..state
    };

    let app = Router::new()
        .route(
            "/repos/{owner}/{repo}/releases/latest",
            get(|State(st): State<MockReleaseState>| async move {
                st.api_hits.fetch_add(1, Ordering::SeqCst);
                (st.release_status, axum::Json(st.release_json.clone()))
            }),
        )
        .route(
            "/download/archive.tar.gz",
            get(|State(st): State<MockReleaseState>| async move {
                st.download_hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, st.archive_bytes.clone())
            }),
        )
        .route(
            "/download/SHA256SUMS.txt",
            get(|State(st): State<MockReleaseState>| async move {
                match &st.checksums_text {
                    Some(text) => (StatusCode::OK, text.clone()).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }),
        )
        .with_state(final_state);

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (base_url, handle)
}

fn build_kbots_tar_gz(binary_bytes: &[u8]) -> (Vec<u8>, String) {
    let mut buf = Vec::new();
    {
        let enc = GzEncoder::new(&mut buf, Compression::default());
        let mut builder = tar::Builder::new(enc);
        let mut header = tar::Header::new_gnu();
        header.set_size(binary_bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "kbots", binary_bytes)
            .expect("append kbots to tar");
        let enc = builder.into_inner().expect("finish tar");
        enc.finish().expect("finish gz");
    }
    let digest = hex::encode(Sha256::digest(&buf));
    (buf, digest)
}

fn current_asset_name(tag: &str) -> String {
    format!(
        "kbots-{tag}-{}-{}.tar.gz",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

/// Serializes copying the `kbots` test executable against spawning child processes.
///
/// On Linux, a concurrent `fork`/`exec` in another test thread can inherit the
/// writable file descriptor opened by `fs::copy` before the child finishes `execve`,
/// causing a subsequent `execve` of the copied binary to fail with `ETXTBSY`
/// (`ErrorKind::ExecutableFileBusy`). Holding a write lock while writing and closing
/// the copied binary and a read lock across `Command::spawn` prevents child processes
/// from inheriting writable descriptors to test executables.
#[cfg(unix)]
static EXEC_COPY_LOCK: RwLock<()> = RwLock::new(());

#[cfg(unix)]
fn copy_kbots_binary(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let _write_guard = EXEC_COPY_LOCK.write().unwrap_or_else(|e| e.into_inner());
    let src = PathBuf::from(env!("CARGO_BIN_EXE_kbots"));
    let dst = dir.join("kbots");
    fs::copy(&src, &dst).expect("copy compiled kbots binary into temp dir");
    fs::set_permissions(&dst, fs::Permissions::from_mode(0o755)).unwrap();
    dst
}

#[cfg(unix)]
fn run_kbots_command(cmd: &mut Command) -> Output {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let child = {
        let mut attempt = 0;
        loop {
            let spawn_result = {
                let _read_guard = EXEC_COPY_LOCK.read().unwrap_or_else(|e| e.into_inner());
                cmd.spawn()
            };
            match spawn_result {
                Ok(child) => break child,
                Err(err)
                    if err.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 20 =>
                {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(err) => panic!("run kbots binary: {err:?}"),
            }
        }
    };

    child
        .wait_with_output()
        .expect("wait for kbots binary output")
}

fn make_release_state(
    tag: &str,
    binary_bytes: &[u8],
    sums_override: Option<String>,
    api_digest_override: Option<Option<String>>,
) -> (MockReleaseState, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (archive_bytes, sha256) = build_kbots_tar_gz(binary_bytes);
    let asset_name = current_asset_name(tag);
    let checksums_text = sums_override.or_else(|| Some(format!("{sha256}  {asset_name}\n")));
    let api_digest = api_digest_override.unwrap_or_else(|| Some(format!("sha256:{sha256}")));

    let mut assets = vec![json!({
        "name": asset_name,
        "browser_download_url": "BASE_URL/download/archive.tar.gz",
        "digest": api_digest,
    })];
    if checksums_text.is_some() {
        assets.push(json!({
            "name": "SHA256SUMS.txt",
            "browser_download_url": "BASE_URL/download/SHA256SUMS.txt",
        }));
    }

    let api_hits = Arc::new(AtomicUsize::new(0));
    let download_hits = Arc::new(AtomicUsize::new(0));

    let state = MockReleaseState {
        release_status: StatusCode::OK,
        release_json: json!({
            "tag_name": tag,
            "draft": false,
            "prerelease": false,
            "assets": assets,
        }),
        archive_bytes,
        checksums_text,
        api_hits: api_hits.clone(),
        download_hits: download_hits.clone(),
    };

    (state, api_hits, download_hits)
}

#[cfg(unix)]
#[tokio::test]
async fn startup_auto_update_downloads_replaces_and_reexecs_real_binary() {
    let new_script = b"#!/bin/sh\necho \"REEXEC_OK\"\necho \"GUARD=$KBOTS_AUTO_UPDATE_REEXEC\"\necho \"ARGS=$*\"\n";
    let (state, api_hits, download_hits) = make_release_state("v99.0.0", new_script, None, None);
    let (base_url, server) = spawn_mock_github(state).await;

    let tmp = tempfile::tempdir().unwrap();
    let bin_path = copy_kbots_binary(tmp.path());
    let db_path = tmp.path().join("test.db");

    let output = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&bin_path);
        cmd.args(["db", "migrate", "--db-path"])
            .arg(&db_path)
            .env(ENV_UPDATE_API_BASE, &base_url)
            .env(ENV_UPDATE_REPO, "test/kbots")
            .env_remove(ENV_NO_AUTO_UPDATE)
            .env_remove(ENV_REEXEC_GUARD);
        run_kbots_command(&mut cmd)
    })
    .await
    .unwrap();

    server.abort();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(stdout.contains("REEXEC_OK"), "stdout was:\n{stdout}");
    assert!(stdout.contains("GUARD=1"), "stdout was:\n{stdout}");
    assert!(
        stdout.contains("ARGS=db migrate --db-path"),
        "expected original args preserved, stdout was:\n{stdout}"
    );
    assert_eq!(api_hits.load(Ordering::SeqCst), 1);
    assert_eq!(download_hits.load(Ordering::SeqCst), 1);

    // Confirm executable on disk was atomically replaced with the new release binary.
    let on_disk = fs::read(tmp.path().join("kbots")).unwrap();
    assert_eq!(on_disk, new_script);
}

#[cfg(unix)]
#[tokio::test]
async fn startup_auto_update_respects_reexec_guard_and_opt_out_flags() {
    let new_script = b"#!/bin/sh\necho SHOULD_NOT_RUN\n";
    let (state, api_hits, download_hits) = make_release_state("v99.0.0", new_script, None, None);
    let (base_url, server) = spawn_mock_github(state).await;

    let tmp = tempfile::tempdir().unwrap();
    let bin_path = copy_kbots_binary(tmp.path());
    let orig_size = fs::metadata(&bin_path).unwrap().len();

    // 1. Loop guard: KBOTS_AUTO_UPDATE_REEXEC=1
    let db1 = tmp.path().join("guard.db");
    let mut cmd1 = Command::new(&bin_path);
    cmd1.args(["db", "migrate", "--db-path"])
        .arg(&db1)
        .env(ENV_UPDATE_API_BASE, &base_url)
        .env(ENV_UPDATE_REPO, "test/kbots")
        .env(ENV_REEXEC_GUARD, "1")
        .env_remove(ENV_NO_AUTO_UPDATE);
    let out1 = run_kbots_command(&mut cmd1);
    assert!(out1.status.success());

    // 2. CLI flag: --no-auto-update
    let db2 = tmp.path().join("flag.db");
    let mut cmd2 = Command::new(&bin_path);
    cmd2.args(["--no-auto-update", "db", "migrate", "--db-path"])
        .arg(&db2)
        .env(ENV_UPDATE_API_BASE, &base_url)
        .env(ENV_UPDATE_REPO, "test/kbots")
        .env_remove(ENV_REEXEC_GUARD)
        .env_remove(ENV_NO_AUTO_UPDATE);
    let out2 = run_kbots_command(&mut cmd2);
    assert!(out2.status.success());

    // 3. Env var: KBOTS_NO_AUTO_UPDATE=1
    let db3 = tmp.path().join("env.db");
    let mut cmd3 = Command::new(&bin_path);
    cmd3.args(["db", "migrate", "--db-path"])
        .arg(&db3)
        .env(ENV_UPDATE_API_BASE, &base_url)
        .env(ENV_UPDATE_REPO, "test/kbots")
        .env(ENV_NO_AUTO_UPDATE, "1")
        .env_remove(ENV_REEXEC_GUARD);
    let out3 = run_kbots_command(&mut cmd3);
    assert!(out3.status.success());

    // 4. OpenAPI subcommand must skip auto-update and emit clean JSON
    let mut cmd4 = Command::new(&bin_path);
    cmd4.arg("openapi")
        .env(ENV_UPDATE_API_BASE, &base_url)
        .env(ENV_UPDATE_REPO, "test/kbots")
        .env_remove(ENV_REEXEC_GUARD)
        .env_remove(ENV_NO_AUTO_UPDATE);
    let out4 = run_kbots_command(&mut cmd4);
    assert!(out4.status.success());
    let parsed: serde_json::Value =
        serde_json::from_slice(&out4.stdout).expect("openapi stdout must be pure valid JSON");
    assert!(parsed.get("openapi").is_some());

    server.abort();

    assert_eq!(api_hits.load(Ordering::SeqCst), 0);
    assert_eq!(download_hits.load(Ordering::SeqCst), 0);
    assert_eq!(fs::metadata(&bin_path).unwrap().len(), orig_size);
}

#[cfg(unix)]
#[tokio::test]
async fn startup_auto_update_skips_download_when_already_up_to_date() {
    let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let (state, api_hits, download_hits) = make_release_state(&current_tag, b"unused", None, None);
    let (base_url, server) = spawn_mock_github(state).await;

    let tmp = tempfile::tempdir().unwrap();
    let bin_path = copy_kbots_binary(tmp.path());
    let orig_size = fs::metadata(&bin_path).unwrap().len();
    let db_path = tmp.path().join("uptodate.db");

    let bin_clone = bin_path.clone();
    let output = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&bin_clone);
        cmd.args(["db", "migrate", "--db-path"])
            .arg(&db_path)
            .env(ENV_UPDATE_API_BASE, &base_url)
            .env(ENV_UPDATE_REPO, "test/kbots")
            .env_remove(ENV_NO_AUTO_UPDATE)
            .env_remove(ENV_REEXEC_GUARD);
        run_kbots_command(&mut cmd)
    })
    .await
    .unwrap();

    server.abort();

    assert!(output.status.success());
    assert_eq!(api_hits.load(Ordering::SeqCst), 1);
    assert_eq!(download_hits.load(Ordering::SeqCst), 0);
    assert_eq!(fs::metadata(&bin_path).unwrap().len(), orig_size);
}

#[cfg(unix)]
#[tokio::test]
async fn checksum_mismatch_fails_open_on_startup_and_errors_on_explicit_update() {
    let bad_hash = "0000000000000000000000000000000000000000000000000000000000000000";
    let asset_name = current_asset_name("v99.0.0");
    let (state, _api_hits, _download_hits) = make_release_state(
        "v99.0.0",
        b"#!/bin/sh\necho BAD\n",
        Some(format!("{bad_hash}  {asset_name}\n")),
        Some(None),
    );
    let (base_url, server) = spawn_mock_github(state).await;

    let tmp = tempfile::tempdir().unwrap();
    let bin_path = copy_kbots_binary(tmp.path());
    let orig_size = fs::metadata(&bin_path).unwrap().len();
    let db_path = tmp.path().join("failopen.db");

    // Startup auto-update: fails open, keeps running original binary, does not corrupt it.
    let bin_clone = bin_path.clone();
    let base_clone = base_url.clone();
    let startup_out = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&bin_clone);
        cmd.args(["db", "migrate", "--db-path"])
            .arg(&db_path)
            .env(ENV_UPDATE_API_BASE, &base_clone)
            .env(ENV_UPDATE_REPO, "test/kbots")
            .env_remove(ENV_NO_AUTO_UPDATE)
            .env_remove(ENV_REEXEC_GUARD);
        run_kbots_command(&mut cmd)
    })
    .await
    .unwrap();

    assert!(
        startup_out.status.success(),
        "startup auto-update must fail open on checksum mismatch"
    );
    assert_eq!(fs::metadata(&bin_path).unwrap().len(), orig_size);

    // Explicit `kbots update`: must fail loudly with checksum error.
    let bin_clone2 = bin_path.clone();
    let explicit_out = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&bin_clone2);
        cmd.arg("update")
            .env(ENV_UPDATE_API_BASE, &base_url)
            .env(ENV_UPDATE_REPO, "test/kbots")
            .env_remove(ENV_NO_AUTO_UPDATE)
            .env_remove(ENV_REEXEC_GUARD);
        run_kbots_command(&mut cmd)
    })
    .await
    .unwrap();

    server.abort();

    assert!(!explicit_out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&explicit_out.stdout),
        String::from_utf8_lossy(&explicit_out.stderr)
    );
    assert!(
        combined.contains("SHA-256 checksum mismatch"),
        "expected checksum mismatch message, got:\n{combined}"
    );
    assert_eq!(fs::metadata(&bin_path).unwrap().len(), orig_size);
}

#[cfg(unix)]
#[tokio::test]
async fn startup_auto_update_fails_open_when_api_errors() {
    let (mut state, api_hits, _download_hits) =
        make_release_state("v99.0.0", b"unused", None, None);
    state.release_status = StatusCode::FORBIDDEN;
    state.release_json = json!({"message": "API rate limit exceeded"});
    let (base_url, server) = spawn_mock_github(state).await;

    let tmp = tempfile::tempdir().unwrap();
    let bin_path = copy_kbots_binary(tmp.path());
    let db_path = tmp.path().join("ratelimit.db");

    let output = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&bin_path);
        cmd.args(["db", "migrate", "--db-path"])
            .arg(&db_path)
            .env(ENV_UPDATE_API_BASE, &base_url)
            .env(ENV_UPDATE_REPO, "test/kbots")
            .env_remove(ENV_NO_AUTO_UPDATE)
            .env_remove(ENV_REEXEC_GUARD);
        run_kbots_command(&mut cmd)
    })
    .await
    .unwrap();

    server.abort();

    assert!(output.status.success());
    assert_eq!(api_hits.load(Ordering::SeqCst), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn update_subcommand_check_and_install_work_end_to_end() {
    let new_binary = b"#!/bin/sh\necho MANUAL_UPDATED_V99\n";
    let (state, api_hits, download_hits) = make_release_state("v99.0.0", new_binary, None, None);
    let (base_url, server) = spawn_mock_github(state).await;

    let tmp = tempfile::tempdir().unwrap();
    let bin_path = copy_kbots_binary(tmp.path());
    let orig_size = fs::metadata(&bin_path).unwrap().len();

    // 1. `kbots update --check` reports available update without modifying binary
    let bin_clone = bin_path.clone();
    let base_clone = base_url.clone();
    let check_out = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&bin_clone);
        cmd.args(["update", "--check"])
            .env(ENV_UPDATE_API_BASE, &base_clone)
            .env(ENV_UPDATE_REPO, "test/kbots")
            .env_remove(ENV_NO_AUTO_UPDATE)
            .env_remove(ENV_REEXEC_GUARD);
        run_kbots_command(&mut cmd)
    })
    .await
    .unwrap();

    assert!(check_out.status.success());
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        check_stdout.contains("Update available:"),
        "got:\n{check_stdout}"
    );
    assert_eq!(download_hits.load(Ordering::SeqCst), 0);
    assert_eq!(fs::metadata(&bin_path).unwrap().len(), orig_size);

    // 2. `kbots update` installs the new binary without re-executing
    let bin_clone2 = bin_path.clone();
    let install_out = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&bin_clone2);
        cmd.arg("update")
            .env(ENV_UPDATE_API_BASE, &base_url)
            .env(ENV_UPDATE_REPO, "test/kbots")
            .env_remove(ENV_NO_AUTO_UPDATE)
            .env_remove(ENV_REEXEC_GUARD);
        run_kbots_command(&mut cmd)
    })
    .await
    .unwrap();

    server.abort();

    assert!(install_out.status.success());
    let install_stdout = String::from_utf8_lossy(&install_out.stdout);
    assert!(
        install_stdout.contains("Updated kbots from"),
        "got:\n{install_stdout}"
    );
    assert!(!install_stdout.contains("MANUAL_UPDATED_V99"));
    assert_eq!(api_hits.load(Ordering::SeqCst), 2);
    assert_eq!(download_hits.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(&bin_path).unwrap(), new_binary);
}

#[tokio::test]
async fn library_handles_404_prerelease_and_conflicting_digests() {
    // 1. 404 (no releases yet) -> UpToDate with latest_version: None
    let (mut state_404, _, _) = make_release_state("v2.0.0", b"bin", None, None);
    state_404.release_status = StatusCode::NOT_FOUND;
    let (base_404, srv_404) = spawn_mock_github(state_404).await;

    let cfg = UpdateConfig {
        repo: "test/kbots".to_string(),
        api_base: base_404,
        current_version: "1.1.0".to_string(),
        github_token: None,
        target_os: std::env::consts::OS.to_string(),
        target_arch: std::env::consts::ARCH.to_string(),
        connect_timeout: Duration::from_secs(2),
        check_timeout: Duration::from_secs(2),
        download_timeout: Duration::from_secs(5),
    };
    let res = check_for_update(&cfg).await.unwrap();
    srv_404.abort();
    assert_eq!(
        res,
        CheckResult::UpToDate {
            current_version: semver::Version::new(1, 1, 0),
            latest_version: None,
        }
    );

    // 2. Prerelease ignored
    let (mut state_pre, _, _) = make_release_state("v2.0.0-rc.1", b"bin", None, None);
    state_pre.release_json["prerelease"] = json!(true);
    let (base_pre, srv_pre) = spawn_mock_github(state_pre).await;
    let mut cfg_pre = cfg.clone();
    cfg_pre.api_base = base_pre;
    let res_pre = check_for_update(&cfg_pre).await.unwrap();
    srv_pre.abort();
    assert_eq!(
        res_pre,
        CheckResult::UpToDate {
            current_version: semver::Version::new(1, 1, 0),
            latest_version: None,
        }
    );

    // 3. Conflicting SHA256SUMS.txt vs GitHub API digest -> error, target untouched
    let asset_name = current_asset_name("v2.0.0");
    let (state_conflict, _, _) = make_release_state(
        "v2.0.0",
        b"new-bin",
        Some(format!(
            "1111111111111111111111111111111111111111111111111111111111111111  {asset_name}\n"
        )),
        Some(Some(
            "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
        )),
    );
    let (base_conflict, srv_conflict) = spawn_mock_github(state_conflict).await;
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("kbots");
    fs::write(&target, b"original").unwrap();

    let mut cfg_conflict = cfg.clone();
    cfg_conflict.api_base = base_conflict;
    let err = check_and_install_update(&cfg_conflict, &target)
        .await
        .unwrap_err();
    srv_conflict.abort();
    assert!(
        err.to_string().contains("conflicting SHA-256 digests"),
        "unexpected error: {err}"
    );
    assert_eq!(fs::read(&target).unwrap(), b"original");

    // 4. Successful library-level update via API digest alone (no SHA256SUMS.txt)
    let (state_api_only, _, _) =
        make_release_state("v2.0.0", b"updated-via-api-digest", None, None);
    let mut state_no_sums = state_api_only;
    state_no_sums.checksums_text = None;
    state_no_sums.release_json["assets"]
        .as_array_mut()
        .unwrap()
        .retain(|a| a["name"] != "SHA256SUMS.txt");

    let (base_ok, srv_ok) = spawn_mock_github(state_no_sums).await;
    let mut cfg_ok = cfg;
    cfg_ok.api_base = base_ok;
    let outcome = check_and_install_update(&cfg_ok, &target).await.unwrap();
    srv_ok.abort();
    assert!(matches!(
        outcome,
        UpdateOutcome::Updated {
            to_version,
            ..
        } if to_version == semver::Version::new(2, 0, 0)
    ));
    assert_eq!(fs::read(&target).unwrap(), b"updated-via-api-digest");
}
