<img src="assets/icon.svg" width="64" height="64" alt="kbots">

# kbots

**Self-hosted multi-bot AI workspace** built as a single compiled Rust binary with an embedded responsive React 19 PWA.

Each bot gets:
- **Embedded Rust Agent Runtime (Rig `0.47.2`)** — runs multi-turn agent loops, streaming text/reasoning deltas, token usage tracking, and MCP tool calling (`rig-rmcp` / `rmcp`) completely in-process with zero external CLI binaries required. Supports strictly two provider types:
  - **`openai_compatible`**: any OpenAI-compatible HTTP API (OpenAI Platform, OpenRouter, Ollama, vLLM, LiteLLM, DeepSeek, Groq) using either **`chat`** (`/chat/completions`) or **`responses`** (`/responses`) mode, optional API key, and encrypted custom headers.
  - **`openai_oauth`**: sign in with a ChatGPT subscription (Plus, Pro, Team, Enterprise) exclusively via the **OAuth 2.0 Device Code flow** (`auth.openai.com/codex/device`) backed by `rig::providers::chatgpt` and automatic single-flight encrypted token refresh.
  - Plus an in-process deterministic `emulator` harness for `--emulator-mode` and offline tests.
- **Persistent Linux Bot Computer (Cua Docker Sandbox)** — optional, on-demand `ghcr.io/trycua/linux:24.04` container with desktop GUI stream, interactive xterm.js PTY terminal, file explorer, persistent `/home/cua/workspace` volume, lazy wake on tool call, and automatic idle shutdown (default 15 minutes, configurable via `--sandbox-idle-timeout-secs` / `KBOTS_SANDBOX_IDLE_TIMEOUT_SECS` or per bot).
- **Routines Scheduler & Internal `kbots` MCP** — 5-field cron + IANA timezone schedules, one-shot timers, HMAC-SHA256 signed webhooks, integration event subscriptions, and 14 built-in MCP tools (`sandbox_*`, `routines_*`, `memory_*`, `notify_user`) so bots can self-schedule and manage durable FTS5 memory.
- **Pluggable Integrations** — Streamable HTTP MCP (`2025-06-18`), owner-only local stdio MCP, Slack, and GitHub connectors with ChaCha20-Poly1305 encrypted secrets.
- **Local Auth & RBAC** — Argon2id password hashing, HttpOnly sessions, SHA-256 `kb_...` API tokens, owner/member roles, and loopback-only `--dev-no-auth`.

## Prerequisites

