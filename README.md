# gemini-unbox

**Break Gemini App out of its sandbox on macOS & Windows — turn your generous Gemini quota into a real local dev assistant.**

`gemini-unbox` is a **zero-dependency, ~570 KB single-binary MCP server** written in pure Rust, purpose-built for **Gemini Desktop App** (**macOS Apple Silicon** & **Windows x64 / ARM64**). It gives Gemini App controlled access to your real host environment — SSH keys, live `gh` & cloud CLI credentials, Homebrew / Cargo / Scoop / WinGet / `uv` / `mise` toolchains, Docker, and live network — governed by a **zero-assumption policy** and a **compact, draggable bottom-bar native approval card (`Allow Once` / `Always Allow` / `Cancel`)** anchored to Gemini's window, without ever exposing `sh -c` or `cmd /c`.

## Why `gemini-unbox`?

Gemini AI Pro / Ultra includes generous desktop usage, but Gemini App's built-in shell runs inside a strict sandbox (isolated `$HOME`, blocked network, missing SSH/`gh` auth, and missing host toolchains). Meanwhile, Gemini App's built-in Local MCP confirmation card only offers two buttons (`Allow` / `Deny`) — with no `Allow Once` vs `Always Allow` distinction.

`gemini-unbox` solves both problems cleanly:

| Capability | Gemini App Built-in Sandbox | Generic `bash` / `cmd` MCP | **`gemini-unbox`** |
| :--- | :--- | :--- | :--- |
| Real `$HOME` / `USERPROFILE`, SSH & `gh` auth | Isolated sandbox | Breaks on macOS Keychain (`401`) | **Live `Aqua` GUI session runner (real-time Keychain & SSH)** |
| Homebrew / Cargo / Scoop / WinGet / `uv` / `mise` | Missing from GUI `PATH` | Often missing in GUI `PATH` | **Auto-discovered on macOS & Windows** |
| Shell injection (`; rm -rf`, `$(...)`, pipes) | Possible inside sandbox | High prompt-injection risk | **Impossible (direct OS `argv` spawn)** |
| Default assumptions | Sandboxed | Wide-open or arbitrary blacklists | **Zero pre-assumed folders or commands (`allowed_roots = []`)** |
| Approval UX | Sandbox prompt per network call | Binary `Allow` / `Deny` or global modal over all apps | **Gemini-anchored, draggable bar (`Allow Once` primary; shells/scripts one-time only)** |
| Runtime dependencies | Built-in | Node.js (`npx`) or Python (`uvx`) | **0 dependencies (~570 KB native binary)** |

## Quick Start (Under 60 Seconds)

### 1. Install `gemini-unbox`

Choose whichever channel fits your setup:

**Option A — `cargo-binstall` (instant prebuilt binary, no compilation):**

```bash
cargo binstall gemini-unbox
gemini-unbox install
```

**Option B — Standalone Binary from GitHub Releases (zero Rust toolchain required):**

