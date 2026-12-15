use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use kbots_core::{CoreError, Result};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub const SKILL_MD_FILENAME: &str = "SKILL.md";
pub const MAX_SKILL_NAME_LEN: usize = 64;
pub const MAX_SKILL_DESCRIPTION_LEN: usize = 1024;
pub const MAX_SKILL_COMPATIBILITY_LEN: usize = 500;
pub const MAX_SKILL_FILE_BYTES: usize = 512 * 1024; // 512 KiB per text file
pub const MAX_SKILL_FILES: usize = 200;
const MAX_SCAN_DEPTH: usize = 4;
const MAX_SCAN_DIRS: usize = 2000;
const MAX_RESOURCE_LISTING: usize = 100;

/// Core Agent Skills frontmatter fields (`SKILL.md`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// Parsed representation of a `SKILL.md` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSkillMd {
    pub frontmatter: SkillFrontmatter,
    pub body: String,
}

/// Summary metadata for a supporting file inside a skill directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillResourceFile {
    pub path: String,
    pub size_bytes: u64,
}

/// Input payload when creating/updating extra supporting files in bulk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillFileInput {
    pub path: String,
    pub content: String,
}

/// Full on-disk detail of a stored skill (for the management UI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSkillContent {
    pub frontmatter: SkillFrontmatter,
    pub body: String,
    pub raw_skill_md: String,
    pub files: Vec<SkillResourceFile>,
}

/// Diagnostic emitted during lenient runtime discovery of bot skills.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillDiagnostic {
    pub level: String,
    pub path: String,
    pub message: String,
}

/// A discovered skill in a bot's workspace (`bots/<bot_id>/skills/<dir>/SKILL.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSkill {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub location: PathBuf,
    pub base_dir: PathBuf,
}

/// Result of scanning a bot's `skills/` directory.
#[derive(Debug, Clone, Default)]
pub struct SkillDiscoveryResult {
    pub skills: Vec<DiscoveredSkill>,
    pub diagnostics: Vec<SkillDiagnostic>,
}

