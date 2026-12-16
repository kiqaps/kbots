use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber, span};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, reload};
use utoipa::ToSchema;

use crate::{CoreError, Result};

/// Default `EnvFilter` directive covering all `kbots` workspace crates without noisy third-party debug spam.
pub const DEFAULT_LOG_FILTER: &str = "info,kbots=debug,kbots_cli=debug,kbots_server=debug,kbots_harness=debug,kbots_sandbox=debug,kbots_routines=debug,kbots_integrations=debug,kbots_db=info,kbots_emulators=info,tower_http=warn,sqlx=warn";

pub const DEFAULT_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB
pub const DEFAULT_LOG_MAX_FILES: usize = 10;
pub const DEFAULT_RING_BUFFER_CAPACITY: usize = 2000;
pub const ACTIVE_LOG_FILE_NAME: &str = "kbots.jsonl";

const MAX_FIELD_STRING_LEN: usize = 4096;
const FILE_CHANNEL_CAPACITY: usize = 4096;
const BROADCAST_CHANNEL_CAPACITY: usize = 512;

/// Console output format for structured logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LogFormat {
    #[default]
    Compact,
    Pretty,
    Json,
}

impl LogFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Pretty => "pretty",
            Self::Json => "json",
        }
    }
}

impl fmt::Display for LogFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LogFormat {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" | "text" => Ok(Self::Compact),
            "pretty" => Ok(Self::Pretty),
            "json" | "jsonl" => Ok(Self::Json),
            other => Err(format!(
                "invalid log format '{other}'; expected one of: compact, pretty, json"
            )),
        }
    }
}

/// Builds an `EnvFilter` directive string from a coarse convenience level (`trace`, `debug`, `info`, `warn`, `error`).
pub fn build_filter_for_level(level: &str) -> Result<String> {
    match level.trim().to_ascii_lowercase().as_str() {
        "trace" => Ok(
            "info,kbots=trace,kbots_cli=trace,kbots_server=trace,kbots_harness=trace,kbots_sandbox=trace,kbots_routines=trace,kbots_integrations=trace,kbots_db=debug,kbots_emulators=debug,tower_http=debug,sqlx=warn"
                .to_string(),
        ),
        "debug" => Ok(
            "info,kbots=debug,kbots_cli=debug,kbots_server=debug,kbots_harness=debug,kbots_sandbox=debug,kbots_routines=debug,kbots_integrations=debug,kbots_db=debug,kbots_emulators=debug,tower_http=info,sqlx=warn"
                .to_string(),
        ),
        "info" => Ok(
            "info,kbots=info,kbots_cli=info,kbots_server=info,kbots_harness=info,kbots_sandbox=info,kbots_routines=info,kbots_integrations=info,kbots_db=info,kbots_emulators=info,tower_http=warn,sqlx=warn"
                .to_string(),
        ),
        "warn" | "warning" => Ok("warn".to_string()),
        "error" => Ok("error".to_string()),
        other => Err(CoreError::InvalidInput(format!(
            "invalid log level '{other}'; expected one of: trace, debug, info, warn, error"
        ))),
    }
}

/// Configuration for initializing the single-binary logging and observability pipeline.
#[derive(Debug, Clone)]
pub struct LogConfig {
    pub filter: String,
    pub format: LogFormat,
    pub log_dir: Option<PathBuf>,
    pub max_file_size_bytes: u64,
    pub max_files: usize,
    pub ring_buffer_capacity: usize,
    pub ansi: Option<bool>,
    pub console_enabled: bool,
    pub write_to_stderr: bool,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            filter: DEFAULT_LOG_FILTER.to_string(),
            format: LogFormat::Compact,
            log_dir: None,
            max_file_size_bytes: DEFAULT_LOG_MAX_BYTES,
            max_files: DEFAULT_LOG_MAX_FILES,
            ring_buffer_capacity: DEFAULT_RING_BUFFER_CAPACITY,
            ansi: None,
            console_enabled: true,
            write_to_stderr: true,
        }
    }
}

/// Active tracing span context captured alongside a structured log entry.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct LogSpanSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
}

/// Structured log record stored in the in-memory ring buffer, streamed via SSE, and persisted to JSONL.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct LogEntry {
    pub id: u64,
    pub timestamp: String,
    pub level: String,
    pub target: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<LogSpanSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// Filter parameters for querying recent or streaming log entries.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LogQuery {
    pub level: Option<String>,
    pub target: Option<String>,
    pub search: Option<String>,
    pub request_id: Option<String>,
    pub bot_id: Option<String>,
    pub thread_id: Option<String>,
    pub since_id: Option<u64>,
    pub limit: Option<usize>,
}