Toolchains are managed via [`mise`](https://mise.jdx.dev/) (see `mise.toml`):

```bash
mise install
```

- **For real Bot Computers**: Docker daemon (`ghcr.io/trycua/linux:24.04` is pulled automatically on first sandbox start, or can be pre-pulled in System Settings).
- **For live LLMs**: configure an `openai_compatible` or `openai_oauth` provider in **System Settings → LLM Providers** (or set `KBOTS_LLM_BASE_URL` / `KBOTS_LLM_API_KEY` / `OPENAI_API_KEY` / `KBOTS_LLM_API_MODE` / `KBOTS_LLM_MODEL` env vars as fallback). No external agent CLIs need to be installed on the host.
- **For zero-dependency local development / CI**: no Docker or API keys needed when running with `--emulator-mode`.

## Quickstart

### 1. Build the Single Binary (Embedded PWA)

```bash
make build-release
# Runs: pnpm --dir web build && cargo build --release -p kbots-cli
```

Run the standalone binary from any directory (no `web/` folder required on disk):

```bash
./target/release/kbots serve --host 127.0.0.1 --port 3000
```

Open `http://127.0.0.1:3000` to create your workspace owner account at `/setup`.

### Automatic Self-Update

On startup, `kbots` checks GitHub Releases (`kiqaps/kbots`) for a newer version. When a newer release is published for the current OS/architecture, it downloads the release archive, verifies its SHA-256 checksum (`SHA256SUMS.txt` / GitHub asset digest), atomically replaces the running executable, and re-executes in place with the original arguments.

- **Fail-open**: if offline, rate-limited, or the binary path is not writable, `kbots` logs a warning and continues running the current binary.
- **Disable auto-update**: pass `--no-auto-update` or set `KBOTS_NO_AUTO_UPDATE=1`.
- **Manual check / update**:
  ```bash
  kbots update --check
  kbots update
  ```
- **Configuration env vars**:
  - `KBOTS_NO_AUTO_UPDATE` — set to `1`/`true` to skip startup auto-update.
  - `KBOTS_UPDATE_REPO` — override GitHub `owner/repo` (default: `kiqaps/kbots`).
  - `KBOTS_UPDATE_API_BASE` — override GitHub API base URL (default: `https://api.github.com`).
  - `KBOTS_GITHUB_TOKEN` (or `GITHUB_TOKEN`) — optional Bearer token for higher GitHub API rate limits.

### Logging & Observability

`kbots` includes a built-in, structured observability pipeline for the single binary:

- **Console & Rotating JSONL Persistence**: `kbots serve` streams human-readable (`compact`/`pretty`) or `json` logs to stderr and persists structured JSONL records to `<data_dir>/logs/kbots.jsonl` with automatic daily/size rotation, archive pruning, secret redaction (`password`, `token`, `secret`, `authorization`, `cookie`, `custom_headers`, `code_verifier`, `authorization_code`, `user_code`, `Bearer`, `sk-`, `kb_`, `kbmcp_`, `cua_`), and panic hook capture.
- **Request & Subsystem Correlation**: Every HTTP request is assigned or echoes an `x-request-id` header and propagates structured tracing spans (`request_id`, `workspace_id`, `bot_id`, `thread_id`, `routine_id`, `run_id`) across HTTP, Auth, Chat turns, the embedded Rig runtime (`rig` / `rmcp` MCP pool), Sandboxes, Routines, Internal/Integration MCP tools, Webhooks, and SQLite.
- **CLI Log Inspection (`kbots logs`)**:
  ```bash
  # Tail persisted JSONL logs with filtering (even offline or after a crash)
  kbots logs --level warn --lines 100
  kbots logs --target kbots_harness --bot-id <bot_id> --follow
  kbots logs --request-id <req_id> --json
  ```
- **Live Web UI & Runtime Filter Reload**: Workspace owners can view real-time SSE logs, inspect structured spans/fields, export JSONL snapshots, and reload the active `EnvFilter` live without restarting from **System Settings -> System Logs & Observability** (or via `GET /api/system/logs`, `GET /api/system/logs/stream`, `GET /api/system/logs/config`, `PUT /api/system/logs/filter`).
- **Logging flags & env vars**:
  - `--log-level` / `KBOTS_LOG_LEVEL` — coarse level (`trace`, `debug`, `info`, `warn`, `error`).
  - `--log-filter` / `KBOTS_LOG` (or `RUST_LOG`) — full `EnvFilter` directive.
  - `--log-format` / `KBOTS_LOG_FORMAT` — `compact` (default), `pretty`, or `json`.
  - `--log-dir` / `KBOTS_LOG_DIR` — override JSONL log directory (defaults to `<data_dir>/logs` for `serve`).
  - `--no-log-file` / `KBOTS_NO_LOG_FILE=1` — disable persistent file sink.
  - `--log-max-bytes` / `KBOTS_LOG_MAX_BYTES` — max active file size before rotation (default `10485760` / 10 MiB).
  - `--log-max-files` / `KBOTS_LOG_MAX_FILES` — max rotated archive files kept (default `10`).

### 2. Zero-Dependency Emulator Dev Loop

Starts the server on loopback with `--dev-no-auth` plus embedded local Agent Emulator, Cua Sandbox, Slack, and GitHub emulators:

```bash
make dev
# Runs: mise exec -- cargo run -p kbots-cli -- serve --dev-no-auth --emulator-mode
```

You can also run the standalone emulator cluster directly:

```bash
mise exec -- cargo run -p kbots-cli -- emulators --port-base 19000
```

## Verification & Testing

```bash
# Format & Clippy (zero warnings)
make fmt
make clippy

# Full Rust unit & integration test suite (offline emulators)
make test

# Real Docker Cua conformance test (requires Docker + ghcr.io/trycua/linux:24.04)
KBOTS_DOCKER_TESTS=1 mise exec -- cargo test -p kbots-sandbox docker_cua -- --nocapture

# OpenAPI -> TypeScript schema codegen & frontend build
make api-gen
mise exec -- pnpm --dir web typecheck
mise exec -- pnpm --dir web build

# Playwright Desktop (1440x900) & Mobile (390x844) E2E against the compiled release binary
KBOTS_BIN="$PWD/target/release/kbots" mise exec -- pnpm --dir web e2e
```
