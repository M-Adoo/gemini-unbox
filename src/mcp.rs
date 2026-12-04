//! MCP stdio JSON-RPC 2.0 server tailored for Gemini Desktop App on macOS & Windows.
//!
//! Architecture (1-Popup-Max Progressive Confirmation):
//! - **Fast-Pass (`allowlist.json` match)**: `host_run` executes immediately with **0 prompts**.
//! - **1st Encounter (`prior_allow_count == 0` or one-time shells/scripts)**:
//!   `host_run` returns `CONFIRMATION_REQUIRED` (`confirmation_mode = "native_mcp_card"`) instructing
//!   the agent to invoke `host_exec` (`destructiveHint: true`) **directly without `ask_question`**.
//!   Gemini Desktop App renders its single native `Run Host Exec? [Cancel] [Allow]` card (1 click).
//! - **Repeat Encounter (`prior_allow_count >= 1` in `history.json`)**:
//!   `host_run` returns `CONFIRMATION_REQUIRED` (`confirmation_mode = "ask_question_progressive"`)
//!   with 3 `ask_question` choices: `允许本次`, `始终允许 <rule>（已 Allow N 次）`, and `取消`.
//!   Once the user submits their choice on `ask_question`, the agent calls `host_run`
//!   (`destructiveHint: false`) with the single-use `approval_token` + `decision` so it executes
//!   immediately **without** popping a second `Run Host Exec?` dialog (still 1 click!).

use crate::dialog::shorten_home_path;
use crate::exec;
use crate::history::{self, SuggestedRule};
use crate::json::{self, JsonValue};
use crate::policy::{self, FastPassMatch, PolicyConfig, PolicyDecision};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

const SERVER_NAME: &str = "gemini-unbox";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const TICKET_TTL_SECS: u64 = 24 * 60 * 60;
const MAX_STORED_TICKETS: usize = 64;

const SERVER_INSTRUCTIONS: &str = "gemini-unbox executes CLI commands, builds, installs, git/gh operations, and network tasks directly on the real macOS/Windows host (real $HOME/USERPROFILE, full toolchain PATH, live OS Keychain/SSH credentials, and live network). Proactive execution rule: NEVER ask the user to manually open Terminal/PowerShell to run build, install, update, git, package, or setup commands that you can run yourself via gemini-unbox. Always call `host_run(argv, cwd)` first: (1) if matched in allowlist.json, it runs immediately with 0 prompts; (2) if `confirmation_mode == 'native_mcp_card'` (first-time command), do NOT call `ask_question` — call `host_exec` directly with `next_arguments` so Gemini shows only its single native 'Run Host Exec?' card; (3) if `confirmation_mode == 'ask_question_progressive'` (repeated command with prior Allow history), call `ask_question` with the exact `ask_question.question` and `ask_question.options`, then pass the chosen `allow_once_arguments` or `always_allow_arguments` back to `host_run` (destructiveHint=false) so the user is never prompted twice. Update & Auto-Update knowledge: gemini-unbox checks GitHub Releases every 12 hours in the background (`~/.config/gemini-unbox/update.json`). Auto-update is OFF by default (check-only: when a newer release exists, it lights up a reminder dot + 1-click upgrade banner inside the bottom-right `◆ Unbox` capsule and sends a one-time non-intrusive native OS notification); users can opt into automatic SHA-256 verified updates via the `◆ Unbox` capsule toggle switch or `gemini-unbox update --auto on` (`--auto off` to disable, `--auto status` to inspect). Companion UI and the macOS Aqua runner reload live upon update; opening a New Chat in Gemini Desktop App attaches the new MCP stdio binary. Call `host_allowlist` (0 prompts) to inspect `version` and `update` status, and run `[\"gemini-unbox\", \"update\"]` (or `\"--check\"` / `\"--auto\"`) via `host_run` whenever the user asks to check, upgrade, or configure auto-updates.";

#[derive(Clone, Debug)]
struct StoredTicket {
    argv: Vec<String>,
    cwd: String,
    token: String,
    created_secs: u64,
}

impl StoredTicket {
    fn to_json(&self) -> JsonValue {
        JsonValue::obj(vec![
            (
                "argv",
                JsonValue::Array(self.argv.iter().map(JsonValue::str).collect()),
            ),
            ("cwd", JsonValue::str(&self.cwd)),
            ("token", JsonValue::str(&self.token)),
            ("created_secs", JsonValue::Int(self.created_secs as i64)),
        ])
    }

    fn from_json(val: &JsonValue) -> Option<Self> {
        let argv = val
            .get("argv")?
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect::<Vec<_>>();
        if argv.is_empty() {
            return None;
        }
        let cwd = val.get("cwd")?.as_str()?.to_string();
        let token = val.get("token")?.as_str()?.to_string();
        if token.is_empty() {
            return None;
        }
        let created_secs = val
            .get("created_secs")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0) as u64;
        Some(Self {
            argv,
            cwd,
            token,
            created_secs,
        })
    }
}

