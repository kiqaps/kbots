#[tokio::main]
async fn main() -> anyhow::Result<()> {
    kbots_emulators::agent_emulator::run_acp_stdio_server().await
}