impl LogQuery {
    pub fn matches(&self, entry: &LogEntry) -> bool {
        if let Some(since_id) = self.since_id
            && entry.id <= since_id
        {
            return false;
        }
        if let Some(min_level) = &self.level
            && !level_meets_minimum(&entry.level, min_level)
        {
            return false;
        }
        if let Some(target_filter) = &self.target {
            let needle = target_filter.trim().to_ascii_lowercase();
            if !needle.is_empty() && !entry.target.to_ascii_lowercase().contains(&needle) {
                return false;
            }
        }
        if let Some(req_id) = &self.request_id {
            let needle = req_id.trim();
            if !needle.is_empty() && !entry_has_field_value(entry, "request_id", needle) {
                return false;
            }
        }
        if let Some(bot_id) = &self.bot_id {
            let needle = bot_id.trim();
            if !needle.is_empty() && !entry_has_field_value(entry, "bot_id", needle) {
                return false;
            }
        }
        if let Some(thread_id) = &self.thread_id {
            let needle = thread_id.trim();
            if !needle.is_empty() && !entry_has_field_value(entry, "thread_id", needle) {
                return false;
            }
        }
        if let Some(search) = &self.search {
            let needle = search.trim().to_ascii_lowercase();
            if !needle.is_empty() && !entry_matches_search(entry, &needle) {
                return false;
            }
        }
        true
    }
}

fn level_rank(level: &str) -> u8 {
    match level.trim().to_ascii_uppercase().as_str() {
        "TRACE" => 1,
        "DEBUG" => 2,
        "INFO" => 3,
        "WARN" | "WARNING" => 4,
        "ERROR" => 5,
        _ => 0,
    }
}

pub fn level_meets_minimum(entry_level: &str, min_level: &str) -> bool {
    let min_rank = level_rank(min_level);
    if min_rank == 0 {
        return true;
    }
    level_rank(entry_level) >= min_rank
}

fn value_matches_exact(val: &Value, expected: &str) -> bool {
    match val {
        Value::String(s) => s == expected,
        Value::Number(n) => n.to_string() == expected,
        Value::Bool(b) => (if *b { "true" } else { "false" }) == expected,
        Value::Null => expected == "null",
        other => serde_json::to_string(other).is_ok_and(|s| s == expected),
    }
}

fn entry_has_field_value(entry: &LogEntry, key: &str, expected: &str) -> bool {
    if entry
        .fields
        .get(key)
        .is_some_and(|v| value_matches_exact(v, expected))
    {
        return true;
    }
    entry.spans.iter().any(|s| {
        s.fields
            .get(key)
            .is_some_and(|v| value_matches_exact(v, expected))
    })
}

fn entry_matches_search(entry: &LogEntry, needle_lower: &str) -> bool {
    if entry.message.to_ascii_lowercase().contains(needle_lower)
        || entry.target.to_ascii_lowercase().contains(needle_lower)
        || entry.level.to_ascii_lowercase().contains(needle_lower)
    {
        return true;
    }
    for (k, v) in &entry.fields {
        if k.to_ascii_lowercase().contains(needle_lower)
            || v.to_string().to_ascii_lowercase().contains(needle_lower)
        {
            return true;
        }
    }
    for span in &entry.spans {
        if span.name.to_ascii_lowercase().contains(needle_lower) {
            return true;
        }
        for (k, v) in &span.fields {
            if k.to_ascii_lowercase().contains(needle_lower)
                || v.to_string().to_ascii_lowercase().contains(needle_lower)
            {
                return true;
            }
        }
    }
    false
}

/// Counts of emitted log entries grouped by severity level.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct LogLevelCounts {
    pub trace: u64,
    pub debug: u64,
    pub info: u64,
    pub warn: u64,
    pub error: u64,
}

/// Runtime observability and logging diagnostics snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LogStats {
    pub filter: String,
    pub format: String,
    pub log_file_path: Option<String>,
    pub total_events: u64,
    pub buffered_events: usize,
    pub buffer_capacity: usize,
    pub dropped_file_events: u64,
    pub levels: LogLevelCounts,
    pub started_at: String,
    pub pid: u32,
}

type ReloadFilterFn = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;

enum FileSinkCommand {
    Write(String),
    Flush(std_mpsc::SyncSender<()>),
    Shutdown(std_mpsc::SyncSender<()>),
}

struct LogHubInner {
    next_id: AtomicU64,
    ring_capacity: usize,
    ring: Mutex<VecDeque<LogEntry>>,
    tx: broadcast::Sender<LogEntry>,
    total_events: AtomicU64,
    trace_count: AtomicU64,
    debug_count: AtomicU64,
    info_count: AtomicU64,
    warn_count: AtomicU64,
    error_count: AtomicU64,
    dropped_file_events: AtomicU64,
    current_filter: Mutex<String>,
    format: LogFormat,
    log_file_path: Option<PathBuf>,
    started_at: String,
    pid: u32,
    reload_fn: Mutex<Option<ReloadFilterFn>>,
    file_tx: Mutex<Option<std_mpsc::SyncSender<FileSinkCommand>>>,
}

