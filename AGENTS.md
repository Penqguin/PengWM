# Repository Guidelines

## Project Structure

PengWM is a Rust workspace with two crates: `pengwm-core/` contains platform independent models and layout logic; `pengwm-daemon/` contains the daemon, CLI, in-process menubar/workspace pills, and macOS Accessibility/Core Graphics integration. All unit and integration tests live in dedicated files under `tests/` directories (never inline inside production `.rs` files). `docs/` holds user guides, architecture notes, and ADRs. `edge/` is the TypeScript Cloudflare distribution site and installer support.

## Build, Test, and Development

- `cargo build` builds the workspace in debug mode; use `cargo build --release` for distributable binaries.
- `cargo test` runs the Rust suite. Core logic tests run cross-platform; macOS integration tests require macOS.
- `cargo fmt` formats Rust code; `cargo clippy` runs Rust lints.
- On macOS, `RUST_LOG=debug ./target/debug/pengwm` starts a debug daemon. Run CLI commands such as `./target/debug/pengwm state` from another terminal.
- In `edge/`, `npm run dev` starts the local Cloudflare dev server and `npm run deploy` deploys it (requires configured Cloudflare access).

## Coding Style and Naming

Follow standard Rust formatting (`rustfmt`): four-space indentation, `snake_case` for modules/functions, and `UpperCamelCase` for types. Keep platform APIs in the daemon and platform independent behavior in `pengwm-core`. Keep production `.rs` files free of inline `#[cfg(test)] mod tests { ... }` blocks: put module unit tests in dedicated files under that directory's `tests/` folder wired via `#[cfg(test)] #[path = "tests/<module>.rs"] mod tests;` (or `state/tests/unit/<module>.rs` inside `pengwm-daemon/src/state/`, `tests.rs` for directory modules like `layout/` and `config/keybinds/`). For TypeScript in `edge/`, follow the existing project configuration and use clear `camelCase` identifiers.

## Testing Guidance

Run `cargo test` after Rust changes and `cargo fmt --check` to verify formatting. Add regression tests for behavior changes in dedicated test files under `tests/` (never inline in production source files), including pure core logic where possible. For changes that affect real window management, validate interactively on macOS with Accessibility permission; avoid treating a successful build as proof of correct window behavior.

## Commits and Pull Requests

Recent commits use short, descriptive subjects, often with a conventional prefix such as `chore:`; release changes use `chore: bump all crates to ...`. Keep commits focused and explain the behavior changed. Pull requests should describe the user-visible effect, list validation commands and results, link related issues or ADRs, and include screenshots or reproduction steps for visual or interactive changes. Call out macOS-only behavior and configuration changes.

## Configuration and Architecture

Runtime configuration lives at `~/.config/pengwm/config.toml` (or `$XDG_CONFIG_HOME/pengwm/config.toml`). Keep secrets and machine-specific settings out of the repository. Consult `docs/architecture.md` and relevant `docs/adr/` records before changing workspace, window identity, or display behavior; update documentation when user-facing commands or configuration change.