/// Strictly validates a skill `name` according to the Agent Skills specification:
/// - 1 to 64 characters
/// - lowercase ASCII alphanumeric (`a-z`, `0-9`) and hyphens (`-`) only
/// - must not start or end with `-`
/// - must not contain consecutive hyphens (`--`)
pub fn validate_skill_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(CoreError::InvalidInput(
            "skill name must not be empty".to_string(),
        ));
    }
    if name.len() > MAX_SKILL_NAME_LEN {
        return Err(CoreError::InvalidInput(format!(
            "skill name exceeds maximum length of {MAX_SKILL_NAME_LEN} characters"
        )));
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err(CoreError::InvalidInput(
            "skill name must not start or end with a hyphen ('-')".to_string(),
        ));
    }
    if name.contains("--") {
        return Err(CoreError::InvalidInput(
            "skill name must not contain consecutive hyphens ('--')".to_string(),
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(CoreError::InvalidInput(
            "skill name may only contain lowercase letters (a-z), digits (0-9), and hyphens ('-')"
                .to_string(),
        ));
    }
    Ok(())
}

/// Strictly validates a skill `description` (non-empty, max 1024 characters).
pub fn validate_skill_description(description: &str) -> Result<()> {
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidInput(
            "skill description must not be empty".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_SKILL_DESCRIPTION_LEN {
        return Err(CoreError::InvalidInput(format!(
            "skill description exceeds maximum length of {MAX_SKILL_DESCRIPTION_LEN} characters"
        )));
    }
    Ok(())
}

/// Strictly validates optional `compatibility` (1..=500 chars if provided).
pub fn validate_skill_compatibility(compatibility: Option<&str>) -> Result<()> {
    if let Some(c) = compatibility {
        let trimmed = c.trim();
        if trimmed.chars().count() > MAX_SKILL_COMPATIBILITY_LEN {
            return Err(CoreError::InvalidInput(format!(
                "skill compatibility exceeds maximum length of {MAX_SKILL_COMPATIBILITY_LEN} characters"
            )));
        }
    }
    Ok(())
}

/// Strictly validates an entire `SkillFrontmatter` for platform storage.
pub fn validate_skill_frontmatter(fm: &SkillFrontmatter) -> Result<()> {
    validate_skill_name(&fm.name)?;
    validate_skill_description(&fm.description)?;
    validate_skill_compatibility(fm.compatibility.as_deref())?;
    for k in fm.metadata.keys() {
        let kt = k.trim();
        if kt.is_empty() || kt.contains('\n') || kt.contains('\r') || kt.contains(':') {
            return Err(CoreError::InvalidInput(format!(
                "invalid metadata key '{k}'"
            )));
        }
    }
    Ok(())
}

/// Validates and normalizes a relative path for a supporting file inside a skill directory
/// (e.g. `scripts/extract.py`, `references/REFERENCE.md`, `assets/template.txt`).
pub fn validate_skill_resource_path(rel_path: &str) -> Result<String> {
    let normalized = rel_path.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err(CoreError::InvalidInput(
            "resource file path must not be empty".to_string(),
        ));
    }
    if normalized.len() > 256 {
        return Err(CoreError::InvalidInput(
            "resource file path exceeds maximum length of 256 characters".to_string(),
        ));
    }
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return Err(CoreError::InvalidInput(
            "resource file path must be a relative file path (no leading or trailing '/')"
                .to_string(),
        ));
    }
    if normalized.contains('\0') {
        return Err(CoreError::InvalidInput(
            "resource file path contains null byte".to_string(),
        ));
    }

    let mut clean_segments = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains("..") {
            return Err(CoreError::InvalidInput(format!(
                "resource file path '{rel_path}' contains invalid path segment"
            )));
        }
        if seg == ".git" || seg == "node_modules" {
            return Err(CoreError::InvalidInput(format!(
                "resource file path '{rel_path}' contains forbidden directory '{seg}'"
            )));
        }
        if seg.starts_with('.') {
            return Err(CoreError::InvalidInput(format!(
                "resource file path '{rel_path}' must not contain hidden segments"
            )));
        }
        clean_segments.push(seg);
    }

    if clean_segments.len() > 6 {
        return Err(CoreError::InvalidInput(
            "resource file path exceeds maximum nesting depth of 6".to_string(),
        ));
    }

    let joined = clean_segments.join("/");
    if joined.eq_ignore_ascii_case(SKILL_MD_FILENAME) {
        return Err(CoreError::InvalidInput(
            "SKILL.md must be edited through the skill editor, not as an extra resource file"
                .to_string(),
        ));
    }

    Ok(joined)
}

/// Validates a supporting file's content size.
pub fn validate_skill_file_content(content: &str) -> Result<()> {
    if content.len() > MAX_SKILL_FILE_BYTES {
        return Err(CoreError::InvalidInput(format!(
            "skill file exceeds maximum size of {} bytes",
            MAX_SKILL_FILE_BYTES
        )));
    }
    Ok(())
}

/// Splits a `SKILL.md` file into `(yaml_frontmatter_str, markdown_body_str)`.
fn split_frontmatter(raw: &str) -> Result<(String, String)> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized = content.replace("\r\n", "\n");
    let mut lines = normalized.lines();

    let Some(first_line) = lines.next() else {
        return Err(CoreError::InvalidInput(
            "SKILL.md is empty; expected YAML frontmatter delimited by '---'".to_string(),
        ));
    };
    if first_line.trim() != "---" {
        return Err(CoreError::InvalidInput(
            "SKILL.md must start with YAML frontmatter delimiter '---'".to_string(),
        ));
    }

    let mut yaml_lines = Vec::new();
    let mut found_closing = false;
    let mut body_lines = Vec::new();

    for line in lines {
        if !found_closing {
            if line.trim() == "---" {
                found_closing = true;
            } else {
                yaml_lines.push(line);
            }
        } else {
            body_lines.push(line);
        }
    }

    if !found_closing {
        return Err(CoreError::InvalidInput(
            "SKILL.md is missing closing YAML frontmatter delimiter '---'".to_string(),
        ));
    }

    let body = body_lines.join("\n").trim().to_string();
    Ok((yaml_lines.join("\n"), body))
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        let inner = &trimmed[1..trimmed.len() - 1];
        return inner.replace("''", "'");
    }
    trimmed.to_string()
}