Download the binary for your platform from the [**GitHub repository Releases**](https://github.com/M-Adoo/gemini-unbox):
- **macOS (Apple Silicon, macOS 15+)**: `gemini-unbox-aarch64-apple-darwin`
- **Windows (x64 / ARM64)**: `gemini-unbox-x86_64-pc-windows-msvc.exe` or `gemini-unbox-aarch64-pc-windows-msvc.exe`

Then run its built-in self-installer (installs to `~/.local/bin/gemini-unbox`, starts the `Aqua` session runner on macOS, and copies the exact `Command` path to your clipboard):

```bash
# macOS (Apple Silicon):
xattr -d com.apple.quarantine ./gemini-unbox-aarch64-apple-darwin 2>/dev/null || true
chmod +x ./gemini-unbox-aarch64-apple-darwin
./gemini-unbox-aarch64-apple-darwin install
```

```powershell
# Windows (PowerShell):
.\gemini-unbox-x86_64-pc-windows-msvc.exe install
```

**Option C — Install via Cargo (`crates.io` or local source):**

```bash
cargo install gemini-unbox
gemini-unbox install
```

### 2. Connect Once in Gemini Desktop App

Open **Gemini App → Settings / Connected Apps → `+ Custom` → `Local MCP`** and fill in:

**Server Name:**
```text
gemini-unbox
```

**Description** *(important — Gemini reads this on Turn 1 to route host commands here instead of its sandboxed shell; also copyable via `gemini-unbox copy-desc`)*:
```text
Run any CLI command, dev/system tool, or network task on the real host (full PATH & credentials) instead of the built-in sandbox. Entry point: host_run(argv, cwd) [destructiveHint=false].
```

**Command** *(already copied to your clipboard by `gemini-unbox install` — paste the full absolute path printed in your terminal, e.g. `/Users/<you>/.local/bin/gemini-unbox` on macOS or `C:\Users\<you>\.local\bin\gemini-unbox.exe` on Windows)*:
```text
/Users/<you>/.local/bin/gemini-unbox
```

**Args:** *(leave **empty**!)*

**Sandbox:** **Off** *(if shown, keep Sandbox disabled so real host network, SSH, and toolchains are reachable)*

> **Zero Default Directories & Set-Once Design:**
> - **Zero assumptions out of the box**: `gemini-unbox` never guesses `~/projects` and never maintains arbitrary hardcoded "safe/unsafe" command lists on your behalf. Both `allowed_roots` and `allowed_prefixes` start completely empty (`[]`).
> - **Bottom-docked, draggable approval bar**: Whenever a workspace directory or command is not yet in `allowlist.json`, a sleek floating bar appears near the bottom input area (never covering your chat above and never locking chat scrolling). Drag it anywhere on any screen and `gemini-unbox` automatically remembers its `(x, y)` position in `ui.json`.
> - **Set up once, never recreate**: Gemini Desktop App does not support editing an existing Local MCP entry. Pointing `Command` to `~/.local/bin/gemini-unbox` and leaving `Args` empty means binary upgrades (`gemini-unbox install`), `env.json` variables, and `allowlist.json` rules all take effect live without ever recreating the MCP entry. Open a **New Chat** after clicking **Connect**.

## Minimal 2-Tool Architecture & Security Boundaries

`gemini-unbox` exposes just **two** MCP tools:

| Tool | Purpose |
| :--- | :--- |
| `host_run(argv, cwd, timeout_secs)` | **Single universal entry point**: executes `argv` immediately (`0` popups) if `cwd` and `argv` match your `allowlist.json`; otherwise presents the bottom 3-button approval bar (`Always Allow` with selectable prefix/exact scope, `Allow Once`, or `Cancel`) and executes in one step. |
| `host_allowlist()` | Read-only inspection of authorized workspace directories, prefix rules, and exact rules in `allowlist.json`. |

**Objective structural guardrails enforced on every call:**
1. **Direct OS `argv` execution**: Spawned via `Command::new(&argv[0]).args(&argv[1..])` — shell metacharacters (`;`, `|`, `&&`, `>`, `$()`) are never interpreted by a shell.
2. **One-time-only enforcement for shells & script interpreters**: Commands starting with shells (`sh`, `bash`, `zsh`, `pwsh`, `cmd`), script interpreters (`python`, `node`, `deno`, `bun`, `ruby`, `perl`, `php`, `osascript`), dynamic runners (`npx`, `uvx`, `uv run`, `pnpm dlx`, `env`, `sudo`), or direct script files (`./*`, `*.sh`, `*.py`, `*.js`) never offer `Always Allow` — the bar hides both `Scope` and `Always Allow`, leaving only `Cancel` and highlighted `Allow Once`.
3. **Protected OS & credential paths**: Broad roots (`/`, `$HOME`, `/Users`) and credential/config trees (`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.kube`, `~/.config`, `~/Library`, `%APPDATA%`, `%SystemRoot%`) are hard-blocked as workspaces — which also prevents any command from tampering with `~/.config/gemini-unbox/allowlist.json`.
4. **External path escape detection**: Even when a command prefix (such as `rg *` or `cp *`) is saved in `allowlist.json`, if any argument references a path outside your authorized workspace roots (e.g. `../other-repo` or `~/.ssh`), `gemini-unbox` automatically pauses and shows the bottom approval bar instead of silently fast-passing.

## CLI Reference & Configuration

```bash
gemini-unbox install                   # Self-install to ~/.local/bin, start/reload Aqua runner & copy Command
gemini-unbox uninstall                 # Cleanly remove binary and macOS LaunchAgent
gemini-unbox root add ~/Work/my-app    # Authorize a project folder from terminal
gemini-unbox root list                 # List authorized project folders
gemini-unbox allow cargo check         # Pre-approve a command prefix (or --exact for exact match)
gemini-unbox revoke cargo check        # Remove a saved command rule from allowlist.json
gemini-unbox list                      # Inspect all authorized folders, prefix rules & exact rules
gemini-unbox ui status                 # Check current saved approval bar coordinates
gemini-unbox ui reset                  # Reset approval bar position back to bottom-center
gemini-unbox env set HTTPS_PROXY <url> # Configure global host env/proxy missing in GUI apps
gemini-unbox env set K V --for <prog>  # Scope a custom variable strictly to one CLI
gemini-unbox env list                  # Inspect custom variables (values are always masked)
gemini-unbox copy-desc                 # Copy recommended Gemini App Description to clipboard
gemini-unbox doctor                    # Diagnose roots, live Aqua runner & host CLI tools
```

Optional environment variables & CLI overrides:
- `GEMINI_UNBOX_ALLOWED_ROOTS` or `--root <DIR>`: additional workspace roots (`:`-separated on macOS, `;`-separated on Windows)
- `GEMINI_UNBOX_ALLOWLIST_PATH` or `--allowlist <FILE>`: custom path to `allowlist.json`
- `GEMINI_UNBOX_ENV_PATH`: custom path to `env.json` (`0600` custom environment overrides)
- `GEMINI_UNBOX_INSTALL_DIR`: custom target directory for `gemini-unbox install` (default `~/.local/bin`)

## Real-Time macOS `Aqua` Session Runner (Keychain & Native HUD Bar)

On macOS, desktop AI apps spawn Local MCP subprocesses inside an isolated `Background` launchd session where `login.keychain-db` is locked (`errSecInteractionNotAllowed`) and desktop GUI windows are unavailable.

- **`gemini-unbox install`** registers a lightweight per-user `LaunchAgent` (`io.gemini-unbox.runner`, `LimitLoadToSessionType = Aqua`) listening on a `0600` Unix Domain Socket (`~/.config/gemini-unbox/runner.sock`).
- **Live Keychain + Native AppKit HUD**: Approved commands execute inside your real `Aqua` session (so `gh`, `glab`, `git` credential helpers, cloud CLIs, and SSH agents work live without stale token snapshots), and the frosted-glass `NSPanel` approval bar renders cleanly at the bottom of your active screen without blocking Gemini App's scroll view.

## License

MIT License — see [LICENSE](LICENSE).
