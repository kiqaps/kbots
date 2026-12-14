# AGENTS.md

Guidelines for coding agents working in this repository.

## Toolchains, Runtimes, and SDKs (`mise`)

- Use [`mise`](https://mise.jdx.dev/) to install and manage all SDKs, runtimes, and toolchains. Do not install language toolchains directly via system package managers or standalone version managers (e.g., `rustup`, `nvm`, `pyenv`).
- Declare project tools in `mise.toml` (e.g., via `mise use <tool>`) and install them with `mise install`.
- In non-interactive shells or agent environments where `mise` shell activation is not loaded, invoke tools through `mise exec -- <command>` (or `mise x -- <command>`).

## Rust Setup (`mr-boxington`)

- Always configure Rust in `mise` with `mr_boxington` enabled alongside `mr-boxington` (`mbx`) so Cargo uses the shared build cache.
- In `mise.toml`:
  ```toml
  [tools]
  rust = { version = "stable", mr_boxington = true }
  mr-boxington = "latest"
  ```
- Or via CLI (keep `--tool-option` immediately before `rust`):
  ```bash
  mise use --tool-option mr_boxington=true rust mr-boxington
  ```
- Run Cargo commands via `mise` (e.g., `mise exec -- cargo build`, `mise exec -- cargo test`, `mise exec -- cargo clippy`) to ensure `mr-boxington` intercepts builds.
- If the Rust cache/wrapper setup needs verification, run `mise exec -- mbx doctor` (or `mise exec -- mbx setup --status`).

## Git Commits (Conventional Commits)

- Follow the [Conventional Commits](https://www.conventionalcommits.org/) specification for all commit messages:
  ```text
  <type>[optional scope]: <description>
  ```
- Use standard types: `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`.
- Indicate breaking changes with `!` after the type/scope (e.g., `feat!: ...`) and/or a `BREAKING CHANGE:` footer.
- Keep commit subjects concise, imperative, and scoped to a single logical change.

## Issue Tracking & Progress Reporting

- Report progress on a related GitHub issue for every task or change you work on.
- Before starting work, check whether an existing issue already covers the task (e.g., via `gh issue list`).
- If no related issue exists, create one first (e.g., via `gh issue create`) with a clear title and scope so progress can be tracked there.
- Post concise progress updates as comments on the issue (e.g., via `gh issue comment`) as work advances (plan/kickoff, key milestones, blockers, verification, and completion), and reference the issue in commits and pull requests when applicable.

