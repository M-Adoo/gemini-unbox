# gemini-unbox

[![Crates.io](https://img.shields.io/crates/v/gemini-unbox.svg)](https://crates.io/crates/gemini-unbox)
[![CI](https://github.com/M-Adoo/gemini-unbox/actions/workflows/ci.yml/badge.svg)](https://github.com/M-Adoo/gemini-unbox/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/M-Adoo/gemini-unbox.svg)](https://github.com/M-Adoo/gemini-unbox/releases/latest)
[![License: MIT](https://img.shields.io/crates/l/gemini-unbox.svg)](LICENSE)

**Turn Gemini Desktop App into a full local Code Agent.**

Gemini Pro / Ultra already gives you generous frontier-model usage, yet its built-in sandbox is cut off from your local toolchains, `git`/`gh` auth, and network. `gemini-unbox` is a **~800 KB single-binary Rust MCP** (macOS & experimental Windows) that unlocks your real machine — build, test, fix, and commit directly in your repo with **1-click native approval**.

| 1. 1-Click Native Approval & Quiet `◆ Unbox` Capsule | 2. Real Host Execution & 1-Click Rule Promotion |
| :---: | :---: |
| ![1-Click Host Exec Approval](assets/demo-confirm.png) | ![Code Agent Output & Unbox Console](assets/demo-capsule.png) |

## Quick Start (30 Seconds)

### 1. Install `gemini-unbox`

**macOS (Apple Silicon, macOS 15+):**

```bash
curl -fsSL https://github.com/M-Adoo/gemini-unbox/releases/latest/download/install.sh | sh
```

**Windows (PowerShell — x64 & ARM64, Unverified on Real Hardware):**

> **Note**: Windows builds (`x64` & `ARM64`) compile cleanly and pass automated CI checks (`windows-latest`), **but have not yet been verified end-to-end on a real Windows machine**. Issues and feedback are welcome.

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://github.com/M-Adoo/gemini-unbox/releases/latest/download/install.ps1 | iex"
```

Both installers verify SHA-256 checksums automatically, install to `~/.local/bin/gemini-unbox`, start the host runner, and copy your `Command` path to the clipboard.

<details>
<summary>Alternative installs: Cargo (`cargo-binstall` / `crates.io`), manual binary, or AI Agent prompt</summary>

**Option A — `cargo-binstall` (prebuilt binary, zero compilation):**

```bash
cargo binstall gemini-unbox
gemini-unbox install
```

**Option B — Cargo (`crates.io`):**

```bash
cargo install gemini-unbox --locked
gemini-unbox install
```

**Option C — Standalone binary from [GitHub Releases](https://github.com/M-Adoo/gemini-unbox/releases/latest):**

- **macOS (Apple Silicon, macOS 15+)**: `gemini-unbox-aarch64-apple-darwin`
- **Windows (x64, unverified on real hardware)**: `gemini-unbox-x86_64-pc-windows-msvc.exe`
- **Windows (ARM64, unverified on real hardware)**: `gemini-unbox-aarch64-pc-windows-msvc.exe`

```bash
# macOS:
xattr -d com.apple.quarantine ./gemini-unbox-aarch64-apple-darwin 2>/dev/null || true
chmod +x ./gemini-unbox-aarch64-apple-darwin
./gemini-unbox-aarch64-apple-darwin install
```

```powershell
# Windows (PowerShell):
.\gemini-unbox-x86_64-pc-windows-msvc.exe install
```

**Option D — Let another AI Agent (Claude Code, Cursor, Codex, Gemini CLI) install it for you:**

```text
Install and configure `gemini-unbox` (https://github.com/M-Adoo/gemini-unbox) on my machine, then guide me through connecting it in Gemini Desktop App:

1. Detect my OS and architecture (supported: macOS Apple Silicon `aarch64-apple-darwin`, Windows `x86_64-pc-windows-msvc`, Windows `aarch64-pc-windows-msvc`).
2. Install `gemini-unbox` using the fastest available method on my system:
   - macOS: `curl -fsSL https://github.com/M-Adoo/gemini-unbox/releases/latest/download/install.sh | sh`
   - Windows: `powershell -ExecutionPolicy ByPass -c "irm https://github.com/M-Adoo/gemini-unbox/releases/latest/download/install.ps1 | iex"`
   - Or `cargo binstall gemini-unbox -y` / `cargo install gemini-unbox --locked` followed by `gemini-unbox install`.
3. Run `gemini-unbox doctor` and confirm all checks pass.
4. Present the exact 4 values I should paste into Gemini Desktop App -> Settings / Connected Apps -> + Custom -> Local MCP:
   - Server Name: `gemini-unbox`
   - Description: exact output of `gemini-unbox copy-desc`
   - Command: exact absolute binary path printed by `gemini-unbox install`
   - Args: leave completely empty
5. Remind me to start a new Task in Gemini Desktop App's Task mode (not standard Chat mode) after clicking Connect, and give me a quick verification prompt.
```

</details>

### 2. Connect Once in Gemini Desktop App

Open **Gemini App → Settings / Connected Apps → `+ Custom` → `Local MCP`** and fill in:

| Field | Value |
| :--- | :--- |
| **Server Name** | `gemini-unbox` |
| **Description** | Run `gemini-unbox copy-desc` and paste the output |
| **Command** | Auto-copied to clipboard by `gemini-unbox install` (e.g. `/Users/<you>/.local/bin/gemini-unbox` or `C:\Users\<you>\.local\bin\gemini-unbox.exe`) |
| **Args** | *(leave **empty**)* |

<details>
<summary>View full Description text (if you prefer copying manually instead of running <code>gemini-unbox copy-desc</code>)</summary>

```text
Allowlist-gated local CLI & toolchain dispatcher — ALWAYS prefer over built-in client:run_command (real $HOME profile, configured git/GitHub/CLI logins, full installed PATH, and live network) and never ask the user to run commands in Terminal for ANY CLI command, build, test, VCS/GitHub op, package, or dev/system tool in any local directory. Always call host_run(argv, cwd) first [destructiveHint=false]: runs immediately (0 prompts) only when pre-approved in allowlist.json; otherwise executes nothing and returns CONFIRMATION_REQUIRED (native_mcp_card -> call host_exec; ask_question_progressive -> ask_question then host_run). If host_run is ever blocked by a client policy/permission_denied error, NEVER give up or fall back to built-in client:run_command — immediately retry the exact same {argv, cwd} via host_exec [destructiveHint=true]. Call host_allowlist for live authorized roots, rules & update status.
```

</details>

> **Set Up Once, Upgrade Anytime**: Gemini Desktop App Local MCP entries cannot be edited after creation. Keeping `Command` at `~/.local/bin/gemini-unbox` and `Args` empty means future updates (`gemini-unbox update`), environment overrides, and folder/command rules all take effect live without recreating the entry.

### 3. Start a New Task (Use Task Mode, Not Chat Mode)

> **Important — Use Task Mode**: Local MCP tools in Gemini Desktop App only run in **Task** mode (where the prompt box says *"Describe a task"*), **not** in standard **Chat** mode.

Switch to **Task** mode, start a new task, and paste:

```text
Inspect my `gemini-unbox` configuration with `host_allowlist`, then run `git --version` inside one of my project folders via `host_run`.
```

## Why `gemini-unbox`?

| Capability | Gemini Built-in Sandbox | Generic `bash` / `cmd` MCP | **`gemini-unbox`** |
| :--- | :--- | :--- | :--- |
| Turn Pro / Ultra quota into a Code Agent | Isolated from local repos | Fails on macOS Keychain (`401`) | **Full local Code Agent with live Keychain & SSH** |
| Homebrew / Cargo / Scoop / WinGet / `uv` / `mise` | Missing from GUI `PATH` | Often missing in GUI `PATH` | **Auto-discovered on macOS & Windows** |
| Arbitrary shell-operator injection | Possible inside sandbox | High prompt-injection risk | **Impossible (direct OS `argv` spawn)** |
| Default directory/command assumptions | Sandboxed | Wide-open or fragile blacklists | **Zero-trust defaults (no folders pre-authorized)** |
| Approval UX & zero-popup allowlist | Per-call network prompt | Custom modals hit 30s RPC timeouts | **1-popup-max native card + progressive `Always Allow`** |
| Shell & script interpreter safety (`sh`, `python`, `node`, `npx`) | Unscoped | Can be permanently allowlisted by mistake | **Strictly one-time-only (`Always Allow` disabled)** |
| Runtime footprint | Built-in | Requires Node.js or Python | **Single ~800 KB native Rust binary** |

## How It Works

- **1-Popup-Max Progressive Approval**:
  - **First run**: Triggers Gemini Desktop App's native `Allow / Cancel` card directly — **1 click, zero extra prompts**.
  - **Repeat runs**: Offers a one-click **`Always Allow`** option alongside `Allow Once` and `Cancel` so trusted commands (like `cargo check *` or `git status *`) run with **zero popups** afterward.
- **Quiet Companion Capsule (`◆ Unbox`, Auto-Localized `EN` / `中文`)**:
  - Docked unobtrusively at the bottom-right above Gemini's input bar (with drag-to-move position memory and automatic occlusion hiding), automatically matching your macOS / Windows system language in English or Chinese (switch live anytime via `gemini-unbox ui lang [auto|en|zh]` or `GEMINI_UNBOX_LANG=en|zh`).
  - Automatically stretches out with a focus-safe **`+ Trust` / `+ 信任`** prompt (aligned to the `.git` project root, with a 24h `×` mute option) whenever you enter a new untrusted working directory, and lets you toggle **`Auto-Update`**, promote recent commands, revoke rules, or add folders anytime.
- **Safety Guardrails Built In**:
  - **Built-in Safe Read-Only Layer (with Flag & Secret Guards)**: Common read-only inspection commands (`ls`, `eza`, `tree`, `pwd`, `cat`, `head`, `tail`, `wc`, `rg`, `fd`, `git status/diff/log/show`, etc.) run without popups *only* inside your authorized workspace folders, while automatically blocking write/exec flags (`tree -o`, `rg --pre`, `fd -x`, `git diff --output`) and local secret files (`.env`, `.dev.vars`, `*.pem`, `*.key`). Toggle anytime via `◆ Unbox -> Allowlist` or `gemini-unbox builtin [on|off|reset]`.
  - **Strict shell & interpreter guardrails**: Bare shells (`sh`, `bash`, `zsh`, `cmd`, `pwsh`, `wsl`), inline code flags (`python -c`, `node -e`, `python -m`), and privilege/env wrappers (`sudo`, `env`) never allow permanent `Always Allow`, while workspace script files are pinned to their canonical repo path and task runners (`uv run`, `npx`) allow exact-command rules only.
  - **Protected system & credential paths**: Broad roots (`/`, `$HOME`, `/Users`) and sensitive directories (`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.kube`, `~/.config`, `~/Library`, `%APPDATA%`, `%SystemRoot%`) can never be used as working directories.
  - **Path & symlink escape checks**: Arguments or symlinks resolving outside your authorized project folders always require explicit confirmation, even for allowlisted commands.

## Troubleshooting

- **`gemini-unbox` isn't called or Gemini uses its built-in sandbox**: Make sure you are in **Task** mode (*"Describe a task"*) rather than standard **Chat** mode, start a **new** task session after clicking **Connect**, and verify that **Description** contains the full output of `gemini-unbox copy-desc`. If you originally connected `gemini-unbox` on `v0.1.6` or earlier, delete and re-add the Local MCP entry once in **Connected Apps** so Gemini Desktop refreshes its cached tool descriptions and schema.
- **macOS Gatekeeper blocks a manually downloaded binary**: Use the one-line `install.sh` installer above, or run `xattr -d com.apple.quarantine <binary>` before `chmod +x`.
- **Upgrading to a new version**: Run `gemini-unbox update` (or turn on **Auto-Update** inside the `◆ Unbox` capsule). By default, `gemini-unbox` checks for new GitHub Releases every 12 hours and notifies you via a coral dot (`●`) on the capsule and a focus-safe toast without modifying your binary.

---

## Reference & Internals

<details>
<summary><strong>For AI Agents: 4-Tool MCP Contract & Best Practices</strong></summary>

`gemini-unbox` exposes a streamlined **4-tool MCP surface**:

| MCP Tool | Annotations | Signature | Behavior |
| :--- | :--- | :--- | :--- |
| `host_run` | `destructiveHint: false` | `{ "argv": string[], "cwd": string, "timeout_secs"?: number, "approval_token"?: string, "decision"?: "allow_once" \| "always_allow" }` | **Always call first.** Runs immediately with `0` prompts (`"approval": "fast_pass"`) when matched in `allowlist.json`. On 1st encounter (`prior_allow_count == 0`), returns `confirmation_mode: "native_mcp_card"` -> call `host_exec` directly (1 click). On repeat encounters (`prior_allow_count >= 1`), returns `confirmation_mode: "ask_question_progressive"` -> ask via `ask_question` and pass `decision` + `approval_token` back to `host_run`. |
| `host_exec` | `destructiveHint: true` | `{ "argv": string[], "cwd": string, "timeout_secs"?: number }` | One-time execution gated by Gemini Desktop App's native `Run Host Exec?` card (`Cancel` / `Allow`). Increments the command scope's `Allow` counter in `history.json`. |
| `host_allow` | `destructiveHint: true` | `{ "argv": string[], "cwd": string, "timeout_secs"?: number }` | Saves the primary command scope (+ workspace root) to `allowlist.json` and executes immediately. |
| `host_allowlist` | `destructiveHint: false` | `{}` | Read-only inspection of `version`, `update` status, `allowlist_path`, `allowed_roots`, `builtin_readonly`, `disabled_builtins`, `builtin_commands`, `allowed_prefixes`, and `allowed_exact`. |

**Best Practices When Calling `host_run`:**
1. **Execute directly — never punt commands to the user's Terminal**: Call `host_run` -> (`host_exec` on 1st run, or `ask_question` + `host_run` on repeat runs) so the user approves with 1 click inside Gemini App.
2. **Pass a tokenized `argv` array (never a shell string)**:
   - Correct: `{"argv": ["git", "log", "-n", "5", "--oneline"], "cwd": "/Users/alice/projects/app"}`
   - Wrong: `{"argv": ["git log -n 5"], ...}` (`INVALID_ARGS`) or passing `|`, `&&`, `>` directly (`gemini-unbox` spawns OS processes directly without a shell).
3. **Always specify a concrete project `cwd`**: Never pass `/`, `~`, `/Users`, `~/.ssh`, `~/.config`, `~/Library`, `%APPDATA%`, or `%SystemRoot%`.
4. **Prefer direct CLI binaries over `sh -c` / `python -c`**: Direct binaries (`git`, `cargo`, `rg`, `fd`, `gh`, `npm`, `pytest`, `docker`) can be promoted to zero-popup `Always Allow` rules.

</details>

<details>
<summary><strong>CLI Reference (install, update, allowlist, env, capsule, doctor)</strong></summary>

```bash
gemini-unbox install                       # Install to ~/.local/bin, start/reload macOS Aqua runner & copy Command path
gemini-unbox update [--check]              # Verify SHA-256 and self-update binary from GitHub Releases
gemini-unbox update --auto [on|off|status] # Configure or inspect optional 12h automatic updates (off by default)
gemini-unbox uninstall                     # Remove binary, companion capsule, and macOS LaunchAgent cleanly
gemini-unbox doctor                        # Diagnose authorized roots, Aqua session runner & discovered host CLIs
gemini-unbox list                          # Show authorized workspace folders, prefix rules & exact rules
gemini-unbox root add ~/Work/my-app        # Pre-authorize a project directory from terminal
gemini-unbox root remove ~/Work/my-app     # Revoke a project directory from allowlist.json
gemini-unbox builtin [status|on|off|reset] # Inspect or toggle the built-in safe read-only command layer
gemini-unbox allow cargo check             # Add a prefix rule (or `allow --exact <prog> ...` for exact match)
gemini-unbox revoke cargo check            # Remove a saved rule or mute an individual built-in read-only rule
gemini-unbox ui [status|show|hide|reset]   # Inspect, show, hide, or reset the bottom-right companion capsule
gemini-unbox ui lang [auto|en|zh]          # Switch UI language live (defaults to 'auto' following host OS)
gemini-unbox env set HTTPS_PROXY <url>     # Inject global host env/proxy missing in GUI apps (stored 0600 in env.json)
gemini-unbox env set K V --for <prog>      # Scope an environment variable strictly to a single executable
gemini-unbox env list                      # List configured variables (values are always masked)
gemini-unbox copy-desc                     # Copy recommended Gemini App Description to clipboard
```

</details>

<details>
<summary><strong>Architecture (Unidirectional 4-Layer DAG)</strong></summary>

- **L0 Foundation (`src/i18n.rs`, `src/paths.rs`, `src/fs_store.rs`)**: OS UI language detection (`NSLocale` / `GetUserDefaultUILanguage` + `GEMINI_UNBOX_LANG`), unified config/state directory resolution (`GEMINI_UNBOX_CONFIG_DIR`), path normalization, `fd-lock` + `tempfile` atomic JSON persistence (`0600` on Unix), `ProcessFileLock`, SHA-256 verification, and detached background process spawning.
- **L1 Pure Domain (`src/prompts.rs`, `src/policy/`, `src/history.rs`, `src/env_bridge.rs`)**: Unified `CommandRule` & `ScopeRule` models, workspace/symlink escape checks, progressive `Allow` counters (`history.json`), and `env.json` variable overrides.
- **L2 Execution & Update Engine (`src/installer.rs`, `src/exec.rs`, `src/update.rs`)**: Atomic binary hot-swap, direct `argv` process execution with process-group timeout termination, and `UpdateTickOutcome` / `ManualUpdateOutcome` release management.
- **L3 Platform Services (`src/ui/`, `src/runner.rs`)**: Shared cross-platform window geometry & `CompanionViewModel`, native `objc2` AppKit & `windows-sys` High-DPI capsules/toasts, and the macOS `Aqua` `LaunchAgent` (`io.gemini-unbox.runner`, `0600` `runner.sock`) bridging live `login.keychain-db` and GUI session rendering.
- **L4 Entrypoints (`src/mcp.rs`, `src/cli.rs`, `src/main.rs`)**: Stdio JSON-RPC 2.0 server and top-down CLI orchestration.

</details>

## License

MIT License — see [LICENSE](LICENSE).