/// Parses `SKILL.md` YAML frontmatter + Markdown body.
/// Tolerates unquoted values containing colons (e.g. `description: Use when: user asks about PDFs`)
/// and multiline block scalars (`|`, `>`, `|-`, `>-`).
pub fn parse_skill_md(raw: &str) -> Result<ParsedSkillMd> {
    let (yaml_str, body) = split_frontmatter(raw)?;
    let lines: Vec<&str> = yaml_str.lines().collect();

    let mut fm = SkillFrontmatter::default();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }

        // Top-level keys must not be indented
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(CoreError::InvalidInput(format!(
                "unexpected indentation in YAML frontmatter on line {}",
                i + 2
            )));
        }

        let Some((raw_key, raw_rest)) = line.split_once(':') else {
            return Err(CoreError::InvalidInput(format!(
                "malformed YAML frontmatter line {}: expected 'key: value'",
                i + 2
            )));
        };

        let key = raw_key.trim();
        let rest = raw_rest.trim();

        if key == "metadata" && rest.is_empty() {
            i += 1;
            while i < lines.len() {
                let sub = lines[i];
                let sub_trimmed = sub.trim();
                if sub_trimmed.is_empty() || sub_trimmed.starts_with('#') {
                    i += 1;
                    continue;
                }
                if !sub.starts_with(' ') && !sub.starts_with('\t') {
                    break;
                }
                if let Some((mk, mv)) = sub_trimmed.split_once(':') {
                    let mk_clean = unquote_yaml_scalar(mk);
                    let mv_clean = unquote_yaml_scalar(mv);
                    if !mk_clean.is_empty() {
                        fm.metadata.insert(mk_clean, mv_clean);
                    }
                } else {
                    return Err(CoreError::InvalidInput(format!(
                        "malformed metadata entry on line {}",
                        i + 2
                    )));
                }
                i += 1;
            }
            continue;
        }

        // Handle inline empty map `metadata: {}`
        if key == "metadata" && rest == "{}" {
            i += 1;
            continue;
        }

        // Handle YAML block scalar (`|`, `|-`, `|+`, `>`, `>-`, `>+`)
        let value = if matches!(rest, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
            let folded = rest.starts_with('>');
            i += 1;
            let mut block_lines = Vec::new();
            let mut block_indent: Option<usize> = None;
            while i < lines.len() {
                let sub = lines[i];
                if sub.trim().is_empty() {
                    block_lines.push("");
                    i += 1;
                    continue;
                }
                let indent = sub.len() - sub.trim_start_matches([' ', '\t']).len();
                if indent == 0 {
                    break;
                }
                let base_indent = *block_indent.get_or_insert(indent);
                let strip_len = indent.min(base_indent);
                block_lines.push(&sub[strip_len..]);
                i += 1;
            }
            // Trim trailing blank lines for standard block scalar cleanliness
            while block_lines.last().is_some_and(|l| l.is_empty()) {
                block_lines.pop();
            }
            if folded {
                block_lines
                    .into_iter()
                    .map(|l| if l.is_empty() { "\n" } else { l })
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace(" \n ", "\n")
                    .trim()
                    .to_string()
            } else {
                block_lines.join("\n").trim_end().to_string()
            }
        } else {
            i += 1;
            // Skip any nested indented lines under unknown keys (e.g. custom YAML blocks)
            if rest.is_empty() {
                while i < lines.len() {
                    let sub = lines[i];
                    if sub.trim().is_empty() || sub.starts_with(' ') || sub.starts_with('\t') {
                        i += 1;
                    } else {
                        break;
                    }
                }
                String::new()
            } else {
                unquote_yaml_scalar(rest)
            }
        };

        match key {
            "name" => fm.name = value,
            "description" => fm.description = value,
            "license" => {
                fm.license = (!value.is_empty()).then_some(value);
            }
            "compatibility" => {
                fm.compatibility = (!value.is_empty()).then_some(value);
            }
            _ => {
                // Unknown optional fields (e.g. allowed-tools) are tolerated for cross-client compatibility
            }
        }
    }

    Ok(ParsedSkillMd {
        frontmatter: fm,
        body,
    })
}