/// Shared handle providing in-memory log querying, live SSE subscription, diagnostics, and runtime filter reload.
#[derive(Clone)]
pub struct LogHub {
    inner: Arc<LogHubInner>,
}

impl fmt::Debug for LogHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogHub")
            .field("filter", &self.current_filter())
            .field("log_file_path", &self.inner.log_file_path)
            .field(
                "total_events",
                &self.inner.total_events.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl LogHub {
    /// Creates a standalone `LogHub` (used by tests or embedded `AppState::new` when `init_logging` was not called).
    pub fn new_unattached() -> Self {
        Self::new_with_options(
            DEFAULT_LOG_FILTER.to_string(),
            LogFormat::Compact,
            DEFAULT_RING_BUFFER_CAPACITY,
            None,
            None,
        )
    }

    fn new_with_options(
        filter: String,
        format: LogFormat,
        ring_capacity: usize,
        log_file_path: Option<PathBuf>,
        file_tx: Option<std_mpsc::SyncSender<FileSinkCommand>>,
    ) -> Self {
        let cap = ring_capacity.max(1);
        let (tx, _) = broadcast::channel(BROADCAST_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(LogHubInner {
                next_id: AtomicU64::new(1),
                ring_capacity: cap,
                ring: Mutex::new(VecDeque::with_capacity(cap.min(2048))),
                tx,
                total_events: AtomicU64::new(0),
                trace_count: AtomicU64::new(0),
                debug_count: AtomicU64::new(0),
                info_count: AtomicU64::new(0),
                warn_count: AtomicU64::new(0),
                error_count: AtomicU64::new(0),
                dropped_file_events: AtomicU64::new(0),
                current_filter: Mutex::new(filter),
                format,
                log_file_path,
                started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                pid: std::process::id(),
                reload_fn: Mutex::new(None),
                file_tx: Mutex::new(file_tx),
            }),
        }
    }

    fn set_reload_fn(&self, reload_fn: ReloadFilterFn) {
        if let Ok(mut guard) = self.inner.reload_fn.lock() {
            *guard = Some(reload_fn);
        }
    }

    /// Records a structured log entry into counters, ring buffer, live broadcast channel, and optional JSONL file sink.
    #[allow(clippy::too_many_arguments)]
    pub fn record_entry(
        &self,
        level: &Level,
        target: String,
        message: String,
        fields: BTreeMap<String, Value>,
        spans: Vec<LogSpanSummary>,
        file: Option<String>,
        line: Option<u32>,
    ) -> LogEntry {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        self.inner.total_events.fetch_add(1, Ordering::Relaxed);
        match *level {
            Level::TRACE => self.inner.trace_count.fetch_add(1, Ordering::Relaxed),
            Level::DEBUG => self.inner.debug_count.fetch_add(1, Ordering::Relaxed),
            Level::INFO => self.inner.info_count.fetch_add(1, Ordering::Relaxed),
            Level::WARN => self.inner.warn_count.fetch_add(1, Ordering::Relaxed),
            Level::ERROR => self.inner.error_count.fetch_add(1, Ordering::Relaxed),
        };

        let entry = LogEntry {
            id,
            timestamp: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            level: level.as_str().to_string(),
            target,
            message,
            fields,
            spans,
            file,
            line,
        };

        if let Ok(mut ring) = self.inner.ring.lock() {
            if ring.len() >= self.inner.ring_capacity {
                ring.pop_front();
            }
            ring.push_back(entry.clone());
        }

        let _ = self.inner.tx.send(entry.clone());

        if let Ok(guard) = self.inner.file_tx.lock()
            && let Some(file_tx) = guard.as_ref()
            && let Ok(serialized) = serde_json::to_string(&entry)
            && file_tx
                .try_send(FileSinkCommand::Write(serialized))
                .is_err()
        {
            self.inner
                .dropped_file_events
                .fetch_add(1, Ordering::Relaxed);
        }

        entry
    }

    /// Returns recent matching log entries in chronological order (oldest -> newest).
    pub fn recent(&self, query: &LogQuery) -> Vec<LogEntry> {
        let limit = query
            .limit
            .unwrap_or(200)
            .clamp(1, self.inner.ring_capacity);
        let Ok(ring) = self.inner.ring.lock() else {
            return Vec::new();
        };

        let mut matched: Vec<LogEntry> = ring
            .iter()
            .rev()
            .filter(|e| query.matches(e))
            .take(limit)
            .cloned()
            .collect();
        matched.reverse();
        matched
    }

    /// Subscribes to live structured log events.
    pub fn subscribe(&self) -> broadcast::Receiver<LogEntry> {
        self.inner.tx.subscribe()
    }

    /// Returns the currently active `EnvFilter` directive string.
    pub fn current_filter(&self) -> String {
        self.inner
            .current_filter
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| DEFAULT_LOG_FILTER.to_string())
    }

    /// Returns the active JSONL log file path, if file logging is enabled.
    pub fn log_file_path(&self) -> Option<PathBuf> {
        self.inner.log_file_path.clone()
    }

    /// Validates and applies a new `EnvFilter` directive live at runtime without restarting.
    pub fn reload_filter(&self, new_filter: &str) -> Result<LogStats> {
        let trimmed = new_filter.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidInput(
                "log filter directive cannot be empty".to_string(),
            ));
        }
        // Validate syntax upfront even if no reload handle is attached (e.g. in unit tests).
        EnvFilter::try_new(trimmed)
            .map_err(|e| CoreError::InvalidInput(format!("invalid log filter '{trimmed}': {e}")))?;

        let reload_fn = self.inner.reload_fn.lock().ok().and_then(|g| g.clone());
        if let Some(f) = reload_fn {
            f(trimmed)?;
        }

        if let Ok(mut guard) = self.inner.current_filter.lock() {
            *guard = trimmed.to_string();
        }

        Ok(self.stats())
    }

    /// Returns a diagnostics snapshot of counters, active filter, and ring buffer usage.
    pub fn stats(&self) -> LogStats {
        let buffered_events = self.inner.ring.lock().map(|g| g.len()).unwrap_or(0);
        LogStats {
            filter: self.current_filter(),
            format: self.inner.format.as_str().to_string(),
            log_file_path: self
                .inner
                .log_file_path
                .as_ref()
                .map(|p| p.display().to_string()),
            total_events: self.inner.total_events.load(Ordering::Relaxed),
            buffered_events,
            buffer_capacity: self.inner.ring_capacity,
            dropped_file_events: self.inner.dropped_file_events.load(Ordering::Relaxed),
            levels: LogLevelCounts {
                trace: self.inner.trace_count.load(Ordering::Relaxed),
                debug: self.inner.debug_count.load(Ordering::Relaxed),
                info: self.inner.info_count.load(Ordering::Relaxed),
                warn: self.inner.warn_count.load(Ordering::Relaxed),
                error: self.inner.error_count.load(Ordering::Relaxed),
            },
            started_at: self.inner.started_at.clone(),
            pid: self.inner.pid,
        }
    }

    /// Flushes any pending entries to the rotating JSONL log file.
    pub fn flush(&self) {
        let tx_opt = self.inner.file_tx.lock().ok().and_then(|g| g.clone());
        if let Some(tx) = tx_opt {
            let (ack_tx, ack_rx) = std_mpsc::sync_channel(1);
            if tx.send(FileSinkCommand::Flush(ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(Duration::from_secs(2));
            }
        }
    }
}

