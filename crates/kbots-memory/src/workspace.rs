use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kbots_core::{CoreError, FileEntry, Result};

use crate::optmem::OptMemStore;
use crate::skills::{
    SKILL_MD_FILENAME, SkillDiscoveryResult, SkillFileInput, StoredSkillContent,
    collect_all_files_under, copy_dir_replace, discover_bot_skills, list_skill_resource_files,
    parse_skill_md, validate_skill_file_content, validate_skill_name, validate_skill_resource_path,
};

const MAX_SEGMENT_LEN: usize = 128;
pub const MAX_TEAM_FILE_BYTES: usize = 10 * 1024 * 1024; // 10 MiB

/// Validates a single host filesystem path segment (`workspace_id` or `bot_id`)
/// to prevent path traversal, absolute path escapes, or hidden/special directory names.
pub fn validate_path_segment(label: &str, segment: &str) -> Result<()> {
    if segment.is_empty() {
        return Err(CoreError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }
    if segment.len() > MAX_SEGMENT_LEN {
        return Err(CoreError::InvalidInput(format!(
            "{label} exceeds maximum length of {MAX_SEGMENT_LEN} characters"
        )));
    }
    if segment == "." || segment == ".." || segment.starts_with('.') || segment.contains("..") {
        return Err(CoreError::InvalidInput(format!(
            "{label} contains forbidden path segment pattern"
        )));
    }
    if !segment
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(CoreError::InvalidInput(format!(
            "{label} contains invalid characters (allowed: ASCII letters, digits, '-', '_', '.')"
        )));
    }
    Ok(())
}

/// Host-side isolated directory handle for a single bot:
/// `<data_dir>/workspaces/<workspace_id>/bots/<bot_id>/`.
///
/// Strictly host-only: never mounted into Cua/Docker sandboxes and never exposed to raw
/// host filesystem/shell tools.
#[derive(Debug, Clone)]
pub struct BotWorkspace {
    workspace_id: String,
    bot_id: String,
    root: PathBuf,
}

impl BotWorkspace {
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub fn bot_id(&self) -> &str {
        &self.bot_id
    }

    /// Root directory: `<data_dir>/workspaces/<workspace_id>/bots/<bot_id>/`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// OptMem store directory: `<root>/memory/`.
    pub fn memory(&self) -> PathBuf {
        self.root.join("memory")
    }

    /// Reserved directory for future per-bot skills: `<root>/skills/`.
    pub fn skills(&self) -> PathBuf {
        self.root.join("skills")
    }

    /// Idempotently initializes the bot workspace layout (`memory/` OptMem store + reserved `skills/`).
    pub fn ensure(&self) -> Result<()> {
        fs::create_dir_all(&self.root)
            .map_err(|e| CoreError::Internal(format!("failed to create bot workspace dir: {e}")))?;
        fs::create_dir_all(self.skills())
            .map_err(|e| CoreError::Internal(format!("failed to create bot skills dir: {e}")))?;
        let store = OptMemStore::new(self.memory());
        store.ensure_initialized()?;
        Ok(())
    }

    /// Lazily ensures the bot workspace is initialized and returns its OptMem store.
    pub fn optmem(&self) -> Result<OptMemStore> {
        self.ensure()?;
        Ok(OptMemStore::new(self.memory()))
    }

    /// Recursively deletes the entire host workspace directory for this bot.
    pub fn delete(&self) -> Result<()> {
        match fs::remove_dir_all(&self.root) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(CoreError::Internal(format!(
                "failed to delete bot workspace {}: {e}",
                self.root.display()
            ))),
        }
    }
}

/// Manages host-side per-bot workspaces rooted under `<data_dir>/workspaces/`.
#[derive(Debug, Clone)]
pub struct BotWorkspaceManager {
    data_dir: PathBuf,
    _temp_dir: Option<Arc<tempfile::TempDir>>,
}

