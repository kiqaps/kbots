use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kbots_core::logging::ACTIVE_LOG_FILE_NAME;
use kbots_core::{LogEntry, LogQuery};

#[derive(Debug, Clone)]
pub struct LogsViewOptions {
    pub log_dir: PathBuf,
    pub lines: usize,
    pub level: Option<String>,
    pub target: Option<String>,
    pub search: Option<String>,
    pub request_id: Option<String>,
    pub bot_id: Option<String>,
    pub thread_id: Option<String>,
    pub json: bool,
    pub follow: bool,
}

impl LogsViewOptions {
    pub fn to_query(&self) -> LogQuery {
        LogQuery {
            level: self.level.clone(),
            target: self.target.clone(),
            search: self.search.clone(),
            request_id: self.request_id.clone(),
            bot_id: self.bot_id.clone(),
            thread_id: self.thread_id.clone(),
            since_id: None,
            limit: Some(self.lines.max(1)),
        }
    }
}

/// Lists all JSONL log files in `log_dir` in chronological order (oldest archive -> active `kbots.jsonl`).
pub fn discover_log_files(log_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return Vec::new();
    };
    let mut rotated: Vec<(String, PathBuf)> = Vec::new();
    let mut active: Option<PathBuf> = None;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ACTIVE_LOG_FILE_NAME {
            active = Some(entry.path());
        } else if name.starts_with("kbots.") && name.ends_with(".jsonl") {
            rotated.push((name, entry.path()));
        }
    }

    rotated.sort_by(|a, b| a.0.cmp(&b.0));
    let mut files: Vec<PathBuf> = rotated.into_iter().map(|(_, p)| p).collect();
    if let Some(p) = active {
        files.push(p);
    }
    files
}

/// Reads and filters persisted JSONL log entries from `log_dir`, returning up to `limit` newest entries in chronological order.
pub fn read_persisted_logs(log_dir: &Path, query: &LogQuery) -> anyhow::Result<Vec<LogEntry>> {
    let files = discover_log_files(log_dir);
    let limit = query.limit.unwrap_or(100).max(1);
    let mut ring = std::collections::VecDeque::with_capacity(limit.min(4096));

    for path in files {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(entry) = serde_json::from_str::<LogEntry>(trimmed) else {
                continue;
            };
            if query.matches(&entry) {
                if ring.len() >= limit {
                    ring.pop_front();
                }
                ring.push_back(entry);
            }
        }
    }

    Ok(ring.into_iter().collect())
}

/// Formats a `LogEntry` into a concise, operator-friendly single-line representation.
pub fn format_log_entry_human(entry: &LogEntry) -> String {
    let mut out = format!(
        "{} {:<5} {} {}",
        entry.timestamp, entry.level, entry.target, entry.message
    );

    // Highlight key correlation fields from spans
    let mut ctx_parts: Vec<String> = Vec::new();
    for span in &entry.spans {
        for (k, v) in &span.fields {
            if matches!(
                k.as_str(),
                "request_id" | "workspace_id" | "bot_id" | "thread_id" | "routine_id" | "run_id"
            ) {
                ctx_parts.push(format!("{k}={}", compact_value(v)));
            }
        }
    }
    if !ctx_parts.is_empty() {
        out.push_str(" [");
        out.push_str(&ctx_parts.join(" "));
        out.push(']');
    }

    if !entry.fields.is_empty() {
        let field_parts: Vec<String> = entry
            .fields
            .iter()
            .map(|(k, v)| format!("{k}={}", compact_value(v)))
            .collect();
        out.push(' ');
        out.push_str(&field_parts.join(" "));
    }

    out
}

fn compact_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => {
            if s.contains(' ') || s.is_empty() {
                format!("{s:?}")
            } else {
                s.clone()
            }
        }
        other => other.to_string(),
    }
}

fn write_entry<W: Write>(writer: &mut W, entry: &LogEntry, json_mode: bool) -> anyhow::Result<()> {
    if json_mode {
        writeln!(writer, "{}", serde_json::to_string(entry)?)?;
    } else {
        writeln!(writer, "{}", format_log_entry_human(entry))?;
    }
    writer.flush()?;
    Ok(())
}