fn format_yaml_scalar(value: &str) -> String {
    let needs_quotes = value.is_empty()
        || value.starts_with([
            ' ', '\t', '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'',
            '"', '%', '@', '`',
        ])
        || value.ends_with([' ', '\t'])
        || value.contains([':', '#', '\n', '\r', '\t', '"'])
        || matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "~" | "yes" | "no"
        );

    if !needs_quotes {
        return value.to_string();
    }

    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

/// Renders a canonical, spec-compliant `SKILL.md` file from structured frontmatter + body.
pub fn render_skill_md(frontmatter: &SkillFrontmatter, body: &str) -> String {
    let mut lines = Vec::new();
    lines.push("---".to_string());
    lines.push(format!(
        "name: {}",
        format_yaml_scalar(frontmatter.name.trim())
    ));
    lines.push(format!(
        "description: {}",
        format_yaml_scalar(frontmatter.description.trim())
    ));
    if let Some(license) = frontmatter
        .license
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("license: {}", format_yaml_scalar(license)));
    }
    if let Some(compatibility) = frontmatter
        .compatibility
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!(
            "compatibility: {}",
            format_yaml_scalar(compatibility)
        ));
    }
    if !frontmatter.metadata.is_empty() {
        lines.push("metadata:".to_string());
        for (k, v) in &frontmatter.metadata {
            lines.push(format!(
                "  {}: {}",
                format_yaml_scalar(k.trim()),
                format_yaml_scalar(v)
            ));
        }
    }
    lines.push("---".to_string());

    let trimmed_body = body.trim();
    if trimmed_body.is_empty() {
        format!("{}\n", lines.join("\n"))
    } else {
        format!("{}\n\n{trimmed_body}\n", lines.join("\n"))
    }
}

/// Lists all supporting resource files inside a skill directory (excluding `SKILL.md`),
/// returned as sorted relative POSIX paths.
pub fn list_skill_resource_files(skill_dir: &Path) -> Result<Vec<SkillResourceFile>> {
    if !skill_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    collect_resource_files_recursive(skill_dir, skill_dir, 0, &mut files)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn collect_resource_files_recursive(
    root: &Path,
    current: &Path,
    depth: usize,
    out: &mut Vec<SkillResourceFile>,
) -> Result<()> {
    if depth > 6 || out.len() >= MAX_SKILL_FILES {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(current)
        .map_err(|e| {
            CoreError::Internal(format!(
                "failed to read skill dir {}: {e}",
                current.display()
            ))
        })?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if out.len() >= MAX_SKILL_FILES {
            break;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == "node_modules" || name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            collect_resource_files_recursive(root, &path, depth + 1, out)?;
        } else if meta.is_file() {
            if depth == 0 && name_str == SKILL_MD_FILENAME {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_posix = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push(SkillResourceFile {
                    path: rel_posix,
                    size_bytes: meta.len(),
                });
            }
        }
    }
    Ok(())
}

/// Recursively collects ALL files inside a directory (including `SKILL.md`), returning `(relative_posix_path, bytes)`.
pub fn collect_all_files_under(root: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    collect_all_bytes_recursive(root, root, 0, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn collect_all_bytes_recursive(
    root: &Path,
    current: &Path,
    depth: usize,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<()> {
    if depth > 8 {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(current)
        .map_err(|e| CoreError::Internal(format!("failed to read dir {}: {e}", current.display())))?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == "node_modules" || name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            collect_all_bytes_recursive(root, &path, depth + 1, out)?;
        } else if meta.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_posix = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let bytes = fs::read(&path).map_err(|e| {
                CoreError::Internal(format!("failed to read file {}: {e}", path.display()))
            })?;
            out.push((rel_posix, bytes));
        }
    }
    Ok(())
}

/// Recursively copies `src_dir` into `dst_dir`, replacing `dst_dir` cleanly.
pub fn copy_dir_replace(src_dir: &Path, dst_dir: &Path) -> Result<()> {
    if !src_dir.is_dir() {
        return Err(CoreError::NotFound(format!(
            "source skill directory not found: {}",
            src_dir.display()
        )));
    }
    if let Some(parent) = dst_dir.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            CoreError::Internal(format!(
                "failed to create parent dir {}: {e}",
                parent.display()
            ))
        })?;
    }
    if dst_dir.exists() {
        fs::remove_dir_all(dst_dir).map_err(|e| {
            CoreError::Internal(format!(
                "failed to clean target skill dir {}: {e}",
                dst_dir.display()
            ))
        })?;
    }
    copy_dir_recursive(src_dir, dst_dir, 0)
}

