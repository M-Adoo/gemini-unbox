//! `gemini-unbox` — strictly unidirectional 4-layer crate architecture (`L0 -> L1 -> L2 -> L3 -> L4`):
//!
//! - **L0 Foundation**: `i18n`, `paths`, `fs_store` (zero internal dependencies).
//! - **L1 Pure Domain**: `prompts`, `policy` (`rules` + `workspace`), `history`, `env_bridge`.
//! - **L2 Execution & Update Engine**: `installer`, `exec`, `update` (pure data outcomes, zero UI/daemon imports).
//! - **L3 Platform Services**: `ui` (`geometry`, `companion`, `macos`, `win32`), `runner`.
//! - **L4 Entrypoints**: `mcp` (stdio JSON-RPC 2.0 server), `cli` (argument parsing & orchestration).

#[cfg(not(any(target_os = "macos", windows)))]
compile_error!("gemini-unbox only supports macOS (Apple Silicon) and Windows.");

// L0: Foundation
mod fs_store;
mod i18n;
mod paths;

// L1: Pure Domain
mod env_bridge;
mod history;
mod policy;
mod prompts;

// L2: Execution & Update Engine
mod exec;
mod installer;
mod update;

// L3: Platform Services
mod runner;
mod ui;

// L4: Protocol & CLI Entrypoints
mod cli;
mod mcp;

fn main() {
    cli::run();
}