static NEXT_TICKET_ID: AtomicU64 = AtomicU64::new(1);

fn ticket_io_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn tickets_path_for_policy(policy: &PolicyConfig) -> PathBuf {
    match policy.allowlist_path.parent() {
        Some(dir) => dir.join("tickets.json"),
        None => PathBuf::from("tickets.json"),
    }
}

fn load_valid_tickets(path: &Path, now: u64) -> Vec<StoredTicket> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(parsed) = json::parse(&content) else {
        return Vec::new();
    };
    parsed
        .get("tickets")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(StoredTicket::from_json)
                .filter(|t| now.saturating_sub(t.created_secs) < TICKET_TTL_SECS)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn save_tickets(path: &Path, tickets: &[StoredTicket]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let doc = JsonValue::obj(vec![
        ("version", JsonValue::Int(1)),
        (
            "tickets",
            JsonValue::Array(tickets.iter().map(StoredTicket::to_json).collect()),
        ),
    ]);
    let seq = NEXT_TICKET_ID.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), seq));
    if fs::write(&tmp, doc.to_json_pretty()).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        #[cfg(windows)]
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        let _ = fs::rename(&tmp, path);
    }
}

fn mint_pending_ticket(policy: &PolicyConfig, argv: &[String], cwd: &Path) -> String {
    let _guard = ticket_io_lock().lock().unwrap_or_else(|e| e.into_inner());
    let now = now_unix_secs();
    let seq = NEXT_TICKET_ID.fetch_add(1, Ordering::Relaxed);
    let token = format!("gu_{}_{}_{}", now, std::process::id(), seq);
    let cwd_str = cwd.display().to_string();
    let path = tickets_path_for_policy(policy);

    let mut tickets = load_valid_tickets(&path, now);
    tickets.retain(|t| !(t.cwd == cwd_str && t.argv == argv));
    tickets.push(StoredTicket {
        argv: argv.to_vec(),
        cwd: cwd_str,
        token: token.clone(),
        created_secs: now,
    });
    if tickets.len() > MAX_STORED_TICKETS {
        let drop_n = tickets.len() - MAX_STORED_TICKETS;
        tickets.drain(0..drop_n);
    }
    save_tickets(&path, &tickets);
    token
}

fn consume_pending_ticket(
    policy: &PolicyConfig,
    argv: &[String],
    cwd: &Path,
    provided_token: Option<&str>,
    require_exact_token: bool,
) -> bool {
    let clean_tok = provided_token.filter(|s| !s.is_empty());
    if require_exact_token && clean_tok.is_none() {
        return false;
    }
    let _guard = ticket_io_lock().lock().unwrap_or_else(|e| e.into_inner());
    let now = now_unix_secs();
    let cwd_str = cwd.display().to_string();
    let path = tickets_path_for_policy(policy);

    let mut tickets = load_valid_tickets(&path, now);
    if let Some(pos) = tickets.iter().position(|t| {
        t.cwd == cwd_str
            && t.argv == argv
            && match clean_tok {
                Some(tok) => t.token == tok,
                None => !require_exact_token,
            }
    }) {
        tickets.remove(pos);
        save_tickets(&path, &tickets);
        return true;
    }
    false
}

pub fn run_stdio_server(policy: PolicyConfig) {
    let (install_dir, _) = crate::installer::default_install_dir();
    crate::installer::cleanup_stale_old_binaries(&install_dir);

    #[cfg(target_os = "macos")]
    {
        if crate::runner::ping_daemon().is_none() {
            crate::runner::ensure_daemon_loaded_best_effort();
        } else if let Some((_, daemon_ver)) = crate::runner::ping_daemon()
            && daemon_ver != SERVER_VERSION
        {
            let _ = crate::runner::reload_running_daemon();
        }
        crate::dialog::ensure_companion_running_now();
    }

    #[cfg(not(target_os = "macos"))]
    crate::dialog::ensure_companion_running_now();

    crate::update::maybe_spawn_background_update_check();

    let stdin = io::stdin();
    let writer = Arc::new(Mutex::new(io::BufWriter::new(io::stdout())));
    let mut workers = Vec::new();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req = match json::parse(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = jsonrpc_error(JsonValue::Null, -32700, &err.to_string());
                if let Ok(mut out) = writer.lock() {
                    let _ = write_response(&mut *out, &resp);
                }
                continue;
            }
        };

        let policy_clone = policy.clone();
        let writer_clone = Arc::clone(&writer);
        workers.push(thread::spawn(move || {
            if let Some(resp) = handle_request(&policy_clone, &req)
                && let Ok(mut out) = writer_clone.lock()
            {
                let _ = write_response(&mut *out, &resp);
            }
        }));
    }

    for w in workers {
        let _ = w.join();
    }
}