fn copy_dir_recursive(src: &Path, dst: &Path, depth: usize) -> Result<()> {
    if depth > 8 {
        return Ok(());
    }
    fs::create_dir_all(dst)
        .map_err(|e| CoreError::Internal(format!("failed to create dir {}: {e}", dst.display())))?;
    for entry in fs::read_dir(src)
        .map_err(|e| CoreError::Internal(format!("failed to read dir {}: {e}", src.display())))?
    {
        let entry = entry.map_err(|e| {
            CoreError::Internal(format!("failed to iterate dir {}: {e}", src.display()))
        })?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == "node_modules" || name_str.starts_with('.') {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let meta = entry.metadata().map_err(|e| {
            CoreError::Internal(format!("failed to stat {}: {e}", src_path.display()))
        })?;
        if meta.is_dir() {
            copy_dir_recursive(&src_path, &dst_path, depth + 1)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| {
                CoreError::Internal(format!(
                    "failed to copy {} -> {}: {e}",
                    src_path.display(),
                    dst_path.display()
                ))
            })?;
        }
    }
    Ok(())
}

/// Discovers skills inside a bot's `skills/` directory following Step 1 & Step 2 of the Agent Skills guide:
/// - Looks for subdirectories containing a file named exactly `SKILL.md`
/// - Skips `.git`, `node_modules`, and hidden directories
/// - Bounded depth (4) and directory count (2000)
/// - Lenient validation: warns on cosmetic issues (name mismatch, long name), skips on unparseable YAML or missing description
/// - Deterministic first-found precedence on name collisions with warning diagnostic
pub fn discover_bot_skills(skills_dir: &Path) -> SkillDiscoveryResult {
    let mut result = SkillDiscoveryResult::default();
    if !skills_dir.is_dir() {
        return result;
    }

    let mut skill_md_paths = Vec::new();
    let mut visited_dirs = 0usize;
    scan_for_skill_md(
        skills_dir,
        0,
        &mut visited_dirs,
        &mut skill_md_paths,
        &mut result.diagnostics,
    );
    skill_md_paths.sort();

    let mut seen_names: BTreeSet<String> = BTreeSet::new();

    for location in skill_md_paths {
        let Some(base_dir) = location.parent().map(Path::to_path_buf) else {
            continue;
        };
        let parent_dir_name = base_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let loc_display = location.display().to_string();

        let raw = match fs::read_to_string(&location) {
            Ok(s) => s,
            Err(e) => {
                result.diagnostics.push(SkillDiagnostic {
                    level: "error".to_string(),
                    path: loc_display,
                    message: format!("failed to read SKILL.md: {e}"),
                });
                continue;
            }
        };

        let parsed = match parse_skill_md(&raw) {
            Ok(p) => p,
            Err(e) => {
                result.diagnostics.push(SkillDiagnostic {
                    level: "error".to_string(),
                    path: loc_display,
                    message: format!("failed to parse SKILL.md frontmatter: {e}"),
                });
                continue;
            }
        };

        let description = parsed.frontmatter.description.trim().to_string();
        if description.is_empty() {
            result.diagnostics.push(SkillDiagnostic {
                level: "error".to_string(),
                path: loc_display,
                message: "skill skipped: description is missing or empty".to_string(),
            });
            continue;
        }

        let mut name = parsed.frontmatter.name.trim().to_string();
        if name.is_empty() {
            if parent_dir_name.is_empty() {
                result.diagnostics.push(SkillDiagnostic {
                    level: "error".to_string(),
                    path: loc_display,
                    message: "skill skipped: name is missing".to_string(),
                });
                continue;
            }
            result.diagnostics.push(SkillDiagnostic {
                level: "warn".to_string(),
                path: loc_display.clone(),
                message: format!(
                    "name missing in frontmatter; using directory name '{parent_dir_name}'"
                ),
            });
            name = parent_dir_name.clone();
        }

        if !parent_dir_name.is_empty() && name != parent_dir_name {
            result.diagnostics.push(SkillDiagnostic {
                level: "warn".to_string(),
                path: loc_display.clone(),
                message: format!(
                    "skill name '{name}' does not match parent directory '{parent_dir_name}'"
                ),
            });
        }
        if name.len() > MAX_SKILL_NAME_LEN {
            result.diagnostics.push(SkillDiagnostic {
                level: "warn".to_string(),
                path: loc_display.clone(),
                message: format!("skill name '{name}' exceeds {MAX_SKILL_NAME_LEN} characters"),
            });
        }

        if !seen_names.insert(name.clone()) {
            result.diagnostics.push(SkillDiagnostic {
                level: "warn".to_string(),
                path: loc_display,
                message: format!(
                    "duplicate skill name '{name}' ignored (first-found takes precedence)"
                ),
            });
            continue;
        }

        result.skills.push(DiscoveredSkill {
            name,
            description,
            license: parsed.frontmatter.license,
            compatibility: parsed.frontmatter.compatibility,
            metadata: parsed.frontmatter.metadata,
            location,
            base_dir,
        });
    }

    result.skills.sort_by(|a, b| a.name.cmp(&b.name));
    result
}