impl BotWorkspaceManager {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            _temp_dir: None,
        }
    }

    /// Creates an isolated ephemeral manager backed by a temporary directory that is
    /// automatically removed when all clones of this manager are dropped (useful for tests).
    pub fn new_temp() -> Result<Self> {
        let temp = tempfile::tempdir().map_err(|e| {
            CoreError::Internal(format!(
                "failed to create ephemeral bot workspace root: {e}"
            ))
        })?;
        let data_dir = temp.path().to_path_buf();
        Ok(Self {
            data_dir,
            _temp_dir: Some(Arc::new(temp)),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Resolves and validates a `BotWorkspace` handle without touching disk yet.
    pub fn bot_workspace(&self, workspace_id: &str, bot_id: &str) -> Result<BotWorkspace> {
        validate_path_segment("workspace_id", workspace_id)?;
        validate_path_segment("bot_id", bot_id)?;
        let root = self
            .data_dir
            .join("workspaces")
            .join(workspace_id)
            .join("bots")
            .join(bot_id);
        Ok(BotWorkspace {
            workspace_id: workspace_id.to_string(),
            bot_id: bot_id.to_string(),
            root,
        })
    }

    /// Validates and idempotently initializes a bot's host workspace on disk.
    pub fn ensure_bot_workspace(&self, workspace_id: &str, bot_id: &str) -> Result<BotWorkspace> {
        let ws = self.bot_workspace(workspace_id, bot_id)?;
        ws.ensure()?;
        Ok(ws)
    }

    /// Lazily ensures the bot's host workspace exists and opens its OptMem store.
    pub fn open_memory(&self, workspace_id: &str, bot_id: &str) -> Result<OptMemStore> {
        let ws = self.bot_workspace(workspace_id, bot_id)?;
        ws.optmem()
    }

    /// Recursively removes a bot's host workspace directory from disk.
    pub fn delete_bot_workspace(&self, workspace_id: &str, bot_id: &str) -> Result<()> {
        let ws = self.bot_workspace(workspace_id, bot_id)?;
        ws.delete()
    }

    /// Resolves and validates a `TeamWorkspace` handle without touching disk yet.
    pub fn team_workspace(&self, workspace_id: &str, team_id: &str) -> Result<TeamWorkspace> {
        validate_path_segment("workspace_id", workspace_id)?;
        validate_path_segment("team_id", team_id)?;
        let root = self
            .data_dir
            .join("workspaces")
            .join(workspace_id)
            .join("teams")
            .join(team_id);
        Ok(TeamWorkspace {
            workspace_id: workspace_id.to_string(),
            team_id: team_id.to_string(),
            root,
        })
    }

    /// Validates and idempotently initializes a team's shared host workspace on disk.
    pub fn ensure_team_workspace(
        &self,
        workspace_id: &str,
        team_id: &str,
    ) -> Result<TeamWorkspace> {
        let ws = self.team_workspace(workspace_id, team_id)?;
        ws.ensure()?;
        Ok(ws)
    }

    /// Recursively removes a team's shared host workspace directory from disk.
    pub fn delete_team_workspace(&self, workspace_id: &str, team_id: &str) -> Result<()> {
        let ws = self.team_workspace(workspace_id, team_id)?;
        ws.delete()
    }

    // ---------- Platform Skill Library & Bot Workspace Sync ----------

    /// Root directory for platform skills in a workspace: `<data_dir>/workspaces/<workspace_id>/skills/`.
    pub fn platform_skills_dir(&self, workspace_id: &str) -> Result<PathBuf> {
        validate_path_segment("workspace_id", workspace_id)?;
        Ok(self
            .data_dir
            .join("workspaces")
            .join(workspace_id)
            .join("skills"))
    }

    /// Directory for a single platform skill: `<data_dir>/workspaces/<workspace_id>/skills/<skill_name>/`.
    pub fn platform_skill_dir(&self, workspace_id: &str, skill_name: &str) -> Result<PathBuf> {
        validate_skill_name(skill_name)?;
        Ok(self.platform_skills_dir(workspace_id)?.join(skill_name))
    }

    /// Writes `SKILL.md` (and optionally replaces/populates extra files) for a platform skill.
    pub fn write_platform_skill(
        &self,
        workspace_id: &str,
        skill_name: &str,
        raw_skill_md: &str,
        extra_files: Option<&[SkillFileInput]>,
    ) -> Result<()> {
        validate_skill_file_content(raw_skill_md)?;
        let dir = self.platform_skill_dir(workspace_id, skill_name)?;
        fs::create_dir_all(&dir).map_err(|e| {
            CoreError::Internal(format!("failed to create platform skill dir: {e}"))
        })?;
        fs::write(dir.join(SKILL_MD_FILENAME), raw_skill_md)
            .map_err(|e| CoreError::Internal(format!("failed to write platform SKILL.md: {e}")))?;
        if let Some(files) = extra_files {
            for f in files {
                self.write_platform_skill_file(workspace_id, skill_name, &f.path, &f.content)?;
            }
        }
        Ok(())
    }

    /// Reads a platform skill's `SKILL.md` and supporting resource file list.
    pub fn read_platform_skill(
        &self,
        workspace_id: &str,
        skill_name: &str,
    ) -> Result<StoredSkillContent> {
        let dir = self.platform_skill_dir(workspace_id, skill_name)?;
        let md_path = dir.join(SKILL_MD_FILENAME);
        let raw_skill_md = fs::read_to_string(&md_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound(format!("skill '{skill_name}' SKILL.md not found on disk"))
            } else {
                CoreError::Internal(format!("failed to read platform SKILL.md: {e}"))
            }
        })?;
        let parsed = parse_skill_md(&raw_skill_md)?;
        let files = list_skill_resource_files(&dir)?;
        Ok(StoredSkillContent {
            frontmatter: parsed.frontmatter,
            body: parsed.body,
            raw_skill_md,
            files,
        })
    }

    /// Renames a platform skill directory on disk.
    pub fn rename_platform_skill(
        &self,
        workspace_id: &str,
        old_name: &str,
        new_name: &str,
    ) -> Result<()> {
        if old_name == new_name {
            return Ok(());
        }
        let old_dir = self.platform_skill_dir(workspace_id, old_name)?;
        let new_dir = self.platform_skill_dir(workspace_id, new_name)?;
        if new_dir.exists() {
            return Err(CoreError::Conflict(format!(
                "skill directory '{new_name}' already exists"
            )));
        }
        if old_dir.is_dir() {
            if let Some(parent) = new_dir.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    CoreError::Internal(format!("failed to create skills root dir: {e}"))
                })?;
            }
            fs::rename(&old_dir, &new_dir).map_err(|e| {
                CoreError::Internal(format!(
                    "failed to rename skill dir '{}' -> '{}': {e}",
                    old_dir.display(),
                    new_dir.display()
                ))
            })?;
        }
        Ok(())
    }

    /// Deletes a platform skill directory from disk (idempotent if already absent).
    pub fn delete_platform_skill(&self, workspace_id: &str, skill_name: &str) -> Result<()> {
        let dir = self.platform_skill_dir(workspace_id, skill_name)?;
        match fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(CoreError::Internal(format!(
                "failed to delete platform skill dir {}: {e}",
                dir.display()
            ))),
        }
    }

    /// Reads an extra supporting file inside a platform skill directory.
    pub fn read_platform_skill_file(
        &self,
        workspace_id: &str,
        skill_name: &str,
        rel_path: &str,
    ) -> Result<String> {
        let clean = validate_skill_resource_path(rel_path)?;
        let dir = self.platform_skill_dir(workspace_id, skill_name)?;
        let target = dir.join(&clean);
        if !target.is_file() {
            return Err(CoreError::NotFound(format!(
                "resource file '{clean}' not found in skill '{skill_name}'"
            )));
        }
        fs::read_to_string(&target).map_err(|e| {
            CoreError::InvalidInput(format!("failed to read resource file '{clean}': {e}"))
        })
    }

    /// Creates or updates a supporting file inside a platform skill directory.
    pub fn write_platform_skill_file(
        &self,
        workspace_id: &str,
        skill_name: &str,
        rel_path: &str,
        content: &str,
    ) -> Result<String> {
        let clean = validate_skill_resource_path(rel_path)?;
        validate_skill_file_content(content)?;
        let dir = self.platform_skill_dir(workspace_id, skill_name)?;
        if !dir.is_dir() {
            return Err(CoreError::NotFound(format!(
                "platform skill '{skill_name}' not found on disk"
            )));
        }
        let target = dir.join(&clean);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                CoreError::Internal(format!("failed to create resource parent dir: {e}"))
            })?;
        }
        fs::write(&target, content).map_err(|e| {
            CoreError::Internal(format!("failed to write resource file '{clean}': {e}"))
        })?;
        Ok(clean)
    }

    /// Deletes a supporting file inside a platform skill directory and prunes empty parent subdirs.
    pub fn delete_platform_skill_file(
        &self,
        workspace_id: &str,
        skill_name: &str,
        rel_path: &str,
    ) -> Result<()> {
        let clean = validate_skill_resource_path(rel_path)?;
        let dir = self.platform_skill_dir(workspace_id, skill_name)?;
        let target = dir.join(&clean);
        match fs::remove_file(&target) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(CoreError::NotFound(format!(
                    "resource file '{clean}' not found in skill '{skill_name}'"
                )));
            }
            Err(e) => {
                return Err(CoreError::Internal(format!(
                    "failed to delete resource file '{clean}': {e}"
                )));
            }
        }
        // Prune empty intermediate directories up to `dir`
        let mut cursor = target.parent();
        while let Some(p) = cursor {
            if p == dir {
                break;
            }
            if let Ok(mut it) = fs::read_dir(p)
                && it.next().is_none()
            {
                let _ = fs::remove_dir(p);
                cursor = p.parent();
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Copies a single platform skill into a bot's host workspace (`bots/<bot_id>/skills/<name>/`).
    pub fn copy_skill_to_bot(
        &self,
        workspace_id: &str,
        bot_id: &str,
        skill_name: &str,
    ) -> Result<()> {
        let src = self.platform_skill_dir(workspace_id, skill_name)?;
        let ws = self.ensure_bot_workspace(workspace_id, bot_id)?;
        let dst = ws.skills().join(skill_name);
        copy_dir_replace(&src, &dst)
    }

    /// Removes a single skill copy from a bot's host workspace (idempotent).
    pub fn remove_skill_from_bot(
        &self,
        workspace_id: &str,
        bot_id: &str,
        skill_name: &str,
    ) -> Result<()> {
        validate_skill_name(skill_name)?;
        let ws = self.bot_workspace(workspace_id, bot_id)?;
        let dst = ws.skills().join(skill_name);
        match fs::remove_dir_all(&dst) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(CoreError::Internal(format!(
                "failed to remove skill '{skill_name}' from bot workspace: {e}"
            ))),
        }
    }

    /// Synchronizes a bot's host `skills/` directory to match the exact set of attached platform skills:
    /// copies every attached skill from platform storage and deletes any stale skill directories.
    pub fn sync_bot_skills(
        &self,
        workspace_id: &str,
        bot_id: &str,
        attached_skill_names: &[String],
    ) -> Result<()> {
        let ws = self.ensure_bot_workspace(workspace_id, bot_id)?;
        let skills_root = ws.skills();
        let wanted: BTreeSet<&str> = attached_skill_names.iter().map(String::as_str).collect();

        if skills_root.is_dir() {
            for entry in fs::read_dir(&skills_root)
                .map_err(|e| CoreError::Internal(format!("failed to read bot skills dir: {e}")))?
            {
                let entry = entry.map_err(|e| {
                    CoreError::Internal(format!("failed to iterate bot skills dir: {e}"))
                })?;
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if !wanted.contains(name_str.as_ref()) {
                    let p = entry.path();
                    if p.is_dir() {
                        let _ = fs::remove_dir_all(&p);
                    } else {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        }

        for skill_name in attached_skill_names {
            self.copy_skill_to_bot(workspace_id, bot_id, skill_name)?;
        }
        Ok(())
    }

    /// Discovers all valid skills currently installed in a bot's host workspace (`bots/<bot_id>/skills/`).
    pub fn discover_bot_skills(
        &self,
        workspace_id: &str,
        bot_id: &str,
    ) -> Result<SkillDiscoveryResult> {
        let ws = self.bot_workspace(workspace_id, bot_id)?;
        Ok(discover_bot_skills(&ws.skills()))
    }

    /// Collects all files under `bots/<bot_id>/skills/` as `(relative_path_under_skills, bytes)`
    /// for mirroring into a bot's Computer sandbox (`/home/cua/workspace/.agents/skills/`).
    pub fn collect_bot_skill_files(
        &self,
        workspace_id: &str,
        bot_id: &str,
    ) -> Result<Vec<(String, Vec<u8>)>> {
        let ws = self.bot_workspace(workspace_id, bot_id)?;
        collect_all_files_under(&ws.skills())
    }
}

/// Validates and normalizes a relative path inside a team's shared `files/` root.
/// Returns `(canonical_root, normalized_relative_path, resolved_full_path)`.
fn resolve_team_file_path(
    files_root: &Path,
    raw_rel: &str,
    allow_root: bool,
) -> Result<(PathBuf, PathBuf, PathBuf)> {
    if raw_rel.contains('\0') {
        return Err(CoreError::InvalidInput(
            "path must not contain null bytes".to_string(),
        ));
    }
    let trimmed = raw_rel.trim().trim_start_matches('/');
    let mut normalized = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.is_empty() {
                    continue;
                }
                normalized.push(part);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::InvalidInput(
                    "invalid path: traversal and absolute paths are forbidden".to_string(),
                ));
            }
        }
    }
    if normalized.as_os_str().is_empty() && !allow_root {
        return Err(CoreError::InvalidInput("path is required".to_string()));
    }
    let canon_root = fs::canonicalize(files_root).map_err(|e| {
        CoreError::Internal(format!(
            "failed to canonicalize team files root {}: {e}",
            files_root.display()
        ))
    })?;
    let full = canon_root.join(&normalized);

    // Ensure no existing ancestor or target symlink escapes the team files root.
    let mut check = full.as_path();
    loop {
        if check.exists() {
            let canon_existing = fs::canonicalize(check)
                .map_err(|e| CoreError::Internal(format!("failed to resolve team path: {e}")))?;
            if !canon_existing.starts_with(&canon_root) {
                return Err(CoreError::InvalidInput(
                    "path escapes team shared workspace".to_string(),
                ));
            }
            break;
        }
        match check.parent() {
            Some(p) => check = p,
            None => break,
        }
    }

    Ok((canon_root, normalized, full))
}