/// Guard that flushes and shuts down the background rotating log writer thread when dropped.
pub struct LoggingGuard {
    hub: LogHub,
    writer_handle: Option<JoinHandle<()>>,
}

impl LoggingGuard {
    pub fn flush(&self) {
        self.hub.flush();
    }
}

impl Drop for LoggingGuard {
    fn drop(&mut self) {
        let tx_opt = self
            .hub
            .inner
            .file_tx
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(tx) = tx_opt {
            let (ack_tx, ack_rx) = std_mpsc::sync_channel(1);
            if tx.send(FileSinkCommand::Shutdown(ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(Duration::from_secs(2));
            }
        }
        if let Some(handle) = self.writer_handle.take() {
            let _ = handle.join();
        }
    }
}

// ---------- Secret Redaction ----------

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    // Explicitly safe non-secret metric/boolean field names
    if matches!(
        lower.as_str(),
        "has_secrets"
            | "has_api_key"
            | "has_custom_headers"
            | "input_tokens"
            | "output_tokens"
            | "total_tokens"
            | "token_count"
            | "max_tokens"
            | "token_id"
            | "token_prefix"
            | "token_name"
    ) {
        return false;
    }
    lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("authorization")
        || lower.contains("cookie")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("private_key")
        || lower.contains("passphrase")
        || lower.contains("credential")
        || lower.contains("custom_headers")
        || lower.contains("code_verifier")
        || lower.contains("authorization_code")
        || lower.contains("user_code")
        || lower.contains("device_auth_id")
        || lower.starts_with("encrypted_")
}

/// Redacts common bearer/session/API token patterns inside arbitrary string log values.
pub fn redact_string_value(input: &str) -> String {
    let mut out = input.to_string();
    for prefix in [
        "Bearer ", "bearer ", "sk-", "kb_", "kbmcp_", "kbenv_", "cua_",
    ] {
        out = redact_prefixed_tokens(&out, prefix);
    }
    if out.len() > MAX_FIELD_STRING_LEN {
        let mut cut = MAX_FIELD_STRING_LEN;
        while cut > 0 && !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("...[truncated]");
    }
    out
}