/// Runs the `kbots logs` operator inspection command (with optional `--follow` live tailing).
pub async fn run_logs_command(opts: LogsViewOptions) -> anyhow::Result<()> {
    let query = opts.to_query();
    let active_path = opts.log_dir.join(ACTIVE_LOG_FILE_NAME);
    let initial_entries = read_persisted_logs(&opts.log_dir, &query)?;

    let mut stdout = std::io::stdout().lock();
    if initial_entries.is_empty() && !opts.follow {
        if !opts.log_dir.exists() {
            writeln!(
                stdout,
                "No log directory found at {} (start `kbots serve` or pass `--log-dir`).",
                opts.log_dir.display()
            )?;
        } else {
            writeln!(
                stdout,
                "No matching log entries found in {}.",
                opts.log_dir.display()
            )?;
        }
        return Ok(());
    }

    for entry in &initial_entries {
        write_entry(&mut stdout, entry, opts.json)?;
    }
    drop(stdout);

    if !opts.follow {
        return Ok(());
    }

    let mut offset = fs::metadata(&active_path).map(|m| m.len()).unwrap_or(0);
    let mut follow_query = query;
    follow_query.since_id = None;
    follow_query.limit = None;

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            _ = &mut ctrl_c => {
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                if let Ok(meta) = fs::metadata(&active_path) {
                    let len = meta.len();
                    if len < offset {
                        // Log file rotated or truncated; start reading from beginning of new file.
                        offset = 0;
                    }
                    if len > offset
                        && let Ok(mut file) = File::open(&active_path)
                        && file.seek(SeekFrom::Start(offset)).is_ok()
                    {
                        let mut reader = BufReader::new(file);
                        let mut line = String::new();
                        let mut stdout = std::io::stdout().lock();
                        while let Ok(bytes) = reader.read_line(&mut line) {
                            if bytes == 0 {
                                break;
                            }
                            offset = offset.saturating_add(bytes as u64);
                            let trimmed = line.trim();
                            if !trimmed.is_empty()
                                && let Ok(entry) = serde_json::from_str::<LogEntry>(trimmed)
                                && follow_query.matches(&entry)
                            {
                                let _ = write_entry(&mut stdout, &entry, opts.json);
                            }
                            line.clear();
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use kbots_core::LogSpanSummary;
    use serde_json::json;

    use super::*;

    fn sample_entry(id: u64, level: &str, target: &str, msg: &str, req_id: &str) -> LogEntry {
        let mut span_fields = BTreeMap::new();
        span_fields.insert("request_id".to_string(), json!(req_id));
        let mut fields = BTreeMap::new();
        fields.insert("latency_ms".to_string(), json!(12));
        LogEntry {
            id,
            timestamp: format!("2026-12-14T12:00:{id:02}.000Z"),
            level: level.to_string(),
            target: target.to_string(),
            message: msg.to_string(),
            fields,
            spans: vec![LogSpanSummary {
                name: "http_request".to_string(),
                fields: span_fields,
            }],
            file: None,
            line: None,
        }
    }

    #[test]
    fn reads_rotated_and_active_jsonl_files_with_filters() {
        let dir = tempfile::tempdir().unwrap();
        let rotated = dir.path().join("kbots.20261214-110000-000-001.jsonl");
        let active = dir.path().join(ACTIVE_LOG_FILE_NAME);

        let e1 = sample_entry(1, "INFO", "kbots_server::http", "GET /api/health", "req_1");
        let e2 = sample_entry(2, "WARN", "kbots_sandbox::manager", "sandbox slow", "req_2");
        let e3 = sample_entry(
            3,
            "ERROR",
            "kbots_harness::rig",
            "rig runtime error",
            "req_3",
        );

        fs::write(
            &rotated,
            format!("{}\n", serde_json::to_string(&e1).unwrap()),
        )
        .unwrap();
        fs::write(
            &active,
            format!(
                "{}\n{}\n",
                serde_json::to_string(&e2).unwrap(),
                serde_json::to_string(&e3).unwrap()
            ),
        )
        .unwrap();

        let all = read_persisted_logs(dir.path(), &LogQuery::default()).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].id, 1);
        assert_eq!(all[2].id, 3);

        let warn_plus = read_persisted_logs(
            dir.path(),
            &LogQuery {
                level: Some("warn".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(warn_plus.len(), 2);

        let by_req = read_persisted_logs(
            dir.path(),
            &LogQuery {
                request_id: Some("req_2".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(by_req.len(), 1);
        assert_eq!(by_req[0].message, "sandbox slow");

        let rendered = format_log_entry_human(&e2);
        assert!(rendered.contains("WARN"));
        assert!(rendered.contains("kbots_sandbox::manager"));
        assert!(rendered.contains("[request_id=req_2]"));
        assert!(rendered.contains("latency_ms=12"));
    }
}
