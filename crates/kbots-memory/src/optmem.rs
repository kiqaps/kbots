use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use kbots_core::{CoreError, Result};
use regex::RegexBuilder;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

/// Fixed-width byte size of a single record in `LOG.txt` (1:1 OptMem compatibility).
pub const LOG_REC: usize = 320;
/// Fixed-width byte size of a single summary record in `TREE/<size>` (1:1 OptMem compatibility).
pub const TREE_REC: usize = 288;
/// Blocks up to this many memories compress directly from `LOG.txt`; larger blocks compress from their two child summaries.
pub const RAW_MAX: usize = 16;

pub const DEFAULT_WAKE_LINES: usize = 96;
pub const DEFAULT_ENTRY_CHARS: usize = 280;
pub const DEFAULT_PART_CHARS: usize = 20_000;
pub const DEFAULT_PART_LINES: usize = 500;

/// Maximum allowed `ENTRY_CHARS` = `min(TREE_REC - 8, LOG_REC - 40)` = 280 bytes.
pub const MAX_ENTRY_CHARS: usize = if TREE_REC - 8 < LOG_REC - 40 {
    TREE_REC - 8
} else {
    LOG_REC - 40
};

const KNOB_META: [(&str, usize, &str); 4] = [
    (
        "WAKE_LINES",
        DEFAULT_WAKE_LINES,
        "the memory context: how many lines wake prints",
    ),
    (
        "ENTRY_CHARS",
        DEFAULT_ENTRY_CHARS,
        "the longest one memory may be, in bytes",
    ),
    (
        "PART_CHARS",
        DEFAULT_PART_CHARS,
        "output paging: largest part, in bytes",
    ),
    (
        "PART_LINES",
        DEFAULT_PART_LINES,
        "output paging: largest part, in lines",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OptMemConfig {
    pub wake_lines: usize,
    pub entry_chars: usize,
    pub part_chars: usize,
    pub part_lines: usize,
    pub wake_lines_default: usize,
    pub entry_chars_default: usize,
    pub part_chars_default: usize,
    pub part_lines_default: usize,
    pub max_entry_chars: usize,
    pub overrides: BTreeMap<String, usize>,
}

impl OptMemConfig {
    pub fn from_overrides(overrides: BTreeMap<String, usize>) -> Self {
        Self {
            wake_lines: overrides
                .get("WAKE_LINES")
                .copied()
                .unwrap_or(DEFAULT_WAKE_LINES),
            entry_chars: overrides
                .get("ENTRY_CHARS")
                .copied()
                .unwrap_or(DEFAULT_ENTRY_CHARS),
            part_chars: overrides
                .get("PART_CHARS")
                .copied()
                .unwrap_or(DEFAULT_PART_CHARS),
            part_lines: overrides
                .get("PART_LINES")
                .copied()
                .unwrap_or(DEFAULT_PART_LINES),
            wake_lines_default: DEFAULT_WAKE_LINES,
            entry_chars_default: DEFAULT_ENTRY_CHARS,
            part_chars_default: DEFAULT_PART_CHARS,
            part_lines_default: DEFAULT_PART_LINES,
            max_entry_chars: MAX_ENTRY_CHARS,
            overrides,
        }
    }
}

fn deserialize_double_option<'de, T, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct OptMemConfigUpdate {
    #[serde(
        default,
        alias = "WAKE_LINES",
        deserialize_with = "deserialize_double_option"
    )]
    #[schema(value_type = Option<usize>, nullable = true)]
    pub wake_lines: Option<Option<usize>>,
    #[serde(
        default,
        alias = "ENTRY_CHARS",
        deserialize_with = "deserialize_double_option"
    )]
    #[schema(value_type = Option<usize>, nullable = true)]
    pub entry_chars: Option<Option<usize>>,
    #[serde(
        default,
        alias = "PART_CHARS",
        deserialize_with = "deserialize_double_option"
    )]
    #[schema(value_type = Option<usize>, nullable = true)]
    pub part_chars: Option<Option<usize>>,
    #[serde(
        default,
        alias = "PART_LINES",
        deserialize_with = "deserialize_double_option"
    )]
    #[schema(value_type = Option<usize>, nullable = true)]
    pub part_lines: Option<Option<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MemoryEntry {
    pub id: usize,
    pub date: String,
    pub text: String,
}