fn redact_prefixed_tokens(input: &str, prefix: &str) -> String {
    if !input.contains(prefix) {
        return input.to_string();
    }
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        result.push_str(&rest[..idx]);
        result.push_str(prefix);
        let after = &rest[idx + prefix.len()..];
        let token_len = after
            .bytes()
            .take_while(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
            })
            .count();
        if token_len >= 6 {
            result.push_str("[REDACTED]");
            rest = &after[token_len..];
        } else {
            rest = after;
        }
    }
    result.push_str(rest);
    result
}

// ---------- Tracing Field Visitor & Custom Capture Layer ----------

#[derive(Default)]
struct StructuredFieldVisitor {
    message: Option<String>,
    fields: BTreeMap<String, Value>,
}

impl StructuredFieldVisitor {
    fn insert_value(&mut self, name: &str, value: Value) {
        if name == "message" {
            let s = match value {
                Value::String(s) => redact_string_value(&s),
                other => redact_string_value(&other.to_string()),
            };
            self.message = Some(s);
            return;
        }
        if is_sensitive_key(name) {
            self.fields
                .insert(name.to_string(), Value::String("[REDACTED]".to_string()));
            return;
        }
        let clean = match value {
            Value::String(s) => Value::String(redact_string_value(&s)),
            other => other,
        };
        self.fields.insert(name.to_string(), clean);
    }
}

