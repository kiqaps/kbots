use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use utoipa::ToSchema;

use crate::error::Result;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxKind {
    None,
    DockerCua,
    EmulatorCua,
}

impl SandboxKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DockerCua => "docker_cua",
            Self::EmulatorCua => "emulator_cua",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "docker_cua" => Some(Self::DockerCua),
            "emulator_cua" => Some(Self::EmulatorCua),
            _ => None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxState {
    Disabled,
    Creating,
    Running,
    Paused,
    Stopped,
    Error,
    Destroyed,
}

impl SandboxState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Creating => "creating",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Error => "error",
            Self::Destroyed => "destroyed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "disabled" => Some(Self::Disabled),
            "creating" => Some(Self::Creating),
            "running" => Some(Self::Running),
            "paused" => Some(Self::Paused),
            "stopped" => Some(Self::Stopped),
            "error" => Some(Self::Error),
            "destroyed" => Some(Self::Destroyed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxSpec {
    pub workspace_id: String,
    pub bot_id: String,
    pub volume_name: String,
    pub cua_env_token: String,
    pub existing_external_id: Option<String>,
    pub image: Option<String>,
    pub memory_mb: Option<u64>,
    pub cpu_cores: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxHandle {
    pub provider: SandboxKind,
    pub external_id: String,
    pub volume_name: String,
    pub mcp_url: String,
    pub cua_env_token: String,
    pub state: SandboxState,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SandboxHealth {
    pub healthy: bool,
    pub state: SandboxState,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DesktopInput {
    Click {
        x: i32,
        y: i32,
        #[serde(default)]
        button: Option<String>,
    },
    DoubleClick {
        x: i32,
        y: i32,
    },
    RightClick {
        x: i32,
        y: i32,
    },
    TypeText {
        text: String,
    },
    PressKey {
        key: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_at: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PtyInput {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Close,
}

pub struct PtyStream {
    pub tx: mpsc::Sender<PtyInput>,
    pub rx: mpsc::Receiver<Vec<u8>>,
}

#[async_trait]
pub trait SandboxProvider: Send + Sync {
    fn kind(&self) -> SandboxKind;

    async fn ensure_running(&self, spec: &SandboxSpec) -> Result<SandboxHandle>;
    async fn stop(&self, external_id: &str) -> Result<()>;
    async fn pause(&self, external_id: &str) -> Result<()>;
    async fn destroy(&self, external_id: &str) -> Result<()>;
    async fn health(&self, external_id: &str) -> Result<SandboxHealth>;

    async fn screenshot(&self, handle: &SandboxHandle) -> Result<Vec<u8>>;
    async fn send_input(&self, handle: &SandboxHandle, input: DesktopInput) -> Result<()>;
    async fn exec_command(
        &self,
        handle: &SandboxHandle,
        cmd: &str,
        timeout: Duration,
    ) -> Result<ExecOutput>;

    async fn list_files(&self, handle: &SandboxHandle, path: &str) -> Result<Vec<FileEntry>>;
    async fn read_file(&self, handle: &SandboxHandle, path: &str) -> Result<Vec<u8>>;
    async fn write_file(&self, handle: &SandboxHandle, path: &str, data: &[u8]) -> Result<()>;
    async fn delete_file(&self, handle: &SandboxHandle, path: &str) -> Result<()>;

    async fn open_pty(&self, handle: &SandboxHandle, cols: u16, rows: u16) -> Result<PtyStream>;
}
