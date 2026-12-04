# gemini-unbox

[![Crates.io](https://img.shields.io/crates/v/gemini-unbox.svg)](https://crates.io/crates/gemini-unbox)
[![CI](https://github.com/M-Adoo/gemini-unbox/actions/workflows/ci.yml/badge.svg)](https://github.com/M-Adoo/gemini-unbox/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/M-Adoo/gemini-unbox.svg)](https://github.com/M-Adoo/gemini-unbox/releases/latest)
[![License: MIT](https://img.shields.io/crates/l/gemini-unbox.svg)](LICENSE)

**Host CLI, toolchain & credential runner for Gemini Desktop App on macOS & Windows — turn your Gemini Pro / Ultra quota into a real local coding & ops agent.**

Gemini Desktop App gives you generous frontier-model usage, but its built-in shell runs inside an isolated environment (virtual `$HOME`, blocked network, unavailable SSH / `gh` Keychain auth, and missing Homebrew / Cargo / Scoop / `mise` / `uv` toolchains). Meanwhile, generic `bash` / `cmd` MCP wrappers require Node.js or Python runtimes, expose wide-open shell injection surfaces, and fail on macOS Keychain (`401` / `errSecInteractionNotAllowed`).

`gemini-unbox` is a **lightweight (~800 KB), single-binary native Rust MCP server** built specifically for **Gemini Desktop App** on **macOS Apple Silicon (macOS 15+)** and **Windows (x64 & ARM64)**. It connects Gemini to your real host toolchains, credentials, and network — pairing **1-popup-max progressive native confirmation** with a **quiet, draggable bottom-right Companion Capsule (`◆ Unbox`)**.

## Install & Configure with One Agent Prompt

Already using **Claude Code**, **Cursor**, **Codex**, **Gemini CLI**, **Windsurf**, or any terminal-capable AI agent? Copy and paste this prompt — your agent will install `gemini-unbox`, verify your host environment, and walk you through the 4-field Gemini Desktop App setup step by step:

```text
Install and configure `gemini-unbox` (https://github.com/M-Adoo/gemini-unbox) on my machine, then guide me through connecting it in Gemini Desktop App:

1. Detect my OS and architecture (supported: macOS Apple Silicon `aarch64-apple-darwin`, Windows `x86_64-pc-windows-msvc`, Windows `aarch64-pc-windows-msvc`).
2. Install `gemini-unbox` using the fastest available method on my system:
   - If `cargo-binstall` is installed: `cargo binstall gemini-unbox -y`
   - Else if `cargo` is installed: `cargo install gemini-unbox --locked`
   - Else download the matching prebuilt binary from the latest GitHub Release of `M-Adoo/gemini-unbox` (`gemini-unbox-aarch64-apple-darwin`, `gemini-unbox-x86_64-pc-windows-msvc.exe`, or `gemini-unbox-aarch64-pc-windows-msvc.exe`). On macOS, remove quarantine (`xattr -d com.apple.quarantine`) and `chmod +x` first.
3. Run `gemini-unbox install` in my interactive terminal session (so on macOS it installs to `~/.local/bin/gemini-unbox` and starts the `io.gemini-unbox.runner` Aqua LaunchAgent), then run `gemini-unbox doctor` and confirm all checks pass.
4. Present the exact 4 values I should paste into Gemini Desktop App -> Settings / Connected Apps -> + Custom -> Local MCP:
   - Server Name: `gemini-unbox`
   - Description: exact output of `gemini-unbox copy-desc`
   - Command: exact absolute binary path printed by `gemini-unbox install`
   - Args: leave completely empty (and leave Sandbox Off if shown)
5. Remind me to open a New Chat in Gemini Desktop App after clicking Connect, and give me a quick verification prompt.
```

Once connected in Gemini Desktop App, open a **New Chat** and paste this verification prompt:

```text
Inspect my `gemini-unbox` configuration with `host_allowlist`, then run `git --version` inside one of my project folders via `host_run`.
```

## Why `gemini-unbox`?

| Capability | Gemini Built-in Sandbox | Generic `bash` / `cmd` MCP | **`gemini-unbox`** |
| :--- | :--- | :--- | :--- |
| Real `$HOME` / `USERPROFILE`, SSH & `gh` auth | Isolated sandbox | Fails on macOS Keychain (`401`) | **Live `Aqua` GUI session runner (real-time Keychain & SSH)** |
| Homebrew / Cargo / Scoop / WinGet / `uv` / `mise` | Missing from GUI `PATH` | Often missing in GUI `PATH` | **Auto-discovered on macOS & Windows** |
| Arbitrary shell-operator injection | Possible inside sandbox | High prompt-injection risk | **Impossible (direct OS `argv` spawn)** |
| Default directory/command assumptions | Sandboxed | Wide-open or arbitrary blacklists | **Zero assumptions (`allowed_roots = []`, `allowed_prefixes = []`)** |
| Async confirmation & zero-popup allowlist | Per-call network prompt | Custom modals hit 30s RPC timeouts | **1-popup-max native card + progressive `Always Allow` history** |
| Shell & script interpreter safety (`sh`, `python`, `node`, `npx`) | Unscoped | Can be permanently allowlisted by mistake | **Strictly one-time-only (`Always Allow` disabled automatically)** |
| Runtime footprint | Built-in | Node.js (`npx`) or Python (`uvx`) | **Single ~800 KB native Rust binary (no external runtime)** |

### Signature UX & Security Highlights

- **1-Popup-Max Progressive Confirmation (Zero RPC Timeouts)**:
  - **1st time (`prior_allow_count == 0`)**: Routes directly to Gemini Desktop App's native `Run Host Exec?` card (`Cancel` / `Allow`) with zero extra disk writes — **no `ask_question`, 1 click total**.
  - **Repeat runs (`prior_allow_count >= 1` in `history.json`)**: Presents a single `ask_question` card adding **`始终允许 <rule>（已 Allow N 次）`** alongside `允许本次` and `取消`, then resumes via `host_run` (`destructiveHint: false`) with a SHA-256-bound one-time approval ticket so you are **never prompted twice**.
- **Quiet, Draggable Bottom-Right Companion Capsule (`◆ Unbox`)**: Docked above Gemini's input bar on both **macOS** (`objc2` non-activating `NSPanel`) and **Windows** (`windows-sys` Per-Monitor v2 High-DPI `WS_EX_NOACTIVATE`), with drag-to-move position memory in `ui.json`, automatic occlusion hiding, a header **`自动更新`** toggle switch, recent command promotion (`[+ 允许]`), active rule revocation (`[×]`), and native directory selection (`[+ 目录]`).
- **Structural Guardrails & Atomic Persistence**:
  - **One-time-only scripts & shells**: Invocations starting with shells (`sh`, `bash`, `zsh`, `cmd`, `pwsh`, `wsl`), script interpreters (`python`, `node`, `deno`, `bun`, `ruby`, `perl`, `php`, `osascript`), dynamic runners (`npx`, `uvx`, `uv run`, `pnpm dlx`, `env`, `sudo`), or local script files (`./*`, `*.sh`, `*.py`, `*.js`) never offer permanent `Always Allow`.
  - **Protected credential & OS paths**: Broad roots (`/`, `$HOME`, `/Users`) and sensitive directories (`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.kube`, `~/.config`, `~/Library`, `%APPDATA%`, `%SystemRoot%`) are hard-blocked as workspaces (`CWD_FORBIDDEN`), preventing any tool call from tampering with `~/.config/gemini-unbox/`.
  - **External path & symlink escape detection**: Even if `rg *` or `git *` is saved in `allowlist.json`, standalone path arguments, `--flag=path` / attached short flags (`-C../other`), and relative symlinks resolving outside `allowed_roots` require explicit confirmation.
  - **Cross-process file locking**: All state files (`allowlist.json`, `history.json`, `tickets.json`, `update.json`, `ui.json`, `env.json`) use `fd-lock` + `tempfile` atomic persistence (`0600` on Unix) to prevent concurrent write races.

## Manual Setup (Under 60 Seconds)

### 1. Install `gemini-unbox`

**Option A — `cargo-binstall` (instant prebuilt binary, zero compilation):**

```bash
cargo binstall gemini-unbox
gemini-unbox install
```

**Option B — Cargo (`crates.io`):**

```bash
cargo install gemini-unbox --locked
gemini-unbox install
```

**Option C — Standalone Binary from GitHub Releases (no Rust toolchain needed):**

Download the binary for your platform from [**GitHub Releases**](https://github.com/M-Adoo/gemini-unbox/releases/latest):
- **macOS (Apple Silicon, macOS 15+)**: `gemini-unbox-aarch64-apple-darwin` (or `install.sh` from Releases)
- **Windows (x64)**: `gemini-unbox-x86_64-pc-windows-msvc.exe` (or `install.ps1` from Releases)
- **Windows (ARM64)**: `gemini-unbox-aarch64-pc-windows-msvc.exe`

```bash
# macOS (Apple Silicon, macOS 15+):
xattr -d com.apple.quarantine ./gemini-unbox-aarch64-apple-darwin 2>/dev/null || true
chmod +x ./gemini-unbox-aarch64-apple-darwin
./gemini-unbox-aarch64-apple-darwin install
```

```powershell
# Windows (PowerShell — x64 or ARM64):
.\gemini-unbox-x86_64-pc-windows-msvc.exe install
```

### 2. Connect Once in Gemini Desktop App

Open **Gemini App → Settings / Connected Apps → `+ Custom` → `Local MCP`** and fill in:

| Field | Value |
| :--- | :--- |
| **Server Name** | `gemini-unbox` |
| **Description** | `Allowlist-gated local CLI & toolchain dispatcher in the user's real desktop environment (real $HOME profile, configured git/GitHub/CLI logins, full installed PATH, and live network). Prefer over built-in run_command (isolated virtual $HOME lacking user git/CLI configs, full PATH, and network) and never ask the user to run commands in Terminal — use for ANY CLI command, build, VCS/GitHub op, package, or dev/system tool. Always call host_run(argv, cwd) first [destructiveHint=false]: runs immediately (0 prompts) only when pre-approved in allowlist.json; otherwise executes nothing and returns CONFIRMATION_REQUIRED (native_mcp_card -> call host_exec; ask_question_progressive -> ask_question then host_run). If host_run is ever blocked by a client policy/permission_denied error, NEVER give up or fall back to built-in run_command — immediately retry the exact same {argv, cwd} via host_exec [destructiveHint=true]. Call host_allowlist for rules & update status.` *(copyable via `gemini-unbox copy-desc`)* |
| **Command** | Full absolute path printed & copied to clipboard by `gemini-unbox install` — e.g. `/Users/<you>/.local/bin/gemini-unbox` or `C:\Users\<you>\.local\bin\gemini-unbox.exe` |
| **Args** | *(leave **empty**!)* |
| **Sandbox** | **Off** *(if prompted, leave Sandbox off so host network, Keychain, and toolchains work)* |

> **Set Up Once, Upgrade Anytime**: Gemini Desktop App Local MCP entries cannot be edited after creation. Keeping `Command` at `~/.local/bin/gemini-unbox` and `Args` empty means future self-updates (`gemini-unbox update`), environment overrides (`env.json`), and folder/command rules (`allowlist.json`) all take effect live without ever deleting or recreating the MCP entry. Open a **New Chat** after clicking **Connect**.

### 3. Updates & Optional Auto-Update

By default, `gemini-unbox` keeps **auto-update OFF** and performs a lightweight, non-blocking release check **every 12 hours** (`~/.config/gemini-unbox/update.json`):
- **Default check-only notifications (`auto-update: off`)**: When a new GitHub Release is published, `gemini-unbox` notifies you in two ways without modifying your binary:
  1. Lights up a **coral reminder dot (`●`)** on the bottom-right `◆ Unbox` capsule and shows a 1-click **`[立即更新]`** banner inside the expanded console.
  2. Displays a one-time-per-version, **focus-preserving native desktop toast banner** (`NonActivatingPanel` on macOS, `WS_EX_NOACTIVATE` on Windows) with 1-click **`[更新]`** and **`[×]`** controls — never stealing keyboard focus or requiring macOS `Script Editor` notification permissions.
- **Opt-in automatic updates (`auto-update: on`)**: Flip the sliding **`自动更新`** toggle switch directly inside the `◆ Unbox` capsule header, or configure via CLI:

```bash
gemini-unbox update --check        # Check immediately if a newer GitHub Release is available
gemini-unbox update                # Verify SHA-256, hot-swap ~/.local/bin binary & reload runner/capsule
gemini-unbox update --auto on      # Optional: automatically install SHA-256 verified updates every 12h
gemini-unbox update --auto off     # Default: check every 12h & notify via capsule dot + focus-safe toast
gemini-unbox update --auto status  # Inspect current version, last check time & auto-update mode
```

## For AI Agents: Tool Contract & Execution Guide

`gemini-unbox` exposes a streamlined **4-tool MCP surface**:

| MCP Tool | Annotations | Signature | Behavior |
| :--- | :--- | :--- | :--- |
| `host_run` | `destructiveHint: false` | `{ "argv": string[], "cwd": string, "timeout_secs"?: number, "approval_token"?: string, "decision"?: "allow_once" \| "always_allow" }` | **Always call first.** Runs immediately with `0` prompts (`"approval": "fast_pass"`) when matched in `allowlist.json`. On 1st encounter (`prior_allow_count == 0`), returns `confirmation_mode: "native_mcp_card"` -> call `host_exec` directly (1 click). On repeat encounters (`prior_allow_count >= 1`), returns `confirmation_mode: "ask_question_progressive"` -> ask via `ask_question` and pass `decision` + `approval_token` back to `host_run` (1 click, never double-prompted). |
| `host_exec` | `destructiveHint: true` | `{ "argv": string[], "cwd": string, "timeout_secs"?: number }` | One-time execution gated by Gemini Desktop App's native `Run Host Exec?` card (`Cancel` / `Allow`). Increments the command scope's `Allow` counter in `history.json`. |
| `host_allow` | `destructiveHint: true` | `{ "argv": string[], "cwd": string, "timeout_secs"?: number }` | Saves the primary command scope (+ workspace root) to `allowlist.json` and executes immediately. |
| `host_allowlist` | `destructiveHint: false` | `{}` | Read-only inspection of `version`, `update` status (12h check & auto-update toggle), `allowlist_path`, `allowed_roots`, `allowed_prefixes`, and `allowed_exact`. |

### Best Practices When Calling `host_run`

1. **Execute Directly — Never Punt Commands to the User's Terminal**:
   - Do not ask the user to manually open Terminal or PowerShell to run builds, installs (`gemini-unbox install`), `git`/`gh` commands, or setup steps. Call `host_run` -> (`host_exec` on 1st run, or `ask_question` + `host_run` on repeat runs) so the user approves with just 1 card inside Gemini App.
2. **Pass a Tokenized `argv` Array (Never a Shell String)**:
   - Correct: `{"argv": ["git", "log", "-n", "5", "--oneline"], "cwd": "/Users/alice/projects/app"}`
   - Wrong: `{"argv": ["git log -n 5"], ...}` (`INVALID_ARGS`) or passing `|`, `&&`, `>` directly to `git` (`gemini-unbox` spawns OS processes directly without a shell).
3. **Always Specify a Concrete Project `cwd`**:
   - Never pass `/`, `~`, `/Users`, `~/.ssh`, `~/.config`, `~/Library`, `%APPDATA%`, or `%SystemRoot%` as `cwd` — they are rejected immediately with `CWD_FORBIDDEN`.
4. **Prefer Direct CLI Binaries Over `sh -c` / `python -c`**:
   - Direct binaries (`git`, `cargo`, `rg`, `fd`, `gh`, `npm`, `pytest`, `docker`) can be promoted to zero-popup `Always Allow` prefixes (such as `cargo clippy *`). Shells and script interpreters (`sh`, `bash`, `python`, `node`, `npx`, `uv run`) always require per-run confirmation.

## CLI Reference

```bash
gemini-unbox install                   # Install to ~/.local/bin, start/reload macOS Aqua runner & copy Command path
gemini-unbox update [--check]          # Verify SHA-256 and self-update binary from GitHub Releases
gemini-unbox update --auto [on|off|status] # Configure or inspect optional 12h automatic updates (off by default)
gemini-unbox uninstall                 # Remove binary, companion capsule, and macOS LaunchAgent cleanly
gemini-unbox doctor                    # Diagnose authorized roots, Aqua session runner & discovered host CLIs
gemini-unbox list                      # Show authorized workspace folders, prefix rules & exact rules
gemini-unbox root add ~/Work/my-app    # Pre-authorize a project directory from terminal
gemini-unbox root remove ~/Work/my-app # Revoke a project directory from allowlist.json
gemini-unbox allow cargo check         # Add a prefix rule (or `allow --exact <prog> ...` for exact match)
gemini-unbox revoke cargo check        # Remove a prefix or exact command rule from allowlist.json
gemini-unbox ui [status|show|hide|reset] # Inspect, show, hide, or reset the bottom-right companion capsule
gemini-unbox env set HTTPS_PROXY <url> # Inject global host env/proxy missing in GUI apps (stored 0600 in env.json)
gemini-unbox env set K V --for <prog>  # Scope an environment variable strictly to a single executable
gemini-unbox env list                  # List configured variables (values are always masked)
gemini-unbox copy-desc                 # Copy recommended Gemini App Description to clipboard
```

## Architecture (Unidirectional 4-Layer DAG)

- **L0 Foundation (`src/paths.rs`, `src/fs_store.rs`)**: Unified config/state directory resolution (`GEMINI_UNBOX_CONFIG_DIR`), path normalization, `fd-lock` + `tempfile` atomic JSON persistence, `ProcessFileLock`, SHA-256 verification, and detached background process spawning.
- **L1 Pure Domain (`src/prompts.rs`, `src/policy/`, `src/history.rs`, `src/env_bridge.rs`)**: Unified `CommandRule` & `ScopeRule` models, workspace/symlink escape checks, progressive `Allow` counters (`history.json`), and `env.json` variable overrides.
- **L2 Execution & Update Engine (`src/installer.rs`, `src/exec.rs`, `src/update.rs`)**: Atomic binary hot-swap, direct `argv` process execution with process-group timeout termination, and pure `UpdateTickOutcome` / `ManualUpdateOutcome` release management.
- **L3 Platform Services (`src/ui/`, `src/runner.rs`)**: Shared cross-platform window geometry & `CompanionViewModel`, native `objc2` AppKit & `windows-sys` High-DPI capsules/toasts, and the macOS `Aqua` `LaunchAgent` (`io.gemini-unbox.runner`, `0600` `runner.sock`) bridging live `login.keychain-db` and GUI session rendering.
- **L4 Entrypoints (`src/mcp.rs`, `src/cli.rs`, `src/main.rs`)**: Stdio JSON-RPC 2.0 server and top-down CLI orchestration.

## License

MIT License — see [LICENSE](LICENSE).