impl Visit for StructuredFieldVisitor {
    fn record_f64(&mut self, field: &Field, value: f64) {
        if let Some(num) = serde_json::Number::from_f64(value) {
            self.insert_value(field.name(), Value::Number(num));
        } else {
            self.insert_value(field.name(), Value::String(value.to_string()));
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert_value(field.name(), Value::Number(value.into()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert_value(field.name(), Value::Number(value.into()));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert_value(field.name(), Value::Bool(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert_value(field.name(), Value::String(value.to_string()));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.insert_value(field.name(), Value::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.insert_value(field.name(), Value::String(format!("{value:?}")));
    }
}

#[derive(Default, Clone)]
struct SpanFieldsExtension {
    fields: BTreeMap<String, Value>,
}

/// Custom `tracing_subscriber::Layer` capturing structured events and span metadata into `LogHub`.
pub struct LogCaptureLayer {
    hub: LogHub,
}

impl LogCaptureLayer {
    pub fn new(hub: LogHub) -> Self {
        Self { hub }
    }
}

impl<S> Layer<S> for LogCaptureLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        if let Some(span_ref) = ctx.span(id) {
            let mut visitor = StructuredFieldVisitor::default();
            attrs.record(&mut visitor);
            let mut ext = span_ref.extensions_mut();
            ext.insert(SpanFieldsExtension {
                fields: visitor.fields,
            });
        }
    }

    fn on_record(&self, id: &span::Id, values: &span::Record<'_>, ctx: Context<'_, S>) {
        if let Some(span_ref) = ctx.span(id) {
            let mut visitor = StructuredFieldVisitor::default();
            values.record(&mut visitor);
            let mut ext = span_ref.extensions_mut();
            if let Some(existing) = ext.get_mut::<SpanFieldsExtension>() {
                for (k, v) in visitor.fields {
                    existing.fields.insert(k, v);
                }
            } else {
                ext.insert(SpanFieldsExtension {
                    fields: visitor.fields,
                });
            }
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut visitor = StructuredFieldVisitor::default();
        event.record(&mut visitor);

        let mut spans = Vec::new();
        if let Some(scope) = ctx.event_scope(event) {
            for span_ref in scope.from_root() {
                let fields = span_ref
                    .extensions()
                    .get::<SpanFieldsExtension>()
                    .map(|e| e.fields.clone())
                    .unwrap_or_default();
                spans.push(LogSpanSummary {
                    name: span_ref.name().to_string(),
                    fields,
                });
            }
        }

        let meta = event.metadata();
        let message = visitor.message.unwrap_or_default();
        self.hub.record_entry(
            meta.level(),
            meta.target().to_string(),
            message,
            visitor.fields,
            spans,
            meta.file().map(String::from),
            meta.line(),
        );
    }
}

// ---------- Rotating JSONL File Writer ----------

struct RotatingJsonlWriter {
    dir: PathBuf,
    active_path: PathBuf,
    max_file_size_bytes: u64,
    max_files: usize,
    current_date: String,
    current_size: u64,
    rotation_seq: u32,
    writer: BufWriter<File>,
}

impl RotatingJsonlWriter {
    fn open(dir: &Path, max_file_size_bytes: u64, max_files: usize) -> std::io::Result<Self> {
        fs::create_dir_all(dir)?;
        let active_path = dir.join(ACTIVE_LOG_FILE_NAME);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&active_path)?;
        let current_size = file.metadata().map(|m| m.len()).unwrap_or(0);
        let current_date = Utc::now().format("%Y%m%d").to_string();
        Ok(Self {
            dir: dir.to_path_buf(),
            active_path,
            max_file_size_bytes: max_file_size_bytes.max(1024),
            max_files,
            current_date,
            current_size,
            rotation_seq: 0,
            writer: BufWriter::new(file),
        })
    }

    fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        let today = Utc::now().format("%Y%m%d").to_string();
        let incoming_len = (line.len() + 1) as u64;
        if self.current_size > 0
            && (today != self.current_date
                || self.current_size.saturating_add(incoming_len) > self.max_file_size_bytes)
        {
            self.rotate(&today)?;
        }

        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.current_size = self.current_size.saturating_add(incoming_len);
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.writer.flush()
    }

    fn rotate(&mut self, new_date: &str) -> std::io::Result<()> {
        self.writer.flush()?;

        self.rotation_seq = self.rotation_seq.wrapping_add(1);
        let stamp = Utc::now().format("%Y%m%d-%H%M%S-%3f");
        let rotated_name = format!("kbots.{stamp}-{:03}.jsonl", self.rotation_seq);
        let rotated_path = self.dir.join(rotated_name);

        if self.active_path.exists() {
            fs::rename(&self.active_path, &rotated_path)?;
        }

        let new_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.active_path)?;
        self.writer = BufWriter::new(new_file);
        self.current_size = 0;
        self.current_date = new_date.to_string();

        self.prune_old_archives();
        Ok(())
    }

    fn prune_old_archives(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut archives: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("kbots.")
                    && name.ends_with(".jsonl")
                    && name != ACTIVE_LOG_FILE_NAME
                {
                    Some((name, e.path()))
                } else {
                    None
                }
            })
            .collect();

        archives.sort_by(|a, b| a.0.cmp(&b.0));
        if archives.len() > self.max_files {
            let to_remove = archives.len() - self.max_files;
            for (_, path) in archives.into_iter().take(to_remove) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn spawn_file_writer(
    dir: PathBuf,
    max_file_size_bytes: u64,
    max_files: usize,
) -> Result<(
    PathBuf,
    std_mpsc::SyncSender<FileSinkCommand>,
    JoinHandle<()>,
)> {
    let mut writer =
        RotatingJsonlWriter::open(&dir, max_file_size_bytes, max_files).map_err(|e| {
            CoreError::Internal(format!(
                "failed to open log directory {}: {e}",
                dir.display()
            ))
        })?;
    let active_path = writer.active_path.clone();
    let (tx, rx) = std_mpsc::sync_channel::<FileSinkCommand>(FILE_CHANNEL_CAPACITY);

    let handle = std::thread::Builder::new()
        .name("kbots-log-writer".to_string())
        .spawn(move || {
            let mut pending_lines: usize = 0;
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    FileSinkCommand::Write(line) => {
                        let _ = writer.write_line(&line);
                        pending_lines += 1;
                        // Drain immediately queued lines before flushing for high throughput + low latency.
                        while let Ok(next_cmd) = rx.try_recv() {
                            match next_cmd {
                                FileSinkCommand::Write(l) => {
                                    let _ = writer.write_line(&l);
                                    pending_lines += 1;
                                    if pending_lines >= 64 {
                                        let _ = writer.flush();
                                        pending_lines = 0;
                                    }
                                }
                                FileSinkCommand::Flush(ack) => {
                                    let _ = writer.flush();
                                    pending_lines = 0;
                                    let _ = ack.send(());
                                }
                                FileSinkCommand::Shutdown(ack) => {
                                    let _ = writer.flush();
                                    let _ = ack.send(());
                                    return;
                                }
                            }
                        }
                        if pending_lines > 0 {
                            let _ = writer.flush();
                            pending_lines = 0;
                        }
                    }
                    FileSinkCommand::Flush(ack) => {
                        let _ = writer.flush();
                        pending_lines = 0;
                        let _ = ack.send(());
                    }
                    FileSinkCommand::Shutdown(ack) => {
                        let _ = writer.flush();
                        let _ = ack.send(());
                        return;
                    }
                }
            }
            let _ = writer.flush();
        })
        .map_err(|e| CoreError::Internal(format!("failed to spawn log writer thread: {e}")))?;

    Ok((active_path, tx, handle))
}

/// Initializes the global `tracing` subscriber with:
/// - dynamically reloadable `EnvFilter`
/// - structured in-memory ring buffer & broadcast hub (`LogHub`)
/// - optional rotating JSONL log file on a background writer thread
/// - console `fmt` layer (`compact`, `pretty`, or `json`)
/// - global panic hook capturing panics into structured logs
pub fn init_logging(config: LogConfig) -> Result<(LogHub, LoggingGuard)> {
    let env_filter = EnvFilter::try_new(&config.filter).map_err(|e| {
        CoreError::InvalidInput(format!("invalid log filter '{}': {e}", config.filter))
    })?;

    let (active_path, file_tx, writer_handle) = match &config.log_dir {
        Some(dir) => {
            let (path, tx, handle) =
                spawn_file_writer(dir.clone(), config.max_file_size_bytes, config.max_files)?;
            (Some(path), Some(tx), Some(handle))
        }
        None => (None, None, None),
    };

    let hub = LogHub::new_with_options(
        config.filter.clone(),
        config.format,
        config.ring_buffer_capacity,
        active_path,
        file_tx,
    );

    let (filter_layer, reload_handle) = reload::Layer::new(env_filter);
    hub.set_reload_fn(Arc::new(move |directive: &str| {
        let parsed = EnvFilter::try_new(directive).map_err(|e| {
            CoreError::InvalidInput(format!("invalid log filter '{directive}': {e}"))
        })?;
        reload_handle
            .reload(parsed)
            .map_err(|e| CoreError::Internal(format!("failed to reload log filter: {e}")))
    }));

    let capture_layer = LogCaptureLayer::new(hub.clone());

    let use_ansi = config.ansi.unwrap_or_else(|| {
        if config.write_to_stderr {
            std::io::stderr().is_terminal()
        } else {
            std::io::stdout().is_terminal()
        }
    });

    let console_layer = if config.console_enabled {
        let layer = if config.write_to_stderr {
            match config.format {
                LogFormat::Compact => tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_ansi(use_ansi)
                    .with_target(true)
                    .compact()
                    .boxed(),
                LogFormat::Pretty => tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_ansi(use_ansi)
                    .with_target(true)
                    .pretty()
                    .boxed(),
                LogFormat::Json => tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_ansi(false)
                    .with_target(true)
                    .json()
                    .with_current_span(true)
                    .with_span_list(true)
                    .boxed(),
            }
        } else {
            match config.format {
                LogFormat::Compact => tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stdout)
                    .with_ansi(use_ansi)
                    .with_target(true)
                    .compact()
                    .boxed(),
                LogFormat::Pretty => tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stdout)
                    .with_ansi(use_ansi)
                    .with_target(true)
                    .pretty()
                    .boxed(),
                LogFormat::Json => tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stdout)
                    .with_ansi(false)
                    .with_target(true)
                    .json()
                    .with_current_span(true)
                    .with_span_list(true)
                    .boxed(),
            }
        };
        Some(layer)
    } else {
        None
    };

    tracing_subscriber::registry()
        .with(filter_layer)
        .with(capture_layer)
        .with(console_layer)
        .try_init()
        .map_err(|e| {
            CoreError::Internal(format!("failed to initialize tracing subscriber: {e}"))
        })?;

    install_panic_hook(hub.clone());

    let guard = LoggingGuard {
        hub: hub.clone(),
        writer_handle,
    };

    Ok((hub, guard))
}