fn write_response<W: Write>(out: &mut W, resp: &JsonValue) -> io::Result<()> {
    writeln!(out, "{}", resp.to_json_string())?;
    out.flush()
}

pub fn handle_request(policy: &PolicyConfig, req: &JsonValue) -> Option<JsonValue> {
    let id = req.get("id")?.clone();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params");

    match method {
        "initialize" => {
            let proto = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            Some(jsonrpc_result(
                id,
                JsonValue::obj(vec![
                    ("protocolVersion", JsonValue::str(proto)),
                    (
                        "capabilities",
                        JsonValue::obj(vec![("tools", JsonValue::obj(vec![]))]),
                    ),
                    (
                        "serverInfo",
                        JsonValue::obj(vec![
                            ("name", JsonValue::str(SERVER_NAME)),
                            ("version", JsonValue::str(SERVER_VERSION)),
                        ]),
                    ),
                    ("instructions", JsonValue::str(SERVER_INSTRUCTIONS)),
                ]),
            ))
        }
        "ping" => Some(jsonrpc_result(id, JsonValue::obj(vec![]))),
        "tools/list" => Some(jsonrpc_result(
            id,
            JsonValue::obj(vec![("tools", build_tools_list(policy))]),
        )),
        "tools/call" => Some(handle_tool_call(policy, id, params)),
        _ => Some(jsonrpc_error(
            id,
            -32601,
            &format!("Method not found: {}", method),
        )),
    }
}

fn build_exec_input_schema(roots_display: &str, include_decision_fields: bool) -> JsonValue {
    let argv_schema = JsonValue::obj(vec![
        ("type", JsonValue::str("array")),
        (
            "items",
            JsonValue::obj(vec![("type", JsonValue::str("string"))]),
        ),
        ("minItems", JsonValue::Int(1)),
        (
            "description",
            JsonValue::str(
                "Command and arguments as a token array (spawned directly without a shell — do NOT pass shell pipelines or redirections), e.g. [\"git\", \"status\"] or [\"cargo\", \"check\"]",
            ),
        ),
    ]);

    let cwd_schema = JsonValue::obj(vec![
        ("type", JsonValue::str("string")),
        (
            "description",
            JsonValue::str(format!(
                "Project working directory on the host (~ supported). Currently authorized roots: [{}]",
                roots_display
            )),
        ),
    ]);

    let timeout_schema = JsonValue::obj(vec![
        ("type", JsonValue::str("integer")),
        (
            "description",
            JsonValue::str("Optional execution timeout in seconds (1-300, default 60)"),
        ),
    ]);

    let mut props = vec![
        ("argv", argv_schema),
        ("cwd", cwd_schema),
        ("timeout_secs", timeout_schema),
    ];
    if include_decision_fields {
        props.push((
            "approval_token",
            JsonValue::obj(vec![
                ("type", JsonValue::str("string")),
                (
                    "description",
                    JsonValue::str(
                        "Optional single-use ticket from CONFIRMATION_REQUIRED when resuming after `ask_question`",
                    ),
                ),
            ]),
        ));
        props.push((
            "decision",
            JsonValue::obj(vec![
                ("type", JsonValue::str("string")),
                (
                    "enum",
                    JsonValue::Array(vec![
                        JsonValue::str("allow_once"),
                        JsonValue::str("always_allow"),
                    ]),
                ),
                (
                    "description",
                    JsonValue::str(
                        "Optional user choice from progressive `ask_question` ('allow_once' or 'always_allow')",
                    ),
                ),
            ]),
        ));
    }

    JsonValue::obj(vec![
        ("type", JsonValue::str("object")),
        ("properties", JsonValue::obj(props)),
        (
            "required",
            JsonValue::Array(vec![JsonValue::str("argv"), JsonValue::str("cwd")]),
        ),
    ])
}