fn scan_for_skill_md(
    dir: &Path,
    depth: usize,
    visited_dirs: &mut usize,
    out: &mut Vec<PathBuf>,
    diagnostics: &mut Vec<SkillDiagnostic>,
) {
    if depth > MAX_SCAN_DEPTH || *visited_dirs >= MAX_SCAN_DIRS {
        return;
    }
    *visited_dirs += 1;

    let mut entries: Vec<_> = match fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
        Err(e) => {
            diagnostics.push(SkillDiagnostic {
                level: "warn".to_string(),
                path: dir.display().to_string(),
                message: format!("failed to scan skills directory: {e}"),
            });
            return;
        }
    };
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == "node_modules" || name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            let candidate = path.join(SKILL_MD_FILENAME);
            if candidate.is_file() {
                out.push(candidate);
            } else if depth < MAX_SCAN_DEPTH {
                scan_for_skill_md(&path, depth + 1, visited_dirs, out, diagnostics);
            }
        }
    }
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_xml_attr(s: &str) -> String {
    escape_xml(s).replace('"', "&quot;")
}

/// Renders Tier 1 (`<available_skills>` catalog + behavioral instructions) for the system prompt.
/// Returns `None` when no skills are available (per Step 3 of the Agent Skills guide).
pub fn render_skills_catalog_section(skills: &[DiscoveredSkill]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }

    let mut xml = String::from("<available_skills>\n");
    for s in skills {
        xml.push_str("  <skill>\n");
        xml.push_str(&format!("    <name>{}</name>\n", escape_xml(&s.name)));
        xml.push_str(&format!(
            "    <description>{}</description>\n",
            escape_xml(&s.description)
        ));
        xml.push_str("  </skill>\n");
    }
    xml.push_str("</available_skills>");

    Some(format!(
        "## Skills\n\n\
The following skills provide specialized instructions for specific tasks.\n\
When a task matches a skill's description, call the `activate_skill` tool with the skill's name to load its full instructions before proceeding.\n\
When an activated skill references supporting files (such as `references/*`, `scripts/*`, or `assets/*`), call `read_skill_resource` to load them on demand.\n\n\
{xml}"
    ))
}

