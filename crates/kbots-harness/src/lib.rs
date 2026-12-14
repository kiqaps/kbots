pub mod acp;
pub mod presets;
pub mod registry;
pub mod sandbox_env;

pub use acp::{AcpDriverConfig, AcpHarness};
pub use presets::{
    AcpPresetDescriptor, BUILTIN_ACP_PRESETS, ResolvedAcpConfig, check_min_version,
    find_acp_preset, parse_semver_triple, resolve_acp_config,
};
pub use registry::HarnessRegistry;
pub use sandbox_env::{
    default_scratch_root, find_binary_on_path, prepare_bot_scratch_dir, spawn_sandboxed_process,
    terminate_process_group,
};