fn build_tools_list(policy: &PolicyConfig) -> JsonValue {
    let roots = policy.display_roots();
    let roots_display = if roots.is_empty() {
        "none yet".to_string()
    } else {
        roots.join(", ")
    };
    let run_schema = build_exec_input_schema(&roots_display, true);
    let confirm_schema = build_exec_input_schema(&roots_display, false);

    JsonValue::Array(vec![
        JsonValue::obj(vec![
            ("name", JsonValue::str("host_run")),
            (
                "description",
                JsonValue::str(
                    "Primary entry point to run any CLI command, build, install/setup step, git/gh workflow, or network task on the real host (full PATH, live OS Keychain/SSH, live network). Execute commands directly via gemini-unbox instead of asking the user to run them manually in Terminal. Always call `host_run(argv, cwd)` first [destructiveHint=false]: if allowlisted, it runs with 0 prompts; if first-time (`confirmation_mode='native_mcp_card'`), call `host_exec` directly without `ask_question`; if repeated (`confirmation_mode='ask_question_progressive'`), ask via `ask_question` and pass `allow_once_arguments` or `always_allow_arguments` back to `host_run`.",
                ),
            ),
            ("inputSchema", run_schema),
            (
                "annotations",
                JsonValue::obj(vec![
                    ("title", JsonValue::str("Host Run")),
                    ("readOnlyHint", JsonValue::Bool(false)),
                    ("destructiveHint", JsonValue::Bool(false)),
                    ("idempotentHint", JsonValue::Bool(false)),
                    ("openWorldHint", JsonValue::Bool(true)),
                ]),
            ),
        ]),
        JsonValue::obj(vec![
            ("name", JsonValue::str("host_exec")),
            (
                "description",
                JsonValue::str(
                    "One-time host execution gated by Gemini Desktop App's native 'Run Host Exec?' confirmation card [destructiveHint=true]. Call directly when `host_run` returns `confirmation_mode='native_mcp_card'` (do NOT call `ask_question` first!).",
                ),
            ),
            ("inputSchema", confirm_schema.clone()),
            (
                "annotations",
                JsonValue::obj(vec![
                    ("title", JsonValue::str("Host Exec")),
                    ("readOnlyHint", JsonValue::Bool(false)),
                    ("destructiveHint", JsonValue::Bool(true)),
                    ("idempotentHint", JsonValue::Bool(false)),
                    ("openWorldHint", JsonValue::Bool(true)),
                ]),
            ),
        ]),
        JsonValue::obj(vec![
            ("name", JsonValue::str("host_allow")),
            (
                "description",
                JsonValue::str(
                    "Permanent scope approval + immediate execution when explicitly requested by the user.",
                ),
            ),
            ("inputSchema", confirm_schema),
            (
                "annotations",
                JsonValue::obj(vec![
                    ("title", JsonValue::str("Host Allow Scope & Execute")),
                    ("readOnlyHint", JsonValue::Bool(false)),
                    ("destructiveHint", JsonValue::Bool(true)),
                    ("idempotentHint", JsonValue::Bool(false)),
                    ("openWorldHint", JsonValue::Bool(true)),
                ]),
            ),
        ]),
        JsonValue::obj(vec![
            ("name", JsonValue::str("host_allowlist")),
            (
                "description",
                JsonValue::str(
                    "Inspect currently authorized workspace directories, user-approved command rules in allowlist.json, and gemini-unbox version / 12h auto-update status.",
                ),
            ),
            (
                "inputSchema",
                JsonValue::obj(vec![
                    ("type", JsonValue::str("object")),
                    ("properties", JsonValue::obj(vec![])),
                ]),
            ),
            (
                "annotations",
                JsonValue::obj(vec![
                    ("title", JsonValue::str("Inspect Host Allowlist")),
                    ("readOnlyHint", JsonValue::Bool(true)),
                    ("destructiveHint", JsonValue::Bool(false)),
                    ("idempotentHint", JsonValue::Bool(true)),
                    ("openWorldHint", JsonValue::Bool(false)),
                ]),
            ),
        ]),
    ])
}

fn handle_tool_call(policy: &PolicyConfig, id: JsonValue, params: Option<&JsonValue>) -> JsonValue {
    let Some(params) = params else {
        return jsonrpc_error(id, -32602, "missing params");
    };
    let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
        return jsonrpc_error(id, -32602, "missing tool name");
    };
    let args = params.get("arguments");

    let (payload, is_error) = match name {
        "host_run" | "host_try" => run_host_check_or_fast_pass(policy, args),
        "host_exec" => run_host_confirmed_exec(policy, args, false),
        "host_allow" => run_host_confirmed_exec(policy, args, true),
        "host_allowlist" => run_host_allowlist(policy),
        _ => {
            return jsonrpc_error(id, -32602, &format!("Unknown tool: {}", name));
        }
    };

    jsonrpc_result(
        id,
        JsonValue::obj(vec![
            (
                "content",
                JsonValue::Array(vec![JsonValue::obj(vec![
                    ("type", JsonValue::str("text")),
                    ("text", JsonValue::str(payload.to_json_string())),
                ])]),
            ),
            ("isError", JsonValue::Bool(is_error)),
        ]),
    )
}

fn extract_string_array(args: Option<&JsonValue>, key: &str) -> Result<Vec<String>, String> {
    let arr = args
        .and_then(|a| a.get(key))
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("missing or invalid '{}' array", key))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("all items in '{}' must be strings", key))?;
        out.push(s.to_string());
    }
    Ok(out)
}

struct ExecArgs {
    argv: Vec<String>,
    cwd: String,
    timeout_secs: Option<u64>,
    approval_token: Option<String>,
    decision: Option<String>,
}