impl MemoryEntry {
    pub fn format_line(&self) -> String {
        format!("#{} {} {}", self.id, self.date, self.text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakeItem {
    Memory {
        id: usize,
        date: String,
        text: String,
    },
    Summary {
        block_id: String,
        lo: usize,
        hi_inclusive: usize,
        size: usize,
        summary: Option<String>,
        pending: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PendingCompression {
    pub block_id: String,
    pub lo: usize,
    pub hi_inclusive: usize,
    pub size: usize,
    pub remaining_after: usize,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WakeView {
    pub total_memories: usize,
    pub items: Vec<WakeItem>,
    pub pending_compressions: usize,
    pub next_pending: Option<PendingCompression>,
    pub config: OptMemConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NoteResult {
    pub entry: MemoryEntry,
    pub pending_compressions: usize,
    pub next_pending: Option<PendingCompression>,
}

impl NoteResult {
    pub fn format_mcp_output(&self) -> String {
        let mut out = format!("Saved as #{}.", self.entry.id);
        if let Some(ref next) = self.next_pending {
            out.push_str("\n\n");
            out.push_str(&next.prompt);
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NapStatus {
    PromptOnly,
    Saved,
    AlreadySettled,
    Raced,
    NothingPending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NapResult {
    pub status: NapStatus,
    pub message: Option<String>,
    pub pending_compressions: usize,
    pub next_pending: Option<PendingCompression>,
}

impl NapResult {
    pub fn format_mcp_output(&self) -> String {
        match (&self.message, &self.next_pending) {
            (Some(msg), Some(next)) => format!("{msg}\n\n{}", next.prompt),
            (Some(msg), None) if self.status == NapStatus::NothingPending => msg.clone(),
            (Some(msg), None) => format!("{msg}\nNothing left to compress."),
            (None, Some(next)) => next.prompt.clone(),
            (None, None) => "Nothing left to compress.".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RecallResult {
    pub query: String,
    pub matches: Vec<MemoryEntry>,
    pub total_hits: usize,
    pub truncated: bool,
}

impl RecallResult {
    pub fn format_mcp_output(&self) -> String {
        if self.total_hits == 0 {
            return "No match.".to_string();
        }
        let mut lines: Vec<String> = self.matches.iter().map(MemoryEntry::format_line).collect();
        if self.truncated {
            lines.push(format!(
                "Newest {} of {}. Narrow the regex.",
                self.matches.len(),
                plural(self.total_hits, "match")
            ));
        } else {
            lines.push(format!("{}.", plural(self.total_hits, "match")));
        }
        lines.join("\n")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ZoomResult {
    pub block_id: String,
    pub lo: usize,
    pub hi_inclusive: usize,
    pub size: usize,
    pub children: Vec<WakeItem>,
}

impl ZoomResult {
    pub fn format_mcp_output(&self) -> String {
        self.children
            .iter()
            .map(|item| match item {
                WakeItem::Memory { id, date, text } => format!("#{id} {date} {text}"),
                WakeItem::Summary {
                    block_id, summary, ..
                } => format!(
                    "#{block_id} {}",
                    summary.as_deref().unwrap_or("not compressed yet")
                ),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ForgetResult {
    pub forgotten_blocks: Vec<String>,
    pub pending_compressions: usize,
    pub next_pending: Option<PendingCompression>,
}

impl ForgetResult {
    pub fn format_mcp_output(&self) -> String {
        let first = self
            .forgotten_blocks
            .first()
            .map(String::as_str)
            .unwrap_or("unknown");
        let mut out = format!(
            "Forgot {}, from {first} up.",
            plural(self.forgotten_blocks.len(), "summary")
        );
        if let Some(ref next) = self.next_pending {
            out.push_str("\n\n");
            out.push_str(&next.prompt);
        }
        out
    }
}

/// Format an aligned half-open block `[lo, hi)` as OptMem's inclusive `<lo>-<hi-1>` block ID.
pub fn format_block_id(lo: usize, hi: usize) -> String {
    format!("{lo}-{}", hi.saturating_sub(1))
}

/// Parse an inclusive `<lo>-<hi>` OptMem block ID into half-open `(lo, hi_exclusive)`,
/// verifying aligned power-of-two shape (`size >= 2`, `size.is_power_of_two()`, `lo % size == 0`).
pub fn parse_block_id(raw: &str) -> Result<(usize, usize)> {
    let Some((lo_s, hi_s)) = raw.split_once('-') else {
        return Err(CoreError::InvalidInput(format!(
            "'{raw}' is not a block id. Expected '<lo>-<hi>' like '0-1' or '16-31'."
        )));
    };
    if lo_s.is_empty()
        || hi_s.is_empty()
        || !lo_s.bytes().all(|b| b.is_ascii_digit())
        || !hi_s.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(CoreError::InvalidInput(format!(
            "'{raw}' is not a block id. Expected '<lo>-<hi>' like '0-1' or '16-31'."
        )));
    }
    let lo: usize = lo_s.parse().map_err(|_| {
        CoreError::InvalidInput(format!("'{raw}' contains an out-of-range block index."))
    })?;
    let hi_incl: usize = hi_s.parse().map_err(|_| {
        CoreError::InvalidInput(format!("'{raw}' contains an out-of-range block index."))
    })?;
    let hi = hi_incl.checked_add(1).ok_or_else(|| {
        CoreError::InvalidInput(format!("'{raw}' contains an out-of-range block index."))
    })?;
    if hi <= lo {
        return Err(CoreError::InvalidInput(format!(
            "{raw} is not a block. Copy the id printed by wake, like 16-31."
        )));
    }
    let size = hi - lo;
    if size < 2 || !size.is_power_of_two() || !lo.is_multiple_of(size) {
        return Err(CoreError::InvalidInput(format!(
            "{raw} is not a block. Copy the id printed by wake, like 16-31."
        )));
    }
    Ok((lo, hi))
}

fn cover_alpha(total: usize, alpha: f64) -> Vec<(usize, usize)> {
    let mut root = 1usize;
    while root < total {
        root *= 2;
    }
    let mut out = Vec::new();
    let mut stack = vec![(0usize, root)];
    while let Some((lo, hi)) = stack.pop() {
        if lo >= total {
            continue;
        }
        let size = hi - lo;
        if size > 1 && (hi > total || (size as f64) > alpha * ((total - lo) as f64)) {
            let mid = (lo + hi) / 2;
            stack.push((mid, hi));
            stack.push((lo, mid));
        } else {
            out.push((lo, hi));
        }
    }
    out.sort_unstable();
    out
}

/// Exact OptMem power-of-two `cover(T, budget)` algorithm:
/// tiles `[0, total)` with at most `budget` aligned power-of-two blocks, finest near `total`,
/// then spends any remaining line budget by splitting the newest non-unit block.
pub fn cover(total: usize, budget: usize) -> Vec<(usize, usize)> {
    if total == 0 || budget == 0 {
        return Vec::new();
    }
    if total <= budget {
        return (0..total).map(|i| (i, i + 1)).collect();
    }
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    for _ in 0..60 {
        let mid = (lo + hi) / 2.0;
        if cover_alpha(total, mid).len() > budget {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let mut out = cover_alpha(total, hi);
    while out.len() < budget {
        let Some(idx) = out.iter().rposition(|&(a, b)| b - a > 1) else {
            break;
        };
        let (a, b) = out[idx];
        let mid = (a + b) / 2;
        out.splice(idx..=idx, [(a, mid), (mid, b)]);
    }
    out
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        return format!("1 {word}");
    }
    if let Some(stem) = word.strip_suffix('y') {
        format!("{n} {stem}ies")
    } else if word.ends_with('s') || word.ends_with('h') || word.ends_with('x') {
        format!("{n} {word}es")
    } else {
        format!("{n} {word}s")
    }
}

fn validate_knob(name: &str, value: usize, where_prefix: &str) -> Result<usize> {
    if value < 1 {
        return Err(CoreError::InvalidInput(format!(
            "{where_prefix}{name} must be a positive whole number, not '{value}'."
        )));
    }
    if name == "ENTRY_CHARS" && value > MAX_ENTRY_CHARS {
        return Err(CoreError::InvalidInput(format!(
            "{where_prefix}ENTRY_CHARS is at most {MAX_ENTRY_CHARS}: a memory has to fit the fixed-width records."
        )));
    }
    Ok(value)
}

fn check_entry_text(raw: &str, entry_chars: usize) -> Result<String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(CoreError::InvalidInput(
            "Empty. A memory is one line of text.".to_string(),
        ));
    }
    if text.contains('\n') || text.contains('\r') {
        let lines = text.matches('\n').count() + 1;
        return Err(CoreError::InvalidInput(format!(
            "{lines} lines. A memory is one line: merge them, or note them separately."
        )));
    }
    let byte_len = text.len();
    if byte_len > entry_chars {
        return Err(CoreError::InvalidInput(format!(
            "Too long: {byte_len} bytes, limit {entry_chars}. Accented characters cost 2 bytes. Compress it further."
        )));
    }
    Ok(text.to_string())
}

fn pad_record(text: &str, rec_size: usize) -> Result<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() > rec_size - 1 {
        return Err(CoreError::InvalidInput(format!(
            "Too long: {} bytes. The record holds {}.",
            bytes.len(),
            rec_size - 1
        )));
    }
    let mut out = Vec::with_capacity(rec_size);
    out.extend_from_slice(bytes);
    out.resize(rec_size - 1, b' ');
    out.push(b'\n');
    Ok(out)
}

fn parse_log_record(chunk: &[u8]) -> Result<MemoryEntry> {
    let raw = std::str::from_utf8(chunk)
        .map_err(|e| CoreError::Internal(format!("corrupt UTF-8 in OptMem LOG.txt record: {e}")))?
        .trim_end();
    let (head, rest) = raw
        .split_once(' ')
        .ok_or_else(|| CoreError::Internal(format!("malformed OptMem LOG.txt record: '{raw}'")))?;
    let id_str = head.strip_prefix('#').ok_or_else(|| {
        CoreError::Internal(format!("malformed OptMem LOG.txt record id: '{head}'"))
    })?;
    let id: usize = id_str.parse().map_err(|e| {
        CoreError::Internal(format!("malformed OptMem LOG.txt record id '{head}': {e}"))
    })?;
    let (date, text) = rest.split_once(' ').unwrap_or((rest, ""));
    Ok(MemoryEntry {
        id,
        date: date.to_string(),
        text: text.to_string(),
    })
}

fn file_record_count(path: &Path, rec_size: usize) -> Result<usize> {
    match fs::metadata(path) {
        Ok(meta) => Ok((meta.len() as usize) / rec_size),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(CoreError::Internal(format!(
            "failed to stat {}: {e}",
            path.display()
        ))),
    }
}

/// Drops any partial trailing record left by a crash. Must only be called while holding `.lock`.
fn repair_file(path: &Path, rec_size: usize) -> Result<()> {
    let len = match fs::metadata(path) {
        Ok(meta) => meta.len() as usize,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(CoreError::Internal(format!(
                "failed to stat {} for repair: {e}",
                path.display()
            )));
        }
    };
    let rem = len % rec_size;
    if rem != 0 {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| {
                CoreError::Internal(format!("failed to open {} for repair: {e}", path.display()))
            })?;
        file.set_len((len - rem) as u64).map_err(|e| {
            CoreError::Internal(format!("failed to truncate {}: {e}", path.display()))
        })?;
        file.sync_all()
            .map_err(|e| CoreError::Internal(format!("failed to fsync {}: {e}", path.display())))?;
    }
    Ok(())
}

/// Native Rust OptMem store backed by a bot's host-only `memory/` directory.
#[derive(Debug, Clone)]
pub struct OptMemStore {
    dir: PathBuf,
}

impl OptMemStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.join("LOG.txt")
    }

    pub fn tree_dir(&self) -> PathBuf {
        self.dir.join("TREE")
    }

    pub fn tree_path(&self, size: usize) -> PathBuf {
        self.tree_dir().join(size.to_string())
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join("config")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(".lock")
    }

    /// Idempotently creates `TREE/`, `LOG.txt`, and default `config` if missing.
    pub fn ensure_initialized(&self) -> Result<()> {
        fs::create_dir_all(self.tree_dir()).map_err(|e| {
            CoreError::Internal(format!(
                "failed to create OptMem TREE dir {}: {e}",
                self.tree_dir().display()
            ))
        })?;
        let log_p = self.log_path();
        if !log_p.exists() {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_p)
                .map_err(|e| {
                    CoreError::Internal(format!(
                        "failed to create OptMem LOG.txt {}: {e}",
                        log_p.display()
                    ))
                })?;
        }
        let cfg_p = self.config_path();
        if !cfg_p.exists() {
            let _lock = self.lock_exclusive()?;
            if !cfg_p.exists() {
                self.write_config_locked(&BTreeMap::new())?;
            }
        }
        Ok(())
    }

    /// Acquires an exclusive advisory OS lock on `.lock` (opened in append mode so it is never truncated).
    fn lock_exclusive(&self) -> Result<File> {
        fs::create_dir_all(&self.dir).map_err(|e| {
            CoreError::Internal(format!(
                "failed to ensure OptMem dir {}: {e}",
                self.dir.display()
            ))
        })?;
        let lock_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.lock_path())
            .map_err(|e| {
                CoreError::Internal(format!(
                    "failed to open OptMem lock {}: {e}",
                    self.lock_path().display()
                ))
            })?;
        lock_file.lock().map_err(|e| {
            CoreError::Internal(format!(
                "failed to lock OptMem store {}: {e}",
                self.lock_path().display()
            ))
        })?;
        Ok(lock_file)
    }

    pub fn overrides(&self) -> Result<BTreeMap<String, usize>> {
        let p = self.config_path();
        let content = match fs::read_to_string(&p) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => {
                return Err(CoreError::Internal(format!(
                    "failed to read OptMem config {}: {e}",
                    p.display()
                )));
            }
        };
        let mut out = BTreeMap::new();
        for (idx, raw_line) in content.lines().enumerate() {
            let line_no = idx + 1;
            let stripped = raw_line.split('#').next().unwrap_or("").trim();
            let Some((k_raw, v_raw)) = stripped.split_once('=') else {
                continue;
            };
            let k = k_raw.trim().to_ascii_uppercase();
            let v_str = v_raw.trim();
            let where_prefix = format!("config line {line_no}: ");
            if !KNOB_META.iter().any(|(name, _, _)| *name == k) {
                let valid = KNOB_META
                    .iter()
                    .map(|(n, _, _)| *n)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(CoreError::InvalidInput(format!(
                    "{where_prefix}{k} is not a size. Delete the line, or name one of: {valid}."
                )));
            }
            if v_str.is_empty() || !v_str.bytes().all(|b| b.is_ascii_digit()) {
                return Err(CoreError::InvalidInput(format!(
                    "{where_prefix}{k} must be a positive whole number, not '{v_str}'."
                )));
            }
            let parsed: usize = v_str.parse().map_err(|_| {
                CoreError::InvalidInput(format!(
                    "{where_prefix}{k} must be a positive whole number, not '{v_str}'."
                ))
            })?;
            let validated = validate_knob(&k, parsed, &where_prefix)?;
            out.insert(k, validated);
        }
        Ok(out)
    }

    pub fn config(&self) -> Result<OptMemConfig> {
        Ok(OptMemConfig::from_overrides(self.overrides()?))
    }

    fn write_config_locked(&self, overrides: &BTreeMap<String, usize>) -> Result<()> {
        let mut lines = vec![
            "# OptMem sizes for this memory. A commented line means: follow the".to_string(),
            "# tool's default. Edit via kbots Memory config.".to_string(),
            String::new(),
        ];
        for (name, default, desc) in KNOB_META {
            let prefix = if overrides.contains_key(name) {
                ""
            } else {
                "# "
            };
            let val = overrides.get(name).copied().unwrap_or(default);
            lines.push(format!("{prefix:<2}{name:<12} = {val:<6} # {desc}"));
        }
        let body = format!("{}\n", lines.join("\n"));
        let p = self.config_path();
        let tmp = self.dir.join("config.tmp");
        {
            let mut f = File::create(&tmp).map_err(|e| {
                CoreError::Internal(format!("failed to write temp OptMem config: {e}"))
            })?;
            f.write_all(body.as_bytes()).map_err(|e| {
                CoreError::Internal(format!("failed to write temp OptMem config: {e}"))
            })?;
            f.sync_all().map_err(|e| {
                CoreError::Internal(format!("failed to fsync temp OptMem config: {e}"))
            })?;
        }
        fs::rename(&tmp, &p).map_err(|e| {
            CoreError::Internal(format!(
                "failed to replace OptMem config {}: {e}",
                p.display()
            ))
        })?;
        Ok(())
    }

    pub fn update_config(&self, patch: &OptMemConfigUpdate) -> Result<OptMemConfig> {
        self.ensure_initialized()?;
        let _lock = self.lock_exclusive()?;
        let mut over = self.overrides()?;
        let updates = [
            ("WAKE_LINES", patch.wake_lines),
            ("ENTRY_CHARS", patch.entry_chars),
            ("PART_CHARS", patch.part_chars),
            ("PART_LINES", patch.part_lines),
        ];
        let mut changed = false;
        for (name, field) in updates {
            if let Some(opt_val) = field {
                changed = true;
                match opt_val {
                    Some(v) => {
                        let validated = validate_knob(name, v, "")?;
                        over.insert(name.to_string(), validated);
                    }
                    None => {
                        over.remove(name);
                    }
                }
            }
        }
        if changed {
            self.write_config_locked(&over)?;
        }
        Ok(OptMemConfig::from_overrides(over))
    }

    pub fn log_len(&self) -> Result<usize> {
        file_record_count(&self.log_path(), LOG_REC)
    }

    pub fn log_slice(&self, lo: usize, hi: usize) -> Result<Vec<MemoryEntry>> {
        if hi <= lo {
            return Ok(Vec::new());
        }
        let mut file = File::open(self.log_path()).map_err(|e| {
            CoreError::Internal(format!(
                "failed to open OptMem LOG.txt {}: {e}",
                self.log_path().display()
            ))
        })?;
        file.seek(SeekFrom::Start((lo * LOG_REC) as u64))
            .map_err(|e| CoreError::Internal(format!("failed to seek LOG.txt: {e}")))?;
        let expected = (hi - lo) * LOG_REC;
        let mut buf = vec![0u8; expected];
        let mut read_total = 0usize;
        while read_total < expected {
            let n = file
                .read(&mut buf[read_total..])
                .map_err(|e| CoreError::Internal(format!("failed to read LOG.txt: {e}")))?;
            if n == 0 {
                break;
            }
            read_total += n;
        }
        let full_records = read_total / LOG_REC;
        let mut out = Vec::with_capacity(full_records);
        for i in 0..full_records {
            out.push(parse_log_record(&buf[i * LOG_REC..(i + 1) * LOG_REC])?);
        }
        Ok(out)
    }

    pub fn log_get(&self, idx: usize) -> Result<MemoryEntry> {
        self.log_slice(idx, idx + 1)?
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::NotFound(format!("memory #{idx} not found")))
    }

    pub fn tree_get(&self, lo: usize, hi: usize) -> Result<Option<String>> {
        let size = hi - lo;
        let path = self.tree_path(size);
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(CoreError::Internal(format!(
                    "failed to open {}: {e}",
                    path.display()
                )));
            }
        };
        let offset = ((lo / size) * TREE_REC) as u64;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| CoreError::Internal(format!("failed to seek {}: {e}", path.display())))?;
        let mut buf = [0u8; TREE_REC];
        let mut read_total = 0usize;
        while read_total < TREE_REC {
            let n = file.read(&mut buf[read_total..]).map_err(|e| {
                CoreError::Internal(format!("failed to read {}: {e}", path.display()))
            })?;
            if n == 0 {
                break;
            }
            read_total += n;
        }
        if read_total < TREE_REC {
            return Ok(None);
        }
        let s = std::str::from_utf8(&buf).map_err(|_| {
            let bid = format_block_id(lo, hi);
            CoreError::Internal(format!(
                "The summary of #{bid} is corrupt. Call memory_forget with block_id=\"{bid}\"."
            ))
        })?;
        let trimmed = s.trim_end();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed.to_string()))
        }
    }

    fn log_append_items(&self, items: &[(String, String)]) -> Result<usize> {
        self.ensure_initialized()?;
        let _lock = self.lock_exclusive()?;
        let log_p = self.log_path();
        repair_file(&log_p, LOG_REC)?;
        let base = file_record_count(&log_p, LOG_REC)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_p)
            .map_err(|e| {
                CoreError::Internal(format!(
                    "failed to open {} for append: {e}",
                    log_p.display()
                ))
            })?;
        for (k, (date, text)) in items.iter().enumerate() {
            let line = format!("#{} {date} {text}", base + k);
            let rec = pad_record(&line, LOG_REC)?;
            file.write_all(&rec)
                .map_err(|e| CoreError::Internal(format!("failed to append LOG.txt: {e}")))?;
        }
        file.flush()
            .map_err(|e| CoreError::Internal(format!("failed to flush LOG.txt: {e}")))?;
        file.sync_all()
            .map_err(|e| CoreError::Internal(format!("failed to fsync LOG.txt: {e}")))?;
        Ok(base)
    }

    fn tree_put(&self, lo: usize, hi: usize, summary: &str) -> Result<bool> {
        self.ensure_initialized()?;
        let size = hi - lo;
        let _lock = self.lock_exclusive()?;
        let p = self.tree_path(size);
        repair_file(&p, TREE_REC)?;
        if file_record_count(&p, TREE_REC)? != lo / size {
            return Ok(false);
        }
        let rec = pad_record(summary, TREE_REC)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .map_err(|e| {
                CoreError::Internal(format!("failed to open {} for append: {e}", p.display()))
            })?;
        file.write_all(&rec)
            .map_err(|e| CoreError::Internal(format!("failed to append {}: {e}", p.display())))?;
        file.flush()
            .map_err(|e| CoreError::Internal(format!("failed to flush {}: {e}", p.display())))?;
        file.sync_all()
            .map_err(|e| CoreError::Internal(format!("failed to fsync {}: {e}", p.display())))?;
        Ok(true)
    }

    fn tree_drop(&self, lo: usize, hi: usize) -> Result<Vec<(usize, usize)>> {
        self.ensure_initialized()?;
        let _lock = self.lock_exclusive()?;
        let mut gone = Vec::new();
        let mut size = hi - lo;
        let total = self.log_len()?;
        while size <= total {
            let p = self.tree_path(size);
            repair_file(&p, TREE_REC)?;
            let k = lo / size;
            let n = file_record_count(&p, TREE_REC)?;
            if n > k {
                for i in k..n {
                    gone.push((i * size, (i + 1) * size));
                }
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&p)
                    .map_err(|e| {
                        CoreError::Internal(format!(
                            "failed to open {} for truncate: {e}",
                            p.display()
                        ))
                    })?;
                file.set_len((k * TREE_REC) as u64).map_err(|e| {
                    CoreError::Internal(format!("failed to truncate {}: {e}", p.display()))
                })?;
                file.sync_all().map_err(|e| {
                    CoreError::Internal(format!("failed to fsync {}: {e}", p.display()))
                })?;
            }
            size = match size.checked_mul(2) {
                Some(next) => next,
                None => break,
            };
        }
        Ok(gone)
    }

    pub fn pending(&self, total: usize, limit: Option<usize>) -> Result<Vec<(usize, usize)>> {
        let mut todo = Vec::new();
        let mut size = 2usize;
        while size <= total {
            let have = file_record_count(&self.tree_path(size), TREE_REC)?;
            let expected = total / size;
            for k in have..expected {
                todo.push((k * size, (k + 1) * size));
                if let Some(lim) = limit
                    && todo.len() >= lim
                {
                    return Ok(todo);
                }
            }
            size = match size.checked_mul(2) {
                Some(next) => next,
                None => break,
            };
        }
        Ok(todo)
    }

    pub fn pending_count(&self, total: usize) -> Result<usize> {
        let mut count = 0usize;
        let mut size = 2usize;
        while size <= total {
            let have = file_record_count(&self.tree_path(size), TREE_REC)?;
            count += (total / size).saturating_sub(have);
            size = match size.checked_mul(2) {
                Some(next) => next,
                None => break,
            };
        }
        Ok(count)
    }

    fn build_nap_prompt(
        &self,
        lo: usize,
        hi: usize,
        remaining_after: usize,
        entry_chars: usize,
    ) -> Result<PendingCompression> {
        let bid = format_block_id(lo, hi);
        let body = if hi - lo <= RAW_MAX {
            self.log_slice(lo, hi)?
                .into_iter()
                .map(|e| format!("  {}", e.format_line()))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            let mid = (lo + hi) / 2;
            let mut halves = Vec::with_capacity(2);
            for (a, b) in [(lo, mid), (mid, hi)] {
                let half_bid = format_block_id(a, b);
                let s = self.tree_get(a, b)?.ok_or_else(|| {
                    CoreError::Internal(format!(
                        "The summary of #{half_bid} is blank. Call memory_forget with block_id=\"{half_bid}\"."
                    ))
                })?;
                halves.push(format!("  #{half_bid} {s}"));
            }
            halves.join("\n")
        };
        let tail = if remaining_after == 0 {
            String::new()
        } else if remaining_after == 1 {
            "\n1 compression remains after this one.".to_string()
        } else {
            format!("\n{remaining_after} compressions remain after this one.")
        };
        let prompt = format!(
            "Compress memories #{bid} into one line of at most {entry_chars} bytes.\n\
             Keep what has lasting effect, drop what does not. Invent nothing.\n\n\
             {body}\n{tail}\n\
             Call `memory_nap` with block_id=\"{bid}\" and summary=\"<your line>\"."
        );
        Ok(PendingCompression {
            block_id: bid,
            lo,
            hi_inclusive: hi - 1,
            size: hi - lo,
            remaining_after,
            prompt,
        })
    }

    pub fn next_pending(
        &self,
        total: usize,
        entry_chars: usize,
    ) -> Result<Option<PendingCompression>> {
        let todo = self.pending(total, Some(1))?;
        let Some((lo, hi)) = todo.into_iter().next() else {
            return Ok(None);
        };
        let remaining_after = self.pending_count(total)?.saturating_sub(1);
        Ok(Some(self.build_nap_prompt(
            lo,
            hi,
            remaining_after,
            entry_chars,
        )?))
    }

    /// Computes the bot's `wake` cover view without failing on missing/uncompressed summary blocks.
    pub fn wake(&self) -> Result<WakeView> {
        self.ensure_initialized()?;
        let config = self.config()?;
        let total = self.log_len()?;
        let blocks = cover(total, config.wake_lines);
        let mut items = Vec::with_capacity(blocks.len());
        for (lo, hi) in blocks {
            if hi - lo == 1 {
                let entry = self.log_get(lo)?;
                items.push(WakeItem::Memory {
                    id: entry.id,
                    date: entry.date,
                    text: entry.text,
                });
            } else {
                let summary = self.tree_get(lo, hi)?;
                items.push(WakeItem::Summary {
                    block_id: format_block_id(lo, hi),
                    lo,
                    hi_inclusive: hi - 1,
                    size: hi - lo,
                    pending: summary.is_none(),
                    summary,
                });
            }
        }
        let pending_compressions = self.pending_count(total)?;
        let next_pending = self.next_pending(total, config.entry_chars)?;
        Ok(WakeView {
            total_memories: total,
            items,
            pending_compressions,
            next_pending,
            config,
        })
    }

    /// Renders the concise `## Memory` system prompt block injected on every turn.
    pub fn render_wake_system_prompt(&self) -> Result<String> {
        let view = self.wake()?;
        let entry_chars = view.config.entry_chars;
        let mut out = format!(
            "## Memory\n\n\
             Your permanent, append-only OptMem memory is automatically loaded below on every turn.\n\
             It outlives every thread, compaction, and restart.\n\n\
             ### Tools\n\
             - `memory_note(text)`: record one durable memory (1 line, max {entry_chars} UTF-8 bytes) whenever you learn something new or something of lasting effect happens. Do not record redundant memories.\n\
             - `memory_nap(block_id?, summary?)`: perform pending tree compressions. Whenever `memory_note` or this section requests a compression, complete it before your next action.\n\
             - `memory_recall(regex)`: case-insensitive regex search over every memory ever recorded.\n\
             - `memory_zoom(block_id)`: open a `#a-b` summary node into its two halves, down to raw memories.\n\
             - `memory_forget(block_id)`: drop a degraded summary (and its ancestors) so `memory_nap` can rebuild it; raw memories are never deleted.\n\n\
             ### Current Memory Context ({})\n",
            plural(view.total_memories, "memory")
        );

        if view.items.is_empty() {
            out.push_str("No memories yet. Record the first with `memory_note`.\n");
        } else {
            for item in &view.items {
                match item {
                    WakeItem::Memory { id, date, text } => {
                        out.push_str(&format!("#{id} {date} {text}\n"));
                    }
                    WakeItem::Summary {
                        block_id,
                        summary: Some(text),
                        ..
                    } => {
                        out.push_str(&format!("#{block_id} {text}\n"));
                    }
                    WakeItem::Summary {
                        block_id,
                        summary: None,
                        ..
                    } => {
                        out.push_str(&format!(
                            "#{block_id} [pending compression — call memory_nap to rebuild]\n"
                        ));
                    }
                }
            }
        }

        if let Some(ref next) = view.next_pending {
            out.push_str("\n### Pending Compression\n\n");
            out.push_str(&next.prompt);
            out.push('\n');
        }

        Ok(out)
    }

    /// Appends a single-line UTF-8 memory with today's UTC date (`YYYY-MM-DD`).
    pub fn note(&self, text: &str) -> Result<NoteResult> {
        let date = Utc::now().format("%Y-%m-%d").to_string();
        self.note_with_date(&date, text)
    }

    /// Appends a single-line UTF-8 memory with an explicit `YYYY-MM-DD` date.
    pub fn note_with_date(&self, date: &str, text: &str) -> Result<NoteResult> {
        self.ensure_initialized()?;
        let config = self.config()?;
        let checked = check_entry_text(text, config.entry_chars)?;
        let id = self.log_append_items(&[(date.to_string(), checked.clone())])?;
        let total = id + 1;
        let pending_compressions = self.pending_count(total)?;
        let next_pending = self.next_pending(total, config.entry_chars)?;
        Ok(NoteResult {
            entry: MemoryEntry {
                id,
                date: date.to_string(),
                text: checked,
            },
            pending_compressions,
            next_pending,
        })
    }

    /// Performs or queries the next pending OptMem compression.
    pub fn nap(&self, block_id: Option<&str>, summary: Option<&str>) -> Result<NapResult> {
        self.ensure_initialized()?;
        let config = self.config()?;
        let total = self.log_len()?;

        let (status, message) = match (block_id, summary) {
            (None, None) => (NapStatus::PromptOnly, None),
            (Some(raw_bid), Some(raw_summary)) => {
                let (lo, hi) = parse_block_id(raw_bid)?;
                let canonical = format_block_id(lo, hi);
                let todo = self.pending(total, Some(1))?;
                let Some(next) = todo.into_iter().next() else {
                    return Ok(NapResult {
                        status: NapStatus::NothingPending,
                        message: Some("Nothing left to compress.".to_string()),
                        pending_compressions: 0,
                        next_pending: None,
                    });
                };
                if (lo, hi) != next {
                    if self.tree_get(lo, hi)?.is_some() {
                        (
                            NapStatus::AlreadySettled,
                            Some(format!("{canonical} is already settled.")),
                        )
                    } else {
                        let expected = format_block_id(next.0, next.1);
                        return Err(CoreError::InvalidInput(format!(
                            "Wrong block: {raw_bid}. Blocks are built in order; the next is {expected}. Call memory_nap without arguments to view it."
                        )));
                    }
                } else {
                    let checked = check_entry_text(raw_summary, config.entry_chars)?;
                    if self.tree_put(lo, hi, &checked)? {
                        (NapStatus::Saved, Some(format!("{canonical} saved.")))
                    } else {
                        (
                            NapStatus::Raced,
                            Some(format!("{canonical} was settled or forgotten meanwhile.")),
                        )
                    }
                }
            }
            _ => {
                return Err(CoreError::InvalidInput(
                    "memory_nap requires both 'block_id' and 'summary', or neither to inspect the next pending compression."
                        .to_string(),
                ));
            }
        };

        let now_total = self.log_len()?;
        let pending_compressions = self.pending_count(now_total)?;
        let next_pending = self.next_pending(now_total, config.entry_chars)?;
        Ok(NapResult {
            status,
            message,
            pending_compressions,
            next_pending,
        })
    }

    /// Case-insensitive regex search streaming `LOG.txt`, keeping the newest matches within `PART_CHARS`.
    pub fn recall(&self, pattern: &str) -> Result<RecallResult> {
        self.ensure_initialized()?;
        let config = self.config()?;
        let regex = RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .map_err(|e| CoreError::InvalidInput(format!("bad regex: {e}")))?;

        let mut file = File::open(self.log_path()).map_err(|e| {
            CoreError::Internal(format!(
                "failed to open OptMem LOG.txt {}: {e}",
                self.log_path().display()
            ))
        })?;
        let chunk_bytes = LOG_REC * 4096;
        let mut buf = vec![0u8; chunk_bytes];
        let mut leftover = Vec::new();

        let mut total_hits = 0usize;
        let mut out: VecDeque<(MemoryEntry, usize)> = VecDeque::new();
        let mut byte_size = 0usize;

        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| CoreError::Internal(format!("failed to read LOG.txt: {e}")))?;
            if n == 0 {
                break;
            }
            let slice = if leftover.is_empty() {
                &buf[..n]
            } else {
                leftover.extend_from_slice(&buf[..n]);
                &leftover[..]
            };
            let full_records = slice.len() / LOG_REC;
            for i in 0..full_records {
                let entry = parse_log_record(&slice[i * LOG_REC..(i + 1) * LOG_REC])?;
                let line = entry.format_line();
                if !regex.is_match(&line) {
                    continue;
                }
                total_hits += 1;
                let line_bytes = line.len() + 1;
                byte_size += line_bytes;
                out.push_back((entry, line_bytes));
                while byte_size > config.part_chars && !out.is_empty() {
                    if let Some((_, dropped_bytes)) = out.pop_front() {
                        byte_size = byte_size.saturating_sub(dropped_bytes);
                    }
                }
            }
            let consumed = full_records * LOG_REC;
            if consumed < slice.len() {
                let rem = slice[consumed..].to_vec();
                leftover = rem;
            } else {
                leftover.clear();
            }
        }

