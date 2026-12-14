use std::process::Command;

#[test]
fn cli_persists_structured_jsonl_logs_and_kbots_logs_reads_them() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("test.db");
    let log_dir = dir.path().join("logs");

    let bin = env!("CARGO_BIN_EXE_kbots");

    // 1. `kbots openapi` must emit pure JSON on stdout without log pollution
    let openapi_out = Command::new(bin).arg("openapi").output().unwrap();
    assert!(
        openapi_out.status.success(),
        "kbots openapi failed: {}",
        String::from_utf8_lossy(&openapi_out.stderr)
    );
    let openapi_doc: serde_json::Value =
        serde_json::from_slice(&openapi_out.stdout).expect("openapi stdout must be pure JSON");
    assert!(openapi_doc["paths"]["/api/system/logs"].is_object());
    assert!(openapi_doc["paths"]["/api/system/logs/stream"].is_object());
    assert!(openapi_doc["paths"]["/api/system/logs/filter"].is_object());

    // 2. Running `kbots db migrate` with `--log-dir` persists JSONL logs to `<log_dir>/kbots.jsonl`
    let migrate_out = Command::new(bin)
        .args([
            "--no-auto-update",
            "--log-format",
            "json",
            "--log-dir",
            log_dir.to_str().unwrap(),
            "db",
            "migrate",
            "--db-path",
            db_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        migrate_out.status.success(),
        "kbots db migrate failed: {}",
        String::from_utf8_lossy(&migrate_out.stderr)
    );

    let log_file = log_dir.join("kbots.jsonl");
    assert!(
        log_file.exists(),
        "expected JSONL log file at {}",
        log_file.display()
    );

    // 3. `kbots logs --log-dir <dir> --json` queries persisted logs
    let logs_out = Command::new(bin)
        .args([
            "logs",
            "--log-dir",
            log_dir.to_str().unwrap(),
            "--target",
            "kbots_db",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        logs_out.status.success(),
        "kbots logs failed: {}",
        String::from_utf8_lossy(&logs_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&logs_out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(
        !lines.is_empty(),
        "expected at least one kbots_db log entry"
    );
    for line in lines {
        let parsed: kbots_core::LogEntry = serde_json::from_str(line).unwrap();
        assert!(parsed.target.contains("kbots_db"));
    }
}