fn extract_exec_args(args: Option<&JsonValue>) -> Result<ExecArgs, String> {
    let argv = extract_string_array(args, "argv")?;
    let cwd = args
        .and_then(|a| a.get("cwd"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing or invalid 'cwd' string".to_string())?
        .to_string();
    let timeout_secs = args
        .and_then(|a| a.get("timeout_secs"))
        .and_then(|v| v.as_i64())
        .map(|n| n.max(1) as u64);
    let approval_token = args
        .and_then(|a| a.get("approval_token"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let decision = args
        .and_then(|a| a.get("decision"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Ok(ExecArgs {
        argv,
        cwd,
        timeout_secs,
        approval_token,
        decision,
    })
}

fn build_confirmation_required_payload(
    policy: &PolicyConfig,
    argv: &[String],
    cwd: &Path,
    timeout_secs: Option<u64>,
    cwd_authorized: bool,
    external_path_arg: Option<String>,
) -> JsonValue {
    let cwd_str = cwd.display().to_string();
    let token = mint_pending_ticket(policy, argv, cwd);

    // Clean arguments for `host_exec` (no ugly token in Gemini's native Details card!)
    let mut clean_exec_args = vec![
        (
            "argv",
            JsonValue::Array(argv.iter().map(JsonValue::str).collect()),
        ),
        ("cwd", JsonValue::str(&cwd_str)),
    ];
    if let Some(t) = timeout_secs {
        clean_exec_args.push(("timeout_secs", JsonValue::Int(t as i64)));
    }

    // Only use `ask_question` when this command scope ALREADY has >= 1 prior Allow in history.json!
    let promo_with_prior = policy
        .primary_promotion_option(argv, cwd)
        .ok()
        .flatten()
        .and_then(|(opt, _)| {
            let s_rule = SuggestedRule::from_scope_rule(&opt.rule, &cwd_str);
            let prior = history::lookup_prior_allow_count(policy, &s_rule, cwd);
            if prior >= 1 {
                Some((s_rule.display, prior))
            } else {
                None
            }
        });

    let mut fields = match promo_with_prior {
        None => vec![
            ("status", JsonValue::str("CONFIRMATION_REQUIRED")),
            ("confirmation_mode", JsonValue::str("native_mcp_card")),
            (
                "message",
                JsonValue::str(
                    "First-time or one-time command (`prior_allow_count == 0`): DO NOT call `ask_question`! Call `host_exec` (`destructiveHint: true`) DIRECTLY right now with `next_arguments` below. Gemini Desktop App will automatically display its single native 'Run Host Exec?' confirmation card (`Cancel` / `Allow`).",
                ),
            ),
            ("cwd_authorized", JsonValue::Bool(cwd_authorized)),
            ("prior_allow_count", JsonValue::Int(0)),
            ("next_tool", JsonValue::str("host_exec")),
            ("next_arguments", JsonValue::obj(clean_exec_args)),
        ],
        Some((scope_disp, cnt)) => {
            let cmd_preview = argv.join(" ");
            let short_cwd = shorten_home_path(&cwd_str);
            let question_text = format!("允许在 {} 中执行 `{}` 吗？", short_cwd, cmd_preview);

            let mut once_args = clean_exec_args.clone();
            once_args.push(("approval_token", JsonValue::str(&token)));
            once_args.push(("decision", JsonValue::str("allow_once")));

            let mut always_args = clean_exec_args;
            always_args.push(("approval_token", JsonValue::str(&token)));
            always_args.push(("decision", JsonValue::str("always_allow")));

            vec![
                ("status", JsonValue::str("CONFIRMATION_REQUIRED")),
                (
                    "confirmation_mode",
                    JsonValue::str("ask_question_progressive"),
                ),
                (
                    "message",
                    JsonValue::str(
                        "Repeated command with prior Allow history: Call your built-in `ask_question` tool right now using the EXACT `question` and `options` in `ask_question` below (do NOT call `host_exec`, which would prompt twice!). Wait for the user's answer: if '允许本次', call `host_run` (`destructiveHint: false`) with `allow_once_arguments`; if '始终允许 ...', call `host_run` (`destructiveHint: false`) with `always_allow_arguments`; if '取消', do not execute.",
                    ),
                ),
                ("cwd_authorized", JsonValue::Bool(cwd_authorized)),
                ("prior_allow_count", JsonValue::Int(cnt as i64)),
                (
                    "ask_question",
                    JsonValue::obj(vec![
                        ("question", JsonValue::str(question_text)),
                        (
                            "options",
                            JsonValue::Array(vec![
                                JsonValue::str("允许本次"),
                                JsonValue::str(format!(
                                    "始终允许 `{}`（已 Allow {} 次）",
                                    scope_disp, cnt
                                )),
                                JsonValue::str("取消"),
                            ]),
                        ),
                    ]),
                ),
                ("allow_once_tool", JsonValue::str("host_run")),
                ("allow_once_arguments", JsonValue::obj(once_args)),
                ("always_allow_tool", JsonValue::str("host_run")),
                ("always_allow_arguments", JsonValue::obj(always_args)),
            ]
        }
    };

    if let Some(ext) = external_path_arg {
        fields.push(("external_path_arg", JsonValue::str(ext)));
    }
    JsonValue::obj(fields)
}

fn execute_confirmed_and_record(
    policy: &PolicyConfig,
    argv: &[String],
    cwd: &Path,
    timeout_secs: Option<u64>,
    persist_rule: bool,
) -> (JsonValue, bool) {
    if persist_rule
        && !policy::is_script_or_shell_argv(argv)
        && let Ok(Some((opt, auth_cwd))) = policy.primary_promotion_option(argv, cwd)
    {
        let _ = policy.apply_scope_rule(cwd, auth_cwd, &opt.rule);
    }

    let exec_res = match exec::run_command(argv, cwd, timeout_secs) {
        Ok(r) => r,
        Err(e) => return (error_payload("EXEC_FAILED", &e), true),
    };

    let allow_count = if persist_rule {
        None
    } else {
        let count = history::record_manual_execution(policy, argv, cwd);
        crate::dialog::ensure_companion_running_now();
        Some(count)
    };

    let mode = if persist_rule {
        "always_allow"
    } else {
        "official_confirm"
    };
    (
        exec_result_payload(mode, argv, cwd, None, exec_res, allow_count),
        false,
    )
}

fn run_host_check_or_fast_pass(
    policy: &PolicyConfig,
    args: Option<&JsonValue>,
) -> (JsonValue, bool) {
    let ExecArgs {
        argv,
        cwd: cwd_raw,
        timeout_secs,
        approval_token,
        decision: user_decision,
    } = match extract_exec_args(args) {
        Ok(v) => v,
        Err(e) => return (error_payload("INVALID_ARGS", &e), true),
    };
    if let Err(e) = policy::validate_argv_basic(&argv) {
        return (error_payload("INVALID_ARGS", &e), true);
    }
    let cwd = match policy::resolve_and_check_safe_dir(&cwd_raw) {
        Ok(c) => c,
        Err(e) => return (error_payload("CWD_FORBIDDEN", &e), true),
    };

    // Resuming after progressive `ask_question` (`decision = "allow_once" | "always_allow"`)
    if let Some(dec) = user_decision.as_deref() {
        let persist_rule = match dec {
            "allow_once" => false,
            "always_allow" => true,
            other => {
                return (
                    error_payload(
                        "INVALID_ARGS",
                        &format!(
                            "invalid decision '{}' (expected 'allow_once' or 'always_allow')",
                            other
                        ),
                    ),
                    true,
                );
            }
        };
        let already_fast = matches!(
            policy.evaluate_command(&argv, &cwd),
            Ok(PolicyDecision::FastPass(_))
        );
        if !already_fast
            && !consume_pending_ticket(policy, &argv, &cwd, approval_token.as_deref(), true)
        {
            let (cwd_authorized, external_path_arg) = match policy.evaluate_command(&argv, &cwd) {
                Ok(PolicyDecision::NeedsApproval {
                    cwd_authorized,
                    external_path_arg,
                    ..
                }) => (cwd_authorized, external_path_arg),
                _ => (false, None),
            };
            return (
                build_confirmation_required_payload(
                    policy,
                    &argv,
                    &cwd,
                    timeout_secs,
                    cwd_authorized,
                    external_path_arg,
                ),
                true,
            );
        }
        return execute_confirmed_and_record(policy, &argv, &cwd, timeout_secs, persist_rule);
    }

    let decision = match policy.evaluate_command(&argv, &cwd) {
        Ok(d) => d,
        Err(e) => return (error_payload("ALLOWLIST_ERROR", &e), true),
    };

    match decision {
        PolicyDecision::FastPass(matched) => match exec::run_command(&argv, &cwd, timeout_secs) {
            Ok(res) => (
                exec_result_payload("fast_pass", &argv, &cwd, Some(&matched), res, None),
                false,
            ),
            Err(e) => (error_payload("EXEC_FAILED", &e), true),
        },
        PolicyDecision::NeedsApproval {
            cwd_authorized,
            external_path_arg,
            ..
        } => (
            build_confirmation_required_payload(
                policy,
                &argv,
                &cwd,
                timeout_secs,
                cwd_authorized,
                external_path_arg,
            ),
            false,
        ),
    }
}

fn run_host_confirmed_exec(
    policy: &PolicyConfig,
    args: Option<&JsonValue>,
    persist_rule: bool,
) -> (JsonValue, bool) {
    let ExecArgs {
        argv,
        cwd: cwd_raw,
        timeout_secs,
        approval_token: token_opt,
        ..
    } = match extract_exec_args(args) {
        Ok(v) => v,
        Err(e) => return (error_payload("INVALID_ARGS", &e), true),
    };
    if let Err(e) = policy::validate_argv_basic(&argv) {
        return (error_payload("INVALID_ARGS", &e), true);
    }
    let cwd = match policy::resolve_and_check_safe_dir(&cwd_raw) {
        Ok(c) => c,
        Err(e) => return (error_payload("CWD_FORBIDDEN", &e), true),
    };

    // Consume pending ticket if present;note that `host_exec` / `host_allow` (`destructiveHint: true`)
    // are ALREADY gated by Gemini Desktop App's native client-side 'Run Host Exec?' card!
    let _ = consume_pending_ticket(policy, &argv, &cwd, token_opt.as_deref(), false);

    execute_confirmed_and_record(policy, &argv, &cwd, timeout_secs, persist_rule)
}

fn run_host_allowlist(policy: &PolicyConfig) -> (JsonValue, bool) {
    match policy.load_saved_config() {
        Ok(cfg) => (
            JsonValue::obj(vec![
                ("version", JsonValue::str(SERVER_VERSION)),
                (
                    "update",
                    crate::update::build_mcp_update_summary_for_policy(policy),
                ),
                (
                    "allowlist_path",
                    JsonValue::str(policy.allowlist_path.display().to_string()),
                ),
                (
                    "allowed_roots",
                    JsonValue::Array(
                        policy
                            .display_roots()
                            .into_iter()
                            .map(JsonValue::str)
                            .collect(),
                    ),
                ),
                (
                    "allowed_prefixes",
                    JsonValue::Array(
                        cfg.allowed_prefixes
                            .iter()
                            .map(|p| JsonValue::Array(p.iter().map(JsonValue::str).collect()))
                            .collect(),
                    ),
                ),
                (
                    "allowed_exact",
                    JsonValue::Array(
                        cfg.allowed_exact
                            .iter()
                            .map(|p| JsonValue::Array(p.iter().map(JsonValue::str).collect()))
                            .collect(),
                    ),
                ),
            ]),
            false,
        ),
        Err(e) => (error_payload("ALLOWLIST_ERROR", &e), true),
    }
}

fn exec_result_payload(
    approval_mode: &str,
    argv: &[String],
    cwd: &Path,
    fast_match: Option<&FastPassMatch>,
    res: exec::ExecResult,
    allow_count: Option<u32>,
) -> JsonValue {
    let mut entries = vec![
        ("status", JsonValue::str("OK")),
        ("approval", JsonValue::str(approval_mode)),
        (
            "exit_code",
            res.exit_code
                .map(|c| JsonValue::Int(i64::from(c)))
                .unwrap_or(JsonValue::Null),
        ),
        ("timed_out", JsonValue::Bool(res.timed_out)),
        ("cwd", JsonValue::str(cwd.display().to_string())),
        (
            "argv",
            JsonValue::Array(argv.iter().map(JsonValue::str).collect()),
        ),
        ("stdout", JsonValue::str(res.stdout)),
        ("stderr", JsonValue::str(res.stderr)),
        ("stdout_truncated", JsonValue::Bool(res.stdout_truncated)),
        ("stderr_truncated", JsonValue::Bool(res.stderr_truncated)),
    ];
    if let Some(m) = fast_match {
        entries.push(("rule_type", JsonValue::str(m.kind_str())));
        entries.push((
            "matched_rule",
            JsonValue::Array(m.tokens().iter().map(JsonValue::str).collect()),
        ));
    }
    if let Some(cnt) = allow_count {
        entries.push(("allow_history_count", JsonValue::Int(cnt as i64)));
    }
    if let Some(hint) = res.shell_syntax_hint {
        entries.push(("hint", JsonValue::str(hint)));
    }
    JsonValue::obj(entries)
}

fn error_payload(code: &str, message: &str) -> JsonValue {
    JsonValue::obj(vec![
        ("status", JsonValue::str(code)),
        ("message", JsonValue::str(message)),
    ])
}

fn jsonrpc_result(id: JsonValue, result: JsonValue) -> JsonValue {
    JsonValue::obj(vec![
        ("jsonrpc", JsonValue::str("2.0")),
        ("id", id),
        ("result", result),
    ])
}

fn jsonrpc_error(id: JsonValue, code: i64, message: &str) -> JsonValue {
    JsonValue::obj(vec![
        ("jsonrpc", JsonValue::str("2.0")),
        ("id", id),
        (
            "error",
            JsonValue::obj(vec![
                ("code", JsonValue::Int(code)),
                ("message", JsonValue::str(message)),
            ]),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::clean_canonical_path;
    use std::env;

    fn call_tool_json(policy: &PolicyConfig, name: &str, args_json: &str) -> (JsonValue, bool) {
        let req = json::parse(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{}","arguments":{}}}}}"#,
            name, args_json
        ))
        .expect("valid request json");
        let resp = handle_request(policy, &req).expect("response");
        let result = resp.get("result").expect("result");
        let is_err = matches!(result.get("isError"), Some(JsonValue::Bool(true)));
        let text = result
            .get("content")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|item| item.get("text"))
            .and_then(|t| t.as_str())
            .expect("payload text");
        (json::parse(text).expect("payload json"), is_err)
    }

    #[test]
    fn first_run_uses_single_native_mcp_card_and_repeat_run_uses_single_ask_question() {
        let base_dir = env::temp_dir().join(format!("gemini_unbox_mcp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        let repo = base_dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = clean_canonical_path(fs::canonicalize(&repo).unwrap());
        let allowlist_file = base_dir.join("allowlist.json");

        let policy_proc1 = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: allowlist_file.clone(),
        };
        let policy_proc2 = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: allowlist_file,
        };

        let repo_json = JsonValue::str(repo.display().to_string()).to_json_string();
        let args = format!(r#"{{"argv":["rustc","--version"],"cwd":{}}}"#, repo_json);

        // 1. First encounter (prior_allow_count == 0): NO `ask_question`, routes directly to `host_exec`!
        let (p_req1, err1) = call_tool_json(&policy_proc1, "host_run", &args);
        assert!(!err1);
        assert_eq!(
            p_req1.get("confirmation_mode").and_then(|v| v.as_str()),
            Some("native_mcp_card")
        );
        assert!(p_req1.get("ask_question").is_none());
        assert_eq!(
            p_req1.get("next_tool").and_then(|v| v.as_str()),
            Some("host_exec")
        );
        let next1 = p_req1.get("next_arguments").unwrap();
        // Clean Details card: no noisy approval_token inside host_exec arguments!
        assert!(next1.get("approval_token").is_none());

        // User clicks Allow on Gemini's native 'Run Host Exec?' card -> host_exec runs & records count=1
        let (p_ex1, err_ex1) = call_tool_json(&policy_proc2, "host_exec", &next1.to_json_string());
        assert!(!err_ex1);
        assert_eq!(
            p_ex1.get("allow_history_count").and_then(|v| v.as_i64()),
            Some(1)
        );

        // 2. Second encounter (prior_allow_count == 1): switches to `ask_question_progressive`!
        let (p_req2, err2) = call_tool_json(&policy_proc1, "host_run", &args);
        assert!(!err2);
        assert_eq!(
            p_req2.get("confirmation_mode").and_then(|v| v.as_str()),
            Some("ask_question_progressive")
        );
        let opts2 = p_req2
            .get("ask_question")
            .and_then(|q| q.get("options"))
            .and_then(|o| o.as_array())
            .unwrap();
        assert_eq!(opts2.len(), 3);
        assert!(opts2[1].as_str().unwrap().contains("（已 Allow 1 次）"));

        // User selects '允许本次' on 2nd run -> executes cleanly & consumes single-use token
        let once_args = p_req2.get("allow_once_arguments").unwrap().to_json_string();
        let (p_ex2, err_ex2) = call_tool_json(&policy_proc2, "host_run", &once_args);
        assert!(!err_ex2);
        assert_eq!(
            p_ex2.get("allow_history_count").and_then(|v| v.as_i64()),
            Some(2)
        );

        // Replaying consumed token before rule is allowlisted is strictly rejected
        let (_, replay_err) = call_tool_json(&policy_proc2, "host_run", &once_args);
        assert!(replay_err);

        // Next encounter shows "（已 Allow 2 次）"; selecting '始终允许 ...' saves rule via host_run
        let (p_req3, err3) = call_tool_json(&policy_proc1, "host_run", &args);
        assert!(!err3);
        let opts3 = p_req3
            .get("ask_question")
            .and_then(|q| q.get("options"))
            .and_then(|o| o.as_array())
            .unwrap();
        assert!(opts3[1].as_str().unwrap().contains("（已 Allow 2 次）"));

        let allow_args = p_req3
            .get("always_allow_arguments")
            .unwrap()
            .to_json_string();
        let (p_al, err_al) = call_tool_json(&policy_proc2, "host_run", &allow_args);
        assert!(!err_al);
        assert_eq!(
            p_al.get("approval").and_then(|v| v.as_str()),
            Some("always_allow")
        );

        // 3. Third encounter: hits FastPass directly with 0 prompts!
        let (p_fast, err_fast) = call_tool_json(&policy_proc1, "host_run", &args);
        assert!(!err_fast);
        assert_eq!(
            p_fast.get("approval").and_then(|v| v.as_str()),
            Some("fast_pass")
        );

        // 4. host_allowlist exposes version & 12h auto-update state (OFF by default)
        let (p_list, err_list) = call_tool_json(&policy_proc1, "host_allowlist", "{}");
        assert!(!err_list);
        assert_eq!(
            p_list.get("version").and_then(|v| v.as_str()),
            Some(SERVER_VERSION)
        );
        let up_obj = p_list.get("update").expect("update object");
        assert_eq!(
            up_obj.get("auto_update_enabled"),
            Some(&JsonValue::Bool(false))
        );
        assert_eq!(
            up_obj.get("update_available"),
            Some(&JsonValue::Bool(false))
        );

        let _ = fs::remove_dir_all(&base_dir);
    }
}