        let matches: Vec<MemoryEntry> = out.into_iter().map(|(e, _)| e).collect();
        let truncated = matches.len() < total_hits;
        Ok(RecallResult {
            query: pattern.to_string(),
            matches,
            total_hits,
            truncated,
        })
    }

    /// Opens an aligned tree block `<lo>-<hi>` into its two child halves.
    pub fn zoom(&self, raw_block_id: &str) -> Result<ZoomResult> {
        self.ensure_initialized()?;
        let (lo, hi) = parse_block_id(raw_block_id)?;
        let total = self.log_len()?;
        if lo >= total {
            return Err(CoreError::NotFound(format!(
                "#{raw_block_id} is beyond the memory: it holds {}.",
                plural(total, "memory")
            )));
        }
        let mid = (lo + hi) / 2;
        let mut children = Vec::with_capacity(2);
        for (a, b) in [(lo, mid), (mid, hi)] {
            if a >= total {
                continue;
            }
            if b - a == 1 {
                let entry = self.log_get(a)?;
                children.push(WakeItem::Memory {
                    id: entry.id,
                    date: entry.date,
                    text: entry.text,
                });
            } else {
                let summary = self.tree_get(a, b)?;
                children.push(WakeItem::Summary {
                    block_id: format_block_id(a, b),
                    lo: a,
                    hi_inclusive: b - 1,
                    size: b - a,
                    pending: summary.is_none(),
                    summary,
                });
            }
        }
        Ok(ZoomResult {
            block_id: format_block_id(lo, hi),
            lo,
            hi_inclusive: hi - 1,
            size: hi - lo,
            children,
        })
    }

    /// Drops a summary `<lo>-<hi>` and every ancestor/later summary from `TREE/` without touching `LOG.txt`.
    pub fn forget(&self, raw_block_id: &str) -> Result<ForgetResult> {
        self.ensure_initialized()?;
        let (lo, hi) = parse_block_id(raw_block_id)?;
        let gone = self.tree_drop(lo, hi)?;
        if gone.is_empty() {
            return Err(CoreError::NotFound(format!(
                "No summary at {raw_block_id}."
            )));
        }
        let config = self.config()?;
        let total = self.log_len()?;
        let pending_compressions = self.pending_count(total)?;
        let next_pending = self.next_pending(total, config.entry_chars)?;
        Ok(ForgetResult {
            forgotten_blocks: gone
                .into_iter()
                .map(|(a, b)| format_block_id(a, b))
                .collect(),
            pending_compressions,
            next_pending,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn block_id_parsing_enforces_power_of_two_alignment() {
        assert_eq!(parse_block_id("0-1").unwrap(), (0, 2));
        assert_eq!(parse_block_id("2-3").unwrap(), (2, 4));
        assert_eq!(parse_block_id("0-3").unwrap(), (0, 4));
        assert_eq!(parse_block_id("16-31").unwrap(), (16, 32));
        assert_eq!(parse_block_id("0-15").unwrap(), (0, 16));

        for bad in ["0-0", "1-2", "4-6", "5-6", "3-0", "abc", "0-1-2", "-1-0"] {
            assert!(
                parse_block_id(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn cover_algorithm_tiles_exact_range_within_budget() {
        assert_eq!(cover(0, 96), vec![]);
        assert_eq!(cover(5, 96), vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)]);

        for (total, budget) in [(10, 4), (32, 8), (100, 16), (256, 32), (1000, 96)] {
            let blocks = cover(total, budget);
            assert!(blocks.len() <= budget, "exceeded budget for T={total}");
            assert!(!blocks.is_empty());
            // Contiguous tiling of [0, total)
            assert_eq!(blocks.first().unwrap().0, 0);
            assert_eq!(blocks.last().unwrap().1, total);
            for pair in blocks.windows(2) {
                assert_eq!(pair[0].1, pair[1].0);
            }
            // Every block is aligned power-of-two
            for &(lo, hi) in &blocks {
                let sz = hi - lo;
                assert!(sz.is_power_of_two());
                assert!(lo.is_multiple_of(sz));
            }
            // Most recent memory stays verbatim (size 1) when budget >= 2
            assert_eq!(blocks.last().unwrap().1 - blocks.last().unwrap().0, 1);
        }
    }

    #[test]
    fn fixed_width_disk_format_and_utf8_byte_limits() {
        let dir = tempfile::tempdir().unwrap();
        let store = OptMemStore::new(dir.path());
        store.ensure_initialized().unwrap();

        // Multi-byte UTF-8: 'é' is 2 bytes, 140 * 2 = 280 bytes (allowed)
        let exact_280 = "é".repeat(140);
        assert_eq!(exact_280.len(), 280);
        let r0 = store.note_with_date("2026-12-14", &exact_280).unwrap();
        assert_eq!(r0.entry.id, 0);
        assert_eq!(r0.entry.text, exact_280);

        // 281 bytes rejected
        let over_280 = format!("{exact_280}a");
        assert!(store.note(&over_280).is_err());

        // Multiline and empty rejected
        assert!(store.note("   ").is_err());
        assert!(store.note("line1\nline2").is_err());
        assert!(store.note("line1\rline2").is_err());

        // Exact 320-byte record on disk
        let raw_log = fs::read(store.log_path()).unwrap();
        assert_eq!(raw_log.len(), LOG_REC);
        assert_eq!(raw_log[LOG_REC - 1], b'\n');

        // Second note triggers compression prompt for 0-1
        let r1 = store.note_with_date("2026-12-14", "second note").unwrap();
        assert_eq!(r1.entry.id, 1);
        assert_eq!(r1.pending_compressions, 1);
        assert_eq!(r1.next_pending.as_ref().unwrap().block_id, "0-1");
        assert_eq!(
            fs::metadata(store.log_path()).unwrap().len(),
            2 * LOG_REC as u64
        );

        // Nap 0-1 writes exact 288-byte record to TREE/2
        let nap_res = store.nap(Some("0-1"), Some("summary of 0 and 1")).unwrap();
        assert_eq!(nap_res.status, NapStatus::Saved);
        assert_eq!(nap_res.pending_compressions, 0);
        assert!(nap_res.next_pending.is_none());
        let raw_tree = fs::read(store.tree_path(2)).unwrap();
        assert_eq!(raw_tree.len(), TREE_REC);
        assert_eq!(raw_tree[TREE_REC - 1], b'\n');
    }

    #[test]
    fn raw_max_16_vs_summary_of_summaries_32_and_zoom_forget_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let store = OptMemStore::new(dir.path());
        store.ensure_initialized().unwrap();

        // Add 32 memories
        for i in 0..32 {
            store
                .note_with_date("2026-12-14", &format!("event number {i}"))
                .unwrap();
        }
        // Expected pending: 16 (size 2) + 8 (size 4) + 4 (size 8) + 2 (size 16) + 1 (size 32) = 31
        assert_eq!(store.pending_count(32).unwrap(), 31);

        // Drain all 31 compressions in order
        let mut saw_size_16_raw = false;
        let mut saw_size_32_halves = false;
        loop {
            let inspect = store.nap(None, None).unwrap();
            let Some(next) = inspect.next_pending else {
                break;
            };
            if next.size == 16 {
                // RAW_MAX = 16 -> prompt must include raw memories #0..#15
                assert!(
                    next.prompt.contains("#0 2026-12-14 event number 0")
                        || next.prompt.contains("#16 2026-12-14 event number 16")
                );
                saw_size_16_raw = true;
            }
            if next.size == 32 {
                // > RAW_MAX -> prompt must compress the two child summaries #0-15 and #16-31
                assert!(next.prompt.contains("#0-15 sum 0-15"));
                assert!(next.prompt.contains("#16-31 sum 16-31"));
                saw_size_32_halves = true;
            }
            let bid = next.block_id.clone();
            let res = store.nap(Some(&bid), Some(&format!("sum {bid}"))).unwrap();
            assert_eq!(res.status, NapStatus::Saved);
        }
        assert!(saw_size_16_raw);
        assert!(saw_size_32_halves);
        assert_eq!(store.pending_count(32).unwrap(), 0);

        // Zoom 0-31 -> 0-15 and 16-31 -> ... -> 0 and 1
        let z32 = store.zoom("0-31").unwrap();
        assert_eq!(z32.children.len(), 2);
        assert!(
            matches!(&z32.children[0], WakeItem::Summary { block_id, summary: Some(s), .. } if block_id == "0-15" && s == "sum 0-15")
        );
        let z2 = store.zoom("0-1").unwrap();
        assert_eq!(z2.children.len(), 2);
        assert!(
            matches!(&z2.children[0], WakeItem::Memory { id: 0, text, .. } if text == "event number 0")
        );

        // Lower WAKE_LINES to 8 so cover() uses summaries
        store
            .update_config(&OptMemConfigUpdate {
                wake_lines: Some(Some(8)),
                ..Default::default()
            })
            .unwrap();
        let wake_before = store.wake().unwrap();
        assert!(wake_before.items.len() <= 8);
        assert!(
            wake_before
                .items
                .iter()
                .any(|i| matches!(i, WakeItem::Summary { pending: false, .. }))
        );

        // Forget 0-15 -> drops 0-15, 16-31, and 0-31 without touching LOG.txt
        let forgotten = store.forget("0-15").unwrap();
        assert_eq!(store.log_len().unwrap(), 32);
        assert!(forgotten.forgotten_blocks.contains(&"0-15".to_string()));
        assert!(forgotten.forgotten_blocks.contains(&"16-31".to_string()));
        assert!(forgotten.forgotten_blocks.contains(&"0-31".to_string()));
        assert_eq!(forgotten.pending_compressions, 3);
        assert_eq!(forgotten.next_pending.as_ref().unwrap().block_id, "0-15");

        // Graceful wake when summaries are missing: never fails, renders placeholder + pending nap prompt
        let wake_after = store.wake().unwrap();
        assert!(wake_after.items.iter().any(|i| matches!(
            i,
            WakeItem::Summary {
                pending: true,
                summary: None,
                ..
            }
        )));
        let prompt = store.render_wake_system_prompt().unwrap();
        assert!(prompt.contains("[pending compression — call memory_nap to rebuild]"));
        assert!(prompt.contains("Pending Compression"));
        assert!(prompt.contains("block_id=\"0-15\""));
    }

    #[test]
    fn nap_enforces_order_and_handles_already_settled() {
        let dir = tempfile::tempdir().unwrap();
        let store = OptMemStore::new(dir.path());
        for i in 0..4 {
            store
                .note_with_date("2026-12-14", &format!("m{i}"))
                .unwrap();
        }
        // Out of order rejected
        assert!(store.nap(Some("2-3"), Some("too early")).is_err());
        assert!(store.nap(Some("0-3"), Some("too early")).is_err());

        // Settle 0-1
        assert_eq!(
            store.nap(Some("0-1"), Some("s01")).unwrap().status,
            NapStatus::Saved
        );
        // Re-submitting 0-1 reports AlreadySettled and returns next pending 2-3
        let dup = store.nap(Some("0-1"), Some("s01 again")).unwrap();
        assert_eq!(dup.status, NapStatus::AlreadySettled);
        assert_eq!(dup.next_pending.unwrap().block_id, "2-3");
    }

    #[test]
    fn recall_streams_case_insensitive_and_truncates_oldest_within_part_chars() {
        let dir = tempfile::tempdir().unwrap();
        let store = OptMemStore::new(dir.path());
        store
            .update_config(&OptMemConfigUpdate {
                part_chars: Some(Some(90)),
                ..Default::default()
            })
            .unwrap();

        for i in 0..10 {
            store
                .note_with_date("2026-12-14", &format!("Deploy Alpha step {i}"))
                .unwrap();
        }
        let res = store.recall("alpha").unwrap();
        assert_eq!(res.total_hits, 10);
        assert!(res.truncated);
        assert!(!res.matches.is_empty());
        assert_eq!(res.matches.last().unwrap().id, 9);

        // Invalid regex returns InvalidInput
        assert!(store.recall("[unclosed").is_err());
    }

    #[test]
    fn repair_truncates_partial_trailing_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = OptMemStore::new(dir.path());
        store.note_with_date("2026-12-14", "first good").unwrap();

        // Simulate crash leaving partial trailing bytes in LOG.txt
        let mut f = OpenOptions::new()
            .append(true)
            .open(store.log_path())
            .unwrap();
        f.write_all(b"#1 2026-12-14 partial crash").unwrap();
        drop(f);

        // Next note repairs LOG.txt before appending so ID 1 lands cleanly at offset 320
        let r1 = store.note_with_date("2026-12-14", "recovered").unwrap();
        assert_eq!(r1.entry.id, 1);
        assert_eq!(
            fs::metadata(store.log_path()).unwrap().len(),
            2 * LOG_REC as u64
        );
        assert_eq!(store.log_get(0).unwrap().text, "first good");
        assert_eq!(store.log_get(1).unwrap().text, "recovered");
    }

    #[test]
    fn config_overrides_and_resets() {
        let dir = tempfile::tempdir().unwrap();
        let store = OptMemStore::new(dir.path());
        let cfg0 = store.config().unwrap();
        assert_eq!(cfg0.wake_lines, DEFAULT_WAKE_LINES);
        assert_eq!(cfg0.entry_chars, DEFAULT_ENTRY_CHARS);
        assert!(cfg0.overrides.is_empty());

        let cfg1 = store
            .update_config(&OptMemConfigUpdate {
                wake_lines: Some(Some(48)),
                entry_chars: Some(Some(200)),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cfg1.wake_lines, 48);
        assert_eq!(cfg1.entry_chars, 200);
        assert_eq!(cfg1.overrides.get("WAKE_LINES"), Some(&48));
        assert_eq!(cfg1.overrides.get("ENTRY_CHARS"), Some(&200));

        // Reset WAKE_LINES to default with Some(None), leave ENTRY_CHARS untouched with None
        let cfg2 = store
            .update_config(&OptMemConfigUpdate {
                wake_lines: Some(None),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cfg2.wake_lines, DEFAULT_WAKE_LINES);
        assert_eq!(cfg2.entry_chars, 200);
        assert!(!cfg2.overrides.contains_key("WAKE_LINES"));

        // Invalid ENTRY_CHARS > 280 rejected
        assert!(
            store
                .update_config(&OptMemConfigUpdate {
                    entry_chars: Some(Some(281)),
                    ..Default::default()
                })
                .is_err()
        );
        // Zero rejected
        assert!(
            store
                .update_config(&OptMemConfigUpdate {
                    wake_lines: Some(Some(0)),
                    ..Default::default()
                })
                .is_err()
        );
    }

    #[test]
    fn concurrent_notes_serialize_cleanly_under_lock() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(OptMemStore::new(dir.path()));
        store.ensure_initialized().unwrap();

        let mut handles = Vec::new();
        for t in 0..8 {
            let s = store.clone();
            handles.push(thread::spawn(move || {
                let mut ids = Vec::new();
                for i in 0..10 {
                    let r = s
                        .note_with_date("2026-12-14", &format!("t{t}-m{i}"))
                        .unwrap();
                    ids.push(r.entry.id);
                }
                ids
            }));
        }
        let mut all_ids = Vec::new();
        for h in handles {
            all_ids.extend(h.join().unwrap());
        }
        all_ids.sort_unstable();
        assert_eq!(all_ids, (0..80).collect::<Vec<_>>());
        assert_eq!(store.log_len().unwrap(), 80);
    }
}