/// Installs a global panic hook that records panics through `tracing::error!` and flushes the `LogHub` file sink.
pub fn install_panic_hook(hub: LogHub) {
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let payload = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let location = panic_info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let backtrace = std::backtrace::Backtrace::capture();

        tracing::error!(
            target: "kbots::panic",
            location = %location,
            payload = %payload,
            backtrace = %backtrace,
            "unhandled process panic"
        );
        hub.flush();
        previous_hook(panic_info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sensitive_keys_and_token_patterns() {
        assert!(is_sensitive_key("password"));
        assert!(is_sensitive_key("Authorization"));
        assert!(is_sensitive_key("cua_env_token"));
        assert!(is_sensitive_key("encrypted_secrets_blob"));
        assert!(is_sensitive_key("api_key"));
        assert!(is_sensitive_key("custom_headers"));
        assert!(is_sensitive_key("code_verifier"));
        assert!(is_sensitive_key("authorization_code"));
        assert!(is_sensitive_key("user_code"));
        assert!(is_sensitive_key("device_auth_id"));
        assert!(!is_sensitive_key("has_secrets"));
        assert!(!is_sensitive_key("has_api_key"));
        assert!(!is_sensitive_key("has_custom_headers"));
        assert!(!is_sensitive_key("input_tokens"));
        assert!(!is_sensitive_key("output_tokens"));
        assert!(!is_sensitive_key("token_id"));

        let scrubbed = redact_string_value(
            "failed with Bearer supersecret12345 and sk-proj-secretkey99 and token kb_abcdef123456 and kbmcp_xyz9876543 and kbenv_envsecret42",
        );
        assert!(scrubbed.contains("Bearer [REDACTED]"));
        assert!(scrubbed.contains("sk-[REDACTED]"));
        assert!(scrubbed.contains("kb_[REDACTED]"));
        assert!(scrubbed.contains("kbmcp_[REDACTED]"));
        assert!(scrubbed.contains("kbenv_[REDACTED]"));
        assert!(!scrubbed.contains("supersecret12345"));
        assert!(!scrubbed.contains("secretkey99"));
        assert!(!scrubbed.contains("abcdef123456"));
        assert!(!scrubbed.contains("envsecret42"));
    }

    #[test]
    fn capture_layer_records_events_spans_and_redaction_and_filtering() {
        let hub =
            LogHub::new_with_options("debug".to_string(), LogFormat::Compact, 100, None, None);
        let (filter_layer, reload_handle) = reload::Layer::new(EnvFilter::new("debug"));
        hub.set_reload_fn(Arc::new(move |directive: &str| {
            let parsed = EnvFilter::try_new(directive)
                .map_err(|e| CoreError::InvalidInput(e.to_string()))?;
            reload_handle
                .reload(parsed)
                .map_err(|e| CoreError::Internal(e.to_string()))
        }));

        let subscriber = tracing_subscriber::registry()
            .with(filter_layer)
            .with(LogCaptureLayer::new(hub.clone()));

        tracing::subscriber::with_default(subscriber, || {
            let span =
                tracing::info_span!("http_request", request_id = "req_01TEST", bot_id = "bot_42");
            let _enter = span.enter();
            tracing::info!(
                target: "kbots_server::auth",
                user_email = "alice@example.com",
                password = "super-secret-password",
                has_secrets = true,
                "user logged in"
            );
            tracing::warn!(
                target: "kbots_sandbox::manager",
                thread_id = "thr_99",
                "sandbox lease delayed"
            );

            // Dynamically tighten filter to error only
            hub.reload_filter("error").unwrap();
            tracing::info!(target: "kbots_server::auth", "should be filtered out");
            tracing::error!(target: "kbots_server::auth", "critical auth failure");
        });

        let all = hub.recent(&LogQuery::default());
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].message, "user logged in");
        assert_eq!(
            all[0].fields.get("password"),
            Some(&Value::String("[REDACTED]".to_string()))
        );
        assert_eq!(all[0].fields.get("has_secrets"), Some(&Value::Bool(true)));
        assert_eq!(all[0].spans.len(), 1);
        assert_eq!(all[0].spans[0].name, "http_request");
        assert_eq!(
            all[0].spans[0].fields.get("request_id"),
            Some(&Value::String("req_01TEST".to_string()))
        );

        let by_req = hub.recent(&LogQuery {
            request_id: Some("req_01TEST".to_string()),
            ..Default::default()
        });
        assert_eq!(by_req.len(), 3);

        let warn_plus = hub.recent(&LogQuery {
            level: Some("warn".to_string()),
            ..Default::default()
        });
        assert_eq!(warn_plus.len(), 2);

        let by_thread = hub.recent(&LogQuery {
            thread_id: Some("thr_99".to_string()),
            ..Default::default()
        });
        assert_eq!(by_thread.len(), 1);
        assert_eq!(by_thread[0].message, "sandbox lease delayed");

        let stats = hub.stats();
        assert_eq!(stats.total_events, 3);
        assert_eq!(stats.levels.info, 1);
        assert_eq!(stats.levels.warn, 1);
        assert_eq!(stats.levels.error, 1);
        assert_eq!(stats.filter, "error");
    }

    #[test]
    fn rotating_jsonl_writer_rotates_and_prunes_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let (path, tx, handle) = spawn_file_writer(dir.path().to_path_buf(), 1024, 2).unwrap();
        assert_eq!(path, dir.path().join(ACTIVE_LOG_FILE_NAME));

        let hub = LogHub::new_with_options(
            "info".to_string(),
            LogFormat::Json,
            100,
            Some(path.clone()),
            Some(tx),
        );
        let guard = LoggingGuard {
            hub: hub.clone(),
            writer_handle: Some(handle),
        };

        for i in 0..40 {
            let mut fields = BTreeMap::new();
            fields.insert("seq".to_string(), Value::Number(i.into()));
            fields.insert("payload".to_string(), Value::String("x".repeat(120)));
            hub.record_entry(
                &Level::INFO,
                "kbots_core::test".to_string(),
                format!("event #{i}"),
                fields,
                Vec::new(),
                None,
                None,
            );
        }

        drop(guard);

        let files: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();

        assert!(files.contains(&ACTIVE_LOG_FILE_NAME.to_string()));
        let rotated_count = files
            .iter()
            .filter(|f| {
                f.starts_with("kbots.") && f.ends_with(".jsonl") && *f != ACTIVE_LOG_FILE_NAME
            })
            .count();
        assert!(rotated_count >= 1, "expected at least one rotated archive");
        assert!(
            rotated_count <= 2,
            "expected archive pruning to keep <= 2 rotated files, got {rotated_count}"
        );

        let active_contents = fs::read_to_string(&path).unwrap();
        assert!(!active_contents.is_empty());
        for line in active_contents.lines() {
            let parsed: LogEntry = serde_json::from_str(line).unwrap();
            assert_eq!(parsed.target, "kbots_core::test");
        }
    }
}
