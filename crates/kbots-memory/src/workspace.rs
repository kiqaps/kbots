use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kbots_core::{CoreError, Result};

use crate::optmem::OptMemStore;

const MAX_SEGMENT_LEN: usize = 128;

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
}