/// Host-side shared file workspace for a Team:
/// `<data_dir>/workspaces/<workspace_id>/teams/<team_id>/files/`.
#[derive(Debug, Clone)]
pub struct TeamWorkspace {
    workspace_id: String,
    team_id: String,
    root: PathBuf,
}

impl TeamWorkspace {
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub fn team_id(&self) -> &str {
        &self.team_id
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn files(&self) -> PathBuf {
        self.root.join("files")
    }

    pub fn ensure(&self) -> Result<()> {
        fs::create_dir_all(self.files()).map_err(|e| {
            CoreError::Internal(format!("failed to create team shared workspace dir: {e}"))
        })?;
        Ok(())
    }

    pub fn delete(&self) -> Result<()> {
        match fs::remove_dir_all(&self.root) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(CoreError::Internal(format!(
                "failed to delete team workspace {}: {e}",
                self.root.display()
            ))),
        }
    }

    pub fn list_files(&self, rel_dir: &str) -> Result<Vec<FileEntry>> {
        self.ensure()?;
        let (canon_root, _norm, target) = resolve_team_file_path(&self.files(), rel_dir, true)?;
        if !target.exists() {
            return Err(CoreError::NotFound(format!(
                "directory not found: {rel_dir}"
            )));
        }
        if !target.is_dir() {
            return Err(CoreError::InvalidInput(format!(
                "path is not a directory: {rel_dir}"
            )));
        }
        let mut entries = Vec::new();
        let read_dir = fs::read_dir(&target)
            .map_err(|e| CoreError::Internal(format!("failed to read team workspace dir: {e}")))?;
        for item in read_dir {
            let item = item
                .map_err(|e| CoreError::Internal(format!("failed to read directory entry: {e}")))?;
            let path = item.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| {
                CoreError::Internal(format!("failed to stat team workspace entry: {e}"))
            })?;
            if meta.file_type().is_symlink() {
                continue;
            }
            let rel = path
                .strip_prefix(&canon_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let name = item.file_name().to_string_lossy().to_string();
            let modified_at = meta
                .modified()
                .ok()
                .map(|t| DateTime::<Utc>::from(t).to_rfc3339());
            entries.push(FileEntry {
                name,
                path: rel,
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified_at,
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }

    pub fn read_file(&self, rel_path: &str) -> Result<Vec<u8>> {
        self.ensure()?;
        let (_root, _norm, target) = resolve_team_file_path(&self.files(), rel_path, false)?;
        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound(format!("file not found: {rel_path}"))
            } else {
                CoreError::Internal(format!("failed to stat team file: {e}"))
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::InvalidInput(
                "symlinks are not allowed in team workspace".to_string(),
            ));
        }
        if meta.is_dir() {
            return Err(CoreError::InvalidInput(format!(
                "path is a directory: {rel_path}"
            )));
        }
        if meta.len() as usize > MAX_TEAM_FILE_BYTES {
            return Err(CoreError::InvalidInput(format!(
                "file exceeds {} byte limit",
                MAX_TEAM_FILE_BYTES
            )));
        }
        fs::read(&target).map_err(|e| CoreError::Internal(format!("failed to read team file: {e}")))
    }

    pub fn write_file(&self, rel_path: &str, bytes: &[u8]) -> Result<()> {
        if bytes.len() > MAX_TEAM_FILE_BYTES {
            return Err(CoreError::InvalidInput(format!(
                "file exceeds {} byte limit",
                MAX_TEAM_FILE_BYTES
            )));
        }
        self.ensure()?;
        let (_root, _norm, target) = resolve_team_file_path(&self.files(), rel_path, false)?;
        if target.is_dir() {
            return Err(CoreError::InvalidInput(format!(
                "cannot overwrite directory with file: {rel_path}"
            )));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                CoreError::Internal(format!("failed to create parent directory: {e}"))
            })?;
        }
        fs::write(&target, bytes)
            .map_err(|e| CoreError::Internal(format!("failed to write team file: {e}")))
    }

    pub fn mkdir(&self, rel_path: &str) -> Result<()> {
        self.ensure()?;
        let (_root, _norm, target) = resolve_team_file_path(&self.files(), rel_path, false)?;
        if target.exists() && !target.is_dir() {
            return Err(CoreError::Conflict(format!(
                "a file already exists at path: {rel_path}"
            )));
        }
        fs::create_dir_all(&target)
            .map_err(|e| CoreError::Internal(format!("failed to create directory: {e}")))
    }

    pub fn delete_path(&self, rel_path: &str) -> Result<()> {
        self.ensure()?;
        let (_root, _norm, target) = resolve_team_file_path(&self.files(), rel_path, false)?;
        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound(format!("path not found: {rel_path}"))
            } else {
                CoreError::Internal(format!("failed to stat path: {e}"))
            }
        })?;
        if meta.is_dir() {
            fs::remove_dir_all(&target)
                .map_err(|e| CoreError::Internal(format!("failed to delete directory: {e}")))
        } else {
            fs::remove_file(&target)
                .map_err(|e| CoreError::Internal(format!("failed to delete file: {e}")))
        }
    }

    pub fn move_path(&self, from: &str, to: &str) -> Result<()> {
        self.ensure()?;
        let (_root, _norm_from, src) = resolve_team_file_path(&self.files(), from, false)?;
        let (_root2, _norm_to, dst) = resolve_team_file_path(&self.files(), to, false)?;
        if !src.exists() {
            return Err(CoreError::NotFound(format!(
                "source path not found: {from}"
            )));
        }
        if dst.starts_with(&src) && dst != src {
            return Err(CoreError::InvalidInput(
                "cannot move a directory inside itself".to_string(),
            ));
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                CoreError::Internal(format!("failed to create destination directory: {e}"))
            })?;
        }
        fs::rename(&src, &dst).map_err(|e| CoreError::Internal(format!("failed to move path: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_validation_rejects_traversal_and_bad_segments() {
        let mgr = BotWorkspaceManager::new_temp().unwrap();

        for bad in [
            "",
            ".",
            "..",
            "../evil",
            "a/b",
            "a\\b",
            ".hidden",
            "foo..bar",
            "bad space",
            "null\0byte",
        ] {
            assert!(
                mgr.bot_workspace(bad, "bot_1").is_err(),
                "expected workspace_id '{bad}' to be rejected"
            );
            assert!(
                mgr.bot_workspace("ws_1", bad).is_err(),
                "expected bot_id '{bad}' to be rejected"
            );
        }

        let too_long = "a".repeat(MAX_SEGMENT_LEN + 1);
        assert!(mgr.bot_workspace(&too_long, "bot_1").is_err());

        let valid = mgr.bot_workspace("ws_01HZX", "bot-123.v1").unwrap();
        assert!(
            valid
                .root()
                .ends_with(Path::new("workspaces/ws_01HZX/bots/bot-123.v1"))
        );
        assert_eq!(valid.memory(), valid.root().join("memory"));
        assert_eq!(valid.skills(), valid.root().join("skills"));
    }

    #[test]
    fn lifecycle_ensure_lazy_open_and_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = BotWorkspaceManager::new(tmp.path());

        // Lazy ensure via open_memory
        let store = mgr.open_memory("ws_a", "bot_1").unwrap();
        let ws = mgr.bot_workspace("ws_a", "bot_1").unwrap();
        assert!(ws.root().is_dir());
        assert!(ws.memory().is_dir());
        assert!(ws.skills().is_dir());
        assert!(ws.memory().join("LOG.txt").is_file());
        assert!(ws.memory().join("TREE").is_dir());
        assert!(ws.memory().join("config").is_file());

        // Writing a memory persists inside this bot's workspace
        store.note("hello workspace").unwrap();
        assert_eq!(store.log_len().unwrap(), 1);

        // Idempotent re-ensure preserves existing data
        mgr.ensure_bot_workspace("ws_a", "bot_1").unwrap();
        assert_eq!(store.log_len().unwrap(), 1);

        // Delete recursively removes workspace directory
        mgr.delete_bot_workspace("ws_a", "bot_1").unwrap();
        assert!(!ws.root().exists());

        // Second delete is idempotent
        mgr.delete_bot_workspace("ws_a", "bot_1").unwrap();
    }

    #[test]
    fn team_workspace_file_ops_and_traversal_protection() {
        let mgr = BotWorkspaceManager::new_temp().unwrap();
        let tws = mgr.ensure_team_workspace("ws_1", "team_1").unwrap();

        tws.write_file("docs/spec.md", b"# Spec\nhello").unwrap();
        tws.mkdir("reviews").unwrap();

        let root_entries = tws.list_files("").unwrap();
        assert_eq!(root_entries.len(), 2);
        assert!(root_entries[0].is_dir);
        assert_eq!(root_entries[0].name, "docs");

        let bytes = tws.read_file("docs/spec.md").unwrap();
        assert_eq!(bytes, b"# Spec\nhello");

        tws.move_path("docs/spec.md", "reviews/spec-v1.md").unwrap();
        assert!(tws.read_file("docs/spec.md").is_err());
        assert_eq!(
            tws.read_file("reviews/spec-v1.md").unwrap(),
            b"# Spec\nhello"
        );

        // Path traversal rejected
        assert!(tws.read_file("../secret").is_err());
        assert!(tws.write_file("docs/../../escape.txt", b"x").is_err());
        assert!(tws.delete_path("").is_err());

        tws.delete_path("reviews/spec-v1.md").unwrap();
        assert!(tws.read_file("reviews/spec-v1.md").is_err());

        mgr.delete_team_workspace("ws_1", "team_1").unwrap();
        assert!(!tws.root().exists());
    }
}