/// Renders Tier 2 activated skill content wrapped in `<skill_content>` tags with an enumerated
/// `<skill_resources>` list (never eagerly reading bundled resources).
pub fn render_activated_skill_content(
    skill: &DiscoveredSkill,
    sandbox_enabled: bool,
) -> Result<String> {
    let raw = fs::read_to_string(&skill.location).map_err(|e| {
        CoreError::Internal(format!("failed to read SKILL.md for '{}': {e}", skill.name))
    })?;
    let parsed = parse_skill_md(&raw)?;
    let resources = list_skill_resource_files(&skill.base_dir)?;

    let mut out = format!(
        "<skill_content name=\"{}\">\n",
        escape_xml_attr(&skill.name)
    );
    if !parsed.body.is_empty() {
        out.push_str(&parsed.body);
        out.push('\n');
    }

    if let Some(compat) = skill
        .compatibility
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str(&format!("\nCompatibility: {compat}\n"));
    }

    if sandbox_enabled {
        let dir_name = skill
            .base_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&skill.name);
        out.push_str(&format!(
            "\nSandbox skill directory: /home/cua/workspace/.agents/skills/{dir_name}\n\
Relative paths in this skill resolve against that directory when executing scripts in your Computer sandbox, or can be read via `read_skill_resource`.\n"
        ));
    } else {
        out.push_str(
            "\nRelative paths in this skill can be read on demand via `read_skill_resource`.\n",
        );
    }

    if !resources.is_empty() {
        out.push_str("\n<skill_resources>\n");
        let total = resources.len();
        for file in resources.iter().take(MAX_RESOURCE_LISTING) {
            out.push_str(&format!("  <file>{}</file>\n", escape_xml(&file.path)));
        }
        if total > MAX_RESOURCE_LISTING {
            out.push_str(&format!(
                "  <!-- truncated: showing {MAX_RESOURCE_LISTING} of {total} files -->\n"
            ));
        }
        out.push_str("</skill_resources>\n");
    }

    out.push_str("</skill_content>");
    Ok(out)
}

/// Reads a single bundled resource file from an installed bot skill directory.
pub fn read_skill_resource_file(skill: &DiscoveredSkill, rel_path: &str) -> Result<String> {
    let clean = validate_skill_resource_path(rel_path)?;
    let target = skill.base_dir.join(&clean);
    if !target.is_file() {
        return Err(CoreError::NotFound(format!(
            "resource '{clean}' not found in skill '{}'",
            skill.name
        )));
    }
    let meta = fs::metadata(&target)
        .map_err(|e| CoreError::Internal(format!("failed to stat resource '{clean}': {e}")))?;
    if meta.len() as usize > MAX_SKILL_FILE_BYTES {
        return Err(CoreError::InvalidInput(format!(
            "resource '{clean}' exceeds maximum readable size of {MAX_SKILL_FILE_BYTES} bytes"
        )));
    }
    fs::read_to_string(&target).map_err(|e| {
        CoreError::InvalidInput(format!(
            "failed to read resource '{clean}' as UTF-8 text: {e}"
        ))
    })
}

