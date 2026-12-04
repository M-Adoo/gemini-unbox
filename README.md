# gemini-unbox

[![Crates.io](https://img.shields.io/crates/v/gemini-unbox.svg)](https://crates.io/crates/gemini-unbox)
[![CI](https://github.com/M-Adoo/gemini-unbox/actions/workflows/ci.yml/badge.svg)](https://github.com/M-Adoo/gemini-unbox/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/M-Adoo/gemini-unbox.svg)](https://github.com/M-Adoo/gemini-unbox/releases/latest)
[![License: MIT](https://img.shields.io/crates/l/gemini-unbox.svg)](LICENSE)

**Unbox Gemini Desktop App on macOS & Windows — turn your generous Gemini Pro / Ultra quota into a real local coding & ops agent.**

Gemini Desktop App gives you massive frontier-model usage, but its built-in shell runs trapped inside an isolated sandbox (virtual `$HOME`, blocked network, broken SSH / `gh` Keychain auth, and missing Homebrew / Cargo / Scoop / `mise` / `uv` toolchains). Meanwhile, generic `bash` / `cmd` MCP wrappers require Node.js or Python, expose wide-open shell injection surfaces, and fail on macOS Keychain (`401` / `errSecInteractionNotAllowed`).

`gemini-unbox` is a **zero-dependency, ~570 KB single-binary Rust MCP server** built specifically for **Gemini Desktop App** on **macOS Apple Silicon (macOS 15+)** and **Windows (x64 & ARM64)**. It bridges Gemini to your real host toolchains, credentials, and network — governed by a **zero-assumption policy** and a **Gemini-anchored native approval bar (`Allow Once` / `Always Allow` / `Cancel`)**.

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
Inspect my `gemini-unbox` configuration with `host_allowlist`, then run `git --version` inside one of my project folders via `host_run` so I can test the bottom approval bar with `Allow Once`.
```

## Why `gemini-unbox`?

| Capability | Gemini Built-in Sandbox | Generic `bash` / `cmd` MCP | **`gemini-unbox`** |
| :--- | :--- | :--- | :--- |
| Real `$HOME` / `USERPROFILE`, SSH & `gh` auth | Isolated sandbox | Fails on macOS Keychain (`401`) | **Live `Aqua` GUI session runner (real-time Keychain & SSH)** |
| Homebrew / Cargo / Scoop / WinGet / `uv` / `mise` | Missing from GUI `PATH` | Often missing in GUI `PATH` | **Auto-discovered on macOS & Windows** |
| Arbitrary shell-operator injection | Possible inside sandbox | High prompt-injection risk | **Impossible (direct OS `argv` spawn)** |
| Default directory/command assumptions | Sandboxed | Wide-open or arbitrary blacklists | **Zero assumptions (`allowed_roots = []`, `allowed_prefixes = []`)** |
| Shell & script interpreter safety (`sh`, `python`, `node`, `npx`) | Unscoped | Can be permanently allowlisted by mistake | **Strictly one-time-only (`Always Allow` hidden automatically)** |
| Native approval UX | Per-call network prompt | Binary `Allow` / `Deny` or global modal over all apps | **Gemini-anchored, multi-monitor safe, non-expiring HUD bar (`Allow Once` primary default)** |
| Runtime footprint | Built-in | Node.js (`npx`) or Python (`uvx`) | **0 dependencies (~570 KB native binary)** |

### Signature UX & Security Highlights

- **Anchored to Gemini, Respectful of Your Workspace**: On macOS, the compact 2-row approval bar locks onto Gemini Desktop App's own window and monitor (never jumping to a secondary display when you click another screen), automatically hides whenever another window covers Gemini, never expires while waiting for you, and triggers only on physical `mouseUp` release — just like native macOS controls.
- **Safe-by-Default Muscle Memory**: **`Allow Once`** is the highlighted primary blue button on the far right (`Return` key default). When you *do* want zero-popup speed for trusted workflows (like `cargo check *` or `git status *`), pick a scope in the compact `Scope` dropdown and click **`Always Allow`**.
- **Structural Guardrails, Not Guesswork**:
  - **One-time-only scripts & shells**: Invocations starting with shells (`sh`, `bash`, `zsh`, `cmd`, `pwsh`, `wsl`), script interpreters (`python`, `node`, `deno`, `bun`, `ruby`, `perl`, `php`, `osascript`), dynamic runners (`npx`, `uvx`, `uv run`, `pnpm dlx`, `env`, `sudo`), or local script files (`./*`, `*.sh`, `*.py`, `*.js`) automatically hide `Scope` and `Always Allow`.
  - **Protected credential & OS paths**: Broad roots (`/`, `$HOME`, `/Users`) and sensitive directories (`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.kube`, `~/.config`, `~/Library`, `%APPDATA%`, `%SystemRoot%`) are hard-blocked as workspaces (`CWD_FORBIDDEN`), preventing any tool call from tampering with `~/.config/gemini-unbox/allowlist.json`.
  - **External path escape detection**: Even if `rg *` or `cp *` is saved in `allowlist.json`, passing an argument outside your authorized workspace roots (such as `../other-repo` or `~/.ssh`) immediately pauses and highlights `EXT (...)` on the approval bar.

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

Download the binary for your platform from [**GitHub Releases**](https://github.com/M-Adoo/gemini-unbox):
- **macOS (Apple Silicon, macOS 15+)**: `gemini-unbox-aarch64-apple-darwin`
- **Windows (x64)**: `gemini-unbox-x86_64-pc-windows-msvc.exe`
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
| **Description** | `Run any CLI command, dev/system tool, or network task on the real host (full PATH & credentials) instead of the built-in sandbox. Entry point: host_run(argv, cwd) [destructiveHint=false].` *(copyable via `gemini-unbox copy-desc`)* |
| **Command** | Full absolute path printed & copied to clipboard by `gemini-unbox install` — e.g. `/Users/<you>/.local/bin/gemini-unbox` or `C:\Users\<you>\.local\bin\gemini-unbox.exe` |
| **Args** | *(leave **empty**!)* |
| **Sandbox** | **Off** *(if prompted, leave Sandbox off so host network, Keychain, and toolchains work)* |

> **Set Up Once, Upgrade Anytime**: Gemini Desktop App Local MCP entries cannot be edited after creation. Keeping `Command` at `~/.local/bin/gemini-unbox` and `Args` empty means future self-updates (`gemini-unbox update`), environment overrides (`env.json`), and folder/command rules (`allowlist.json`) all take effect live without ever deleting or recreating the MCP entry. Open a **New Chat** after clicking **Connect**.

### 3. Upgrade Anytime

```bash
gemini-unbox update --check   # Check if a newer GitHub Release is available
gemini-unbox update           # Verify SHA-256, hot-swap ~/.local/bin binary & reload macOS Aqua runner
```

## For AI Agents: Tool Contract & Execution Guide

`gemini-unbox` intentionally exposes a **minimal 2-tool MCP surface** so LLM agents spend zero context tokens guessing between overlapping wrappers:

| MCP Tool | Signature | Behavior |
| :--- | :--- | :--- |
| `host_run` | `{ "argv": string[], "cwd": string, "timeout_secs"?: number }` | Executes `argv` directly on the real host (`1–300s` timeout, default `60s`). Runs immediately with `0` popups (`"approval": "fast_pass"`) when `cwd` and `argv` match `allowlist.json`; otherwise opens the native approval bar and returns `exit_code`, `stdout`, and `stderr` in one step. |
| `host_allowlist` | `{}` | Read-only inspection of `allowlist_path`, `allowed_roots`, `allowed_prefixes`, and `allowed_exact`. |

### Best Practices When Calling `host_run`

1. **Pass a Tokenized `argv` Array (Never a Shell String)**:
   - Correct: `{"argv": ["git", "log", "-n", "5", "--oneline"], "cwd": "/Users/alice/projects/app"}`
   - Wrong: `{"argv": ["git log -n 5"], ...}` (`INVALID_ARGS`) or passing `|`, `&&`, `>` directly to `git` (`gemini-unbox` spawns OS processes directly without a shell).
2. **Always Specify a Concrete Project `cwd`**:
   - Never pass `/`, `~`, `/Users`, `~/.ssh`, `~/.config`, `~/Library`, `%APPDATA%`, or `%SystemRoot%` as `cwd` — they are rejected immediately with `CWD_FORBIDDEN`.
3. **Prefer Direct CLI Binaries Over `sh -c` / `python -c`**:
   - Direct binaries (`git`, `cargo`, `rg`, `fd`, `gh`, `npm`, `pytest`, `docker`) let the user grant scoped `Always Allow` prefixes (such as `cargo test *`). Shells and script interpreters (`sh`, `bash`, `python`, `node`, `npx`, `uv run`) are restricted to one-time `Allow Once` approval on every run.
4. **Avoid Parallel Unapproved Bursts**:
   - When running a command not yet in `allowlist.json`, issue one `host_run` call and wait for user confirmation rather than firing many distinct unapproved commands simultaneously (`in_flight_approvals` automatically coalesces identical retries onto the open persistent approval window).

## CLI Reference

```bash
gemini-unbox install                   # Install to ~/.local/bin, start/reload macOS Aqua runner & copy Command path
gemini-unbox update [--check]          # Verify SHA-256 and self-update binary from GitHub Releases
gemini-unbox uninstall                 # Remove binary and macOS LaunchAgent cleanly
gemini-unbox doctor                    # Diagnose authorized roots, Aqua session runner & discovered host CLIs
gemini-unbox list                      # Show authorized workspace folders, prefix rules & exact rules
gemini-unbox root add ~/Work/my-app    # Pre-authorize a project directory from terminal
gemini-unbox root remove ~/Work/my-app # Revoke a project directory from allowlist.json
gemini-unbox allow cargo check         # Add a prefix rule (or `allow --exact <prog> ...` for exact match)
gemini-unbox revoke cargo check        # Remove a prefix or exact command rule from allowlist.json
gemini-unbox ui status                 # Inspect saved approval bar coordinates
gemini-unbox ui reset                  # Snap approval bar back to default bottom-center above Gemini's input box
gemini-unbox env set HTTPS_PROXY <url> # Inject global host env/proxy missing in GUI apps (stored 0600 in env.json)
gemini-unbox env set K V --for <prog>  # Scope an environment variable strictly to a single executable
gemini-unbox env list                  # List configured variables (values are always masked)
gemini-unbox copy-desc                 # Copy recommended Gemini App Description to clipboard
```

### Real-Time macOS `Aqua` Session Architecture

Desktop AI apps on macOS launch Local MCP stdio processes inside a restricted `Background` launchd session where `login.keychain-db` is locked and desktop window servers are isolated. `gemini-unbox install` registers a lightweight `KeepAlive` per-user `LaunchAgent` (`io.gemini-unbox.runner`, `LimitLoadToSessionType = Aqua`) bound to a `0600` Unix Domain Socket (`~/.config/gemini-unbox/runner.sock`), giving approved commands live Keychain/SSH access and rendering the native AppKit approval bar directly on Gemini's window.

## License

MIT License — see [LICENSE](LICENSE).