/// Extracts explicit `/skill-name` invocations from a user message that match one of `available_names`.
/// Returns deduplicated skill names in order of first mention.
pub fn extract_explicit_skill_mentions(
    user_message: &str,
    available_names: &[String],
) -> Vec<String> {
    if available_names.is_empty() || !user_message.contains('/') {
        return Vec::new();
    }
    let available: BTreeSet<&str> = available_names.iter().map(String::as_str).collect();
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();

    let bytes = user_message.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            let preceded_ok = i == 0
                || bytes[i - 1].is_ascii_whitespace()
                || matches!(bytes[i - 1], b'(' | b'[' | b'{' | b'"' | b'\'');
            if preceded_ok {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_lowercase()
                        || bytes[end].is_ascii_digit()
                        || bytes[end] == b'-')
                {
                    end += 1;
                }
                if end > start {
                    let followed_ok = end == bytes.len()
                        || bytes[end].is_ascii_whitespace()
                        || matches!(
                            bytes[end],
                            b'.' | b','
                                | b':'
                                | b';'
                                | b'!'
                                | b'?'
                                | b')'
                                | b']'
                                | b'}'
                                | b'"'
                                | b'\''
                        );
                    if followed_ok {
                        let candidate = &user_message[start..end];
                        if available.contains(candidate) && seen.insert(candidate) {
                            found.push(candidate.to_string());
                        }
                    }
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_skill_names_strictly() {
        for ok in ["pdf-processing", "a", "data-analysis-2", "skill123"] {
            assert!(validate_skill_name(ok).is_ok(), "expected '{ok}' valid");
        }
        for bad in [
            "",
            "-leading",
            "trailing-",
            "double--hyphen",
            "UpperCase",
            "with space",
            "with_underscore",
            "../escape",
            &"a".repeat(65),
        ] {
            assert!(
                validate_skill_name(bad).is_err(),
                "expected '{bad}' invalid"
            );
        }
    }

    #[test]
    fn parses_and_roundtrips_skill_md_including_unquoted_colons() {
        let raw = r#"---
name: pdf-processing
description: Use this skill when: the user asks about PDFs
license: Apache-2.0
compatibility: Requires Python 3.12+
metadata:
  author: example-org
  version: "1.0"
---

# PDF Processing

Step 1: inspect the file.
"#;

        let parsed = parse_skill_md(raw).unwrap();
        assert_eq!(parsed.frontmatter.name, "pdf-processing");
        assert_eq!(
            parsed.frontmatter.description,
            "Use this skill when: the user asks about PDFs"
        );
        assert_eq!(parsed.frontmatter.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(
            parsed.frontmatter.compatibility.as_deref(),
            Some("Requires Python 3.12+")
        );
        assert_eq!(
            parsed
                .frontmatter
                .metadata
                .get("author")
                .map(String::as_str),
            Some("example-org")
        );
        assert_eq!(
            parsed
                .frontmatter
                .metadata
                .get("version")
                .map(String::as_str),
            Some("1.0")
        );
        assert!(parsed.body.contains("# PDF Processing"));

        let rendered = render_skill_md(&parsed.frontmatter, &parsed.body);
        let reparsed = parse_skill_md(&rendered).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn discovers_skills_leniently_and_renders_catalog_and_activation() {
        let tmp = tempfile::tempdir().unwrap();
        let s1 = tmp.path().join("pdf-processing");
        fs::create_dir_all(s1.join("scripts")).unwrap();
        fs::write(
            s1.join("SKILL.md"),
            "---\nname: pdf-processing\ndescription: Extract text from PDFs.\n---\n\n# Steps\nRun scripts/extract.py\n",
        )
        .unwrap();
        fs::write(s1.join("scripts/extract.py"), "print('ok')\n").unwrap();

        // Invalid skill (missing description) should be skipped with diagnostic
        let bad = tmp.path().join("broken-skill");
        fs::create_dir_all(&bad).unwrap();
        fs::write(
            bad.join("SKILL.md"),
            "---\nname: broken-skill\n---\nNo desc\n",
        )
        .unwrap();

        let disc = discover_bot_skills(tmp.path());
        assert_eq!(disc.skills.len(), 1);
        assert_eq!(disc.skills[0].name, "pdf-processing");
        assert!(disc.diagnostics.iter().any(|d| d.level == "error"));

        let catalog = render_skills_catalog_section(&disc.skills).unwrap();
        assert!(catalog.contains("<available_skills>"));
        assert!(catalog.contains("<name>pdf-processing</name>"));
        assert!(render_skills_catalog_section(&[]).is_none());

        let activated = render_activated_skill_content(&disc.skills[0], true).unwrap();
        assert!(activated.contains("<skill_content name=\"pdf-processing\">"));
        assert!(activated.contains("/home/cua/workspace/.agents/skills/pdf-processing"));
        assert!(activated.contains("<file>scripts/extract.py</file>"));

        let script = read_skill_resource_file(&disc.skills[0], "scripts/extract.py").unwrap();
        assert_eq!(script, "print('ok')\n");
        assert!(read_skill_resource_file(&disc.skills[0], "../SKILL.md").is_err());
    }

    #[test]
    fn extracts_explicit_slash_mentions_without_false_positives() {
        let avail = vec!["pdf-processing".to_string(), "code-review".to_string()];
        assert_eq!(
            extract_explicit_skill_mentions(
                "Please use /pdf-processing on https://example.com/code-review and then /code-review.",
                &avail
            ),
            vec!["pdf-processing".to_string(), "code-review".to_string()]
        );
        assert_eq!(
            extract_explicit_skill_mentions("/unknown-skill hello", &avail),
            Vec::<String>::new()
        );
    }
}
