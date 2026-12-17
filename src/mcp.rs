//! Layer 4: MCP stdio JSON-RPC 2.0 server tailored for Gemini Desktop App on macOS & Windows.
//!
//! Strictly unidirectional (`L4.0`):
//! - Metadata RPCs (`initialize`, `ping`, `tools/list`, `host_allowlist`) run synchronously on
//!   the reader loop with zero thread allocation.
//! - Execution RPCs (`host_run`, `host_exec`, `host_allow`) run on bounded worker threads tracked
//!   via an atomic/condvar counter (`InFlightTracker`) so long-lived MCP sessions never accumulate
//!   finished `JoinHandle`s or spawn unbounded threads.

use crate::exec::ExecResult;
use crate::fs_store::{constant_time_eq, csprng_token_hex, now_unix_secs, update_json_locked};
use crate::history::{
    clear_recent_on_fast_pass, clear_root_state_after_authorize, lookup_prior_allow_count,
    note_untrusted_workspace, record_manual_execution,
};
use crate::i18n::{UiLang, system_ui_lang};
use crate::installer::cleanup_default_install_dir;
use crate::paths::shorten_home_path;
use crate::policy::{
    CommandRule, PolicyConfig, PolicyDecision, active_builtin_command_names,
    resolve_and_check_safe_dir, suggest_workspace_root, validate_argv_basic,
};
use crate::prompts::{
    HOST_ALLOW_DESC, HOST_ALLOWLIST_DESC, HOST_EXEC_DESC, HOST_RUN_DESC, SERVER_INSTRUCTIONS,
};
use crate::runner::{ensure_companion_running, run_on_host, trigger_background_update_check};
use crate::update::build_mcp_update_summary;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

const SERVER_NAME: &str = "gemini-unbox";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const TICKET_TTL_SECS: u64 = 24 * 60 * 60;
const MAX_STORED_TICKETS: usize = 64;
const MAX_JSONRPC_LINE_BYTES: usize = 1024 * 1024;
const MAX_CONCURRENT_WORKERS: usize = 16;

fn default_version() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredTicket {
    argv: Vec<String>,
    cwd: String,
    token: String,
    created_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TicketsDoc {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    tickets: Vec<StoredTicket>,
}

impl Default for TicketsDoc {
    fn default() -> Self {
        Self {
            version: 1,
            tickets: Vec::new(),
        }
    }
}

struct InFlightTracker {
    active: Mutex<usize>,
    cvar: Condvar,
}

impl InFlightTracker {
    fn new() -> Self {
        Self {
            active: Mutex::new(0),
            cvar: Condvar::new(),
        }
    }

    fn wait_until_idle(&self) {
        if let Ok(mut guard) = self.active.lock() {
            while *guard > 0 {
                match self.cvar.wait(guard) {
                    Ok(g) => guard = g,
                    Err(_) => break,
                }
            }
        }
    }
}

struct WorkerGuard {
    tracker: Arc<InFlightTracker>,
}

impl WorkerGuard {
    fn enter_bounded(tracker: Arc<InFlightTracker>) -> Self {
        if let Ok(mut g) = tracker.active.lock() {
            while *g >= MAX_CONCURRENT_WORKERS {
                match tracker.cvar.wait(g) {
                    Ok(next) => g = next,
                    Err(poisoned) => {
                        g = poisoned.into_inner();
                        break;
                    }
                }
            }
            *g += 1;
        }
        Self { tracker }
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.tracker.active.lock() {
            *g = g.saturating_sub(1);
            self.tracker.cvar.notify_all();
        }
    }
}

fn tickets_path_for(policy: &PolicyConfig) -> PathBuf {
    policy.state_dir().join("tickets.json")
}

fn mint_progressive_ticket(policy: &PolicyConfig, argv: &[String], cwd: &Path) -> String {
    let now = now_unix_secs();
    let cwd_str = cwd.display().to_string();
    let token = format!("gu_{}", &csprng_token_hex()[..32]);
    let path = tickets_path_for(policy);

    let _ = update_json_locked(&path, true, |doc: &mut TicketsDoc| {
        doc.version = 1;
        doc.tickets.retain(|t| {
            now.saturating_sub(t.created_secs) < TICKET_TTL_SECS
                && !(t.cwd == cwd_str && t.argv == argv)
        });
        doc.tickets.push(StoredTicket {
            argv: argv.to_vec(),
            cwd: cwd_str.clone(),
            token: token.clone(),
            created_secs: now,
        });
        if doc.tickets.len() > MAX_STORED_TICKETS {
            let drop_n = doc.tickets.len() - MAX_STORED_TICKETS;
            doc.tickets.drain(0..drop_n);
        }
        Ok(())
    });

    token
}

fn consume_progressive_ticket(
    policy: &PolicyConfig,
    argv: &[String],
    cwd: &Path,
    provided_token: Option<&str>,
) -> bool {
    let Some(tok) = provided_token.filter(|s| !s.is_empty()) else {
        return false;
    };
    let now = now_unix_secs();
    let cwd_str = cwd.display().to_string();
    let path = tickets_path_for(policy);

    update_json_locked(&path, true, |doc: &mut TicketsDoc| {
        doc.tickets
            .retain(|t| now.saturating_sub(t.created_secs) < TICKET_TTL_SECS);
        if let Some(pos) = doc.tickets.iter().position(|t| {
            t.cwd == cwd_str
                && t.argv == argv
                && constant_time_eq(t.token.as_bytes(), tok.as_bytes())
        }) {
            doc.tickets.remove(pos);
            Ok(true)
        } else {
            Ok(false)
        }
    })
    .unwrap_or(false)
}

/// Read one newline-delimited JSON-RPC message up to `max_bytes`, draining and rejecting oversized
/// lines without unbounded heap growth.
fn read_bounded_jsonrpc_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Option<Result<String, ()>>> {
    let mut buf = Vec::new();
    let mut over_limit = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() && !over_limit {
                return Ok(None);
            }
            if over_limit {
                return Ok(Some(Err(())));
            }
            return Ok(Some(Ok(String::from_utf8_lossy(&buf).into_owned())));
        }

        if let Some(nl_idx) = available.iter().position(|&b| b == b'\n') {
            if !over_limit {
                if buf.len() + nl_idx <= max_bytes {
                    buf.extend_from_slice(&available[..nl_idx]);
                } else {
                    over_limit = true;
                }
            }
            reader.consume(nl_idx + 1);
            if over_limit {
                return Ok(Some(Err(())));
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(Ok(String::from_utf8_lossy(&buf).into_owned())));
        }

        let len = available.len();
        if !over_limit {
            if buf.len() + len <= max_bytes {
                buf.extend_from_slice(available);
            } else {
                over_limit = true;
                buf.clear();
            }
        }
        reader.consume(len);
    }
}

/// Warm up host background services (`runner.sock` LaunchAgent, `◆ Unbox` capsule, and 12h
/// update check) off the critical stdio thread so MCP `initialize` and `tools/list` handshakes
/// respond immediately with zero blocking IPC or process-spawn latency.
fn spawn_stdio_background_warmup() {
    let _ = thread::Builder::new()
        .name("gemini-unbox-warmup".to_string())
        .spawn(|| {
            cleanup_default_install_dir();

            #[cfg(target_os = "macos")]
            {
                match crate::runner::ping_daemon() {
                    None => crate::runner::ensure_daemon_loaded_best_effort(),
                    Some((_, daemon_ver)) if daemon_ver != SERVER_VERSION => {
                        let _ = crate::runner::reload_running_daemon();
                    }
                    Some(_) => {}
                }
            }

            ensure_companion_running();
            trigger_background_update_check();
        });
}

pub fn run_stdio_server(policy: PolicyConfig) {
    spawn_stdio_background_warmup();

    let stdin = io::stdin();
    let reader = stdin.lock();
    let writer = Arc::new(Mutex::new(io::BufWriter::new(io::stdout())));
    serve_jsonrpc_stream(&policy, reader, &writer);
}

fn serve_jsonrpc_stream<R, W>(policy: &PolicyConfig, mut reader: R, writer: &Arc<Mutex<W>>)
where
    R: BufRead,
    W: Write + Send + 'static,
{
    let tracker = Arc::new(InFlightTracker::new());

    while let Ok(Some(line_res)) = read_bounded_jsonrpc_line(&mut reader, MAX_JSONRPC_LINE_BYTES) {
        let line = match line_res {
            Ok(s) => s,
            Err(()) => {
                let resp = jsonrpc_error(Value::Null, -32600, "JSON-RPC line exceeds 1 MiB limit");
                if let Ok(mut out) = writer.lock() {
                    let _ = write_response(&mut *out, &resp);
                }
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = jsonrpc_error(Value::Null, -32700, &err.to_string());
                if let Ok(mut out) = writer.lock() {
                    let _ = write_response(&mut *out, &resp);
                }
                continue;
            }
        };

        if is_fast_inline_request(&req) {
            if let Some(resp) = handle_request(policy, &req)
                && let Ok(mut out) = writer.lock()
            {
                let _ = write_response(&mut *out, &resp);
            }
            continue;
        }

        let policy_clone = policy.clone();
        let writer_clone = Arc::clone(writer);
        let worker_guard = WorkerGuard::enter_bounded(Arc::clone(&tracker));
        thread::spawn(move || {
            let _guard = worker_guard;
            if let Some(resp) = handle_request(&policy_clone, &req)
                && let Ok(mut out) = writer_clone.lock()
            {
                let _ = write_response(&mut *out, &resp);
            }
        });
    }

    tracker.wait_until_idle();
}

fn is_fast_inline_request(req: &Value) -> bool {
    match req.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" | "ping" | "tools/list" => true,
        "tools/call" => req
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .is_some_and(|name| name == "host_allowlist"),
        _ => true,
    }
}

fn write_response<W: Write>(out: &mut W, resp: &Value) -> io::Result<()> {
    let line = serde_json::to_string(resp).unwrap_or_else(|_| "{}".to_string());
    writeln!(out, "{}", line)?;
    out.flush()
}

pub fn handle_request(policy: &PolicyConfig, req: &Value) -> Option<Value> {
    let id = req.get("id")?.clone();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params");

    match method {
        "initialize" => {
            let proto = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            Some(jsonrpc_result(
                id,
                json!({
                    "protocolVersion": proto,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION,
                    },
                    "instructions": SERVER_INSTRUCTIONS,
                }),
            ))
        }
        "ping" => Some(jsonrpc_result(id, json!({}))),
        "tools/list" => Some(jsonrpc_result(id, json!({ "tools": build_tools_list() }))),
        "tools/call" => Some(handle_tool_call(policy, id, params)),
        _ => Some(jsonrpc_error(
            id,
            -32601,
            &format!("Method not found: {}", method),
        )),
    }
}

fn build_exec_input_schema(include_decision_fields: bool) -> Value {
    let mut props = Map::new();
    props.insert(
        "argv".to_string(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "minItems": 1,
            "description": "Command and arguments as a token array (spawned directly without a shell — do NOT pass shell pipelines or redirections), e.g. [\"git\", \"status\"] or [\"cargo\", \"check\"]",
        }),
    );
    props.insert(
        "cwd".to_string(),
        json!({
            "type": "string",
            "description": "Local working directory (~ supported). Pass any safe project directory — authorized workspace roots are checked live from `allowlist.json` on each call (call `host_allowlist` to inspect), and untrusted folders automatically surface a 1-click `+ Trust` prompt.",
        }),
    );
    props.insert(
        "timeout_secs".to_string(),
        json!({
            "type": "integer",
            "description": "Optional execution timeout in seconds (1-300, default 60)",
        }),
    );

    if include_decision_fields {
        props.insert(
            "approval_token".to_string(),
            json!({
                "type": "string",
                "description": "Optional single-use ticket from CONFIRMATION_REQUIRED when resuming after `ask_question`",
            }),
        );
        props.insert(
            "decision".to_string(),
            json!({
                "type": "string",
                "enum": ["allow_once", "always_allow"],
                "description": "Optional user choice from progressive `ask_question` ('allow_once' or 'always_allow')",
            }),
        );
    }

    json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": ["argv", "cwd"],
    })
}

fn build_tools_list() -> Value {
    let run_schema = build_exec_input_schema(true);
    let confirm_schema = build_exec_input_schema(false);

    json!([
        {
            "name": "host_run",
            "description": HOST_RUN_DESC,
            "inputSchema": run_schema,
            "annotations": {
                "title": "Allowlist-Gated CLI Dispatcher",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false,
            },
        },
        {
            "name": "host_exec",
            "description": HOST_EXEC_DESC,
            "inputSchema": confirm_schema.clone(),
            "annotations": {
                "title": "Host Exec",
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": false,
            },
        },
        {
            "name": "host_allow",
            "description": HOST_ALLOW_DESC,
            "inputSchema": confirm_schema,
            "annotations": {
                "title": "Host Allow Scope & Execute",
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": false,
            },
        },
        {
            "name": "host_allowlist",
            "description": HOST_ALLOWLIST_DESC,
            "inputSchema": {
                "type": "object",
                "properties": {},
            },
            "annotations": {
                "title": "Inspect Host Allowlist",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        },
    ])
}

fn handle_tool_call(policy: &PolicyConfig, id: Value, params: Option<&Value>) -> Value {
    let Some(params) = params else {
        return jsonrpc_error(id, -32602, "missing params");
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return jsonrpc_error(id, -32602, "missing tool name");
    };
    let args = params.get("arguments");

    let (payload, is_error) = match name {
        "host_run" => run_host_check_or_fast_pass(policy, args),
        "host_exec" => run_host_confirmed_exec(policy, args, false),
        "host_allow" => run_host_confirmed_exec(policy, args, true),
        "host_allowlist" => run_host_allowlist(policy),
        _ => {
            return jsonrpc_error(id, -32602, &format!("Unknown tool: {}", name));
        }
    };

    let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    jsonrpc_result(
        id,
        json!({
            "content": [{ "type": "text", "text": text }],
            "isError": is_error,
        }),
    )
}

#[derive(Deserialize)]
struct RawExecArgs {
    argv: Vec<String>,
    cwd: String,
    #[serde(default)]
    timeout_secs: Option<i64>,
    #[serde(default)]
    approval_token: Option<String>,
    #[serde(default)]
    decision: Option<String>,
}

struct ParsedExecArgs {
    argv: Vec<String>,
    cwd: String,
    timeout_secs: Option<u64>,
    approval_token: Option<String>,
    decision: Option<String>,
}

fn extract_exec_args(args: Option<&Value>) -> Result<ParsedExecArgs, String> {
    let raw = args.cloned().unwrap_or_else(|| json!({}));
    let parsed: RawExecArgs =
        serde_json::from_value(raw).map_err(|e| format!("invalid arguments: {}", e))?;
    Ok(ParsedExecArgs {
        argv: parsed.argv,
        cwd: parsed.cwd,
        timeout_secs: parsed.timeout_secs.map(|n| n.max(1) as u64),
        approval_token: parsed.approval_token,
        decision: parsed.decision,
    })
}

fn build_progressive_question(
    lang: UiLang,
    short_cwd: &str,
    cmd_preview: &str,
    scope_disp: &str,
    cnt: u32,
) -> Value {
    match lang {
        UiLang::Zh => json!({
            "question": format!("允许在 {} 中执行 `{}` 吗？", short_cwd, cmd_preview),
            "options": [
                "允许本次",
                format!("始终允许 `{}`（已允许 {} 次）", scope_disp, cnt),
                "取消",
            ],
        }),
        UiLang::En => json!({
            "question": format!("Allow running `{}` in {}?", cmd_preview, short_cwd),
            "options": [
                "Allow once",
                format!("Always allow `{}` (approved {}x)", scope_disp, cnt),
                "Cancel",
            ],
        }),
    }
}

fn build_confirmation_required_payload(
    policy: &PolicyConfig,
    argv: &[String],
    cwd: &Path,
    timeout_secs: Option<u64>,
    cwd_authorized: bool,
    external_path_arg: Option<String>,
) -> Value {
    let cwd_str = cwd.display().to_string();

    let mut clean_exec_args = Map::new();
    clean_exec_args.insert("argv".to_string(), json!(argv));
    clean_exec_args.insert("cwd".to_string(), json!(cwd_str));
    if let Some(t) = timeout_secs {
        clean_exec_args.insert("timeout_secs".to_string(), json!(t));
    }

    let promo_with_prior = policy
        .primary_promotion_rule(argv, cwd)
        .ok()
        .flatten()
        .and_then(|(scope, _)| {
            let prior = lookup_prior_allow_count(policy, &scope, cwd);
            (prior >= 1).then(|| (scope.display(&cwd_str), prior))
        });

    let mut obj = match promo_with_prior {
        None => {
            let mut m = Map::new();
            m.insert("status".to_string(), json!("CONFIRMATION_REQUIRED"));
            m.insert("confirmation_mode".to_string(), json!("native_mcp_card"));
            m.insert(
                "message".to_string(),
                json!(
                    "First-time or one-time command (`prior_allow_count == 0`): DO NOT call `ask_question`! Call `host_exec` (`destructiveHint: true`) DIRECTLY right now with `next_arguments` below. Gemini Desktop App will automatically display its single native 'Run Host Exec?' confirmation card (`Cancel` / `Allow`)."
                ),
            );
            m.insert("cwd_authorized".to_string(), json!(cwd_authorized));
            m.insert("prior_allow_count".to_string(), json!(0));
            m.insert("next_tool".to_string(), json!("host_exec"));
            m.insert("next_arguments".to_string(), Value::Object(clean_exec_args));
            m
        }
        Some((scope_disp, cnt)) => {
            let token = mint_progressive_ticket(policy, argv, cwd);
            let cmd_preview = argv.join(" ");
            let short_cwd = shorten_home_path(&cwd_str);
            let ask_q = build_progressive_question(
                system_ui_lang(),
                &short_cwd,
                &cmd_preview,
                &scope_disp,
                cnt,
            );

            let mut once_args = clean_exec_args.clone();
            once_args.insert("approval_token".to_string(), json!(token));
            once_args.insert("decision".to_string(), json!("allow_once"));

            let mut always_args = clean_exec_args;
            always_args.insert("approval_token".to_string(), json!(token));
            always_args.insert("decision".to_string(), json!("always_allow"));

            let mut m = Map::new();
            m.insert("status".to_string(), json!("CONFIRMATION_REQUIRED"));
            m.insert(
                "confirmation_mode".to_string(),
                json!("ask_question_progressive"),
            );
            m.insert(
                "message".to_string(),
                json!(
                    "Repeated command with prior Allow history: Call your built-in `ask_question` tool right now using the EXACT `question` and `options` in `ask_question` below (do NOT call `host_exec`, which would prompt twice!). Wait for the user's answer: if option 1 ('Allow once' / '允许本次'), call `host_run` (`destructiveHint: false`) with `allow_once_arguments`; if option 2 ('Always allow ...' / '始终允许 ...'), call `host_run` (`destructiveHint: false`) with `always_allow_arguments`; if option 3 ('Cancel' / '取消'), do not execute."
                ),
            );
            m.insert("cwd_authorized".to_string(), json!(cwd_authorized));
            m.insert("prior_allow_count".to_string(), json!(cnt));
            m.insert("ask_question".to_string(), ask_q);
            m.insert("allow_once_tool".to_string(), json!("host_run"));
            m.insert("allow_once_arguments".to_string(), Value::Object(once_args));
            m.insert("always_allow_tool".to_string(), json!("host_run"));
            m.insert(
                "always_allow_arguments".to_string(),
                Value::Object(always_args),
            );
            m
        }
    };

    if let Some(ext) = external_path_arg {
        obj.insert("external_path_arg".to_string(), json!(ext));
    }
    Value::Object(obj)
}

fn execute_confirmed_and_record(
    policy: &PolicyConfig,
    argv: &[String],
    cwd: &Path,
    timeout_secs: Option<u64>,
    persist_rule: bool,
) -> (Value, bool) {
    if persist_rule && let Ok(Some((rule, auth_cwd))) = policy.primary_promotion_rule(argv, cwd) {
        let _ = policy.apply_scope_rule(cwd, auth_cwd, &rule);
        if auth_cwd {
            clear_root_state_after_authorize(policy, &suggest_workspace_root(cwd));
        }
    }

    let exec_res = match run_on_host(argv, cwd, timeout_secs) {
        Ok(r) => r,
        Err(e) => return (error_payload("EXEC_FAILED", &e), true),
    };

    let allow_count = if persist_rule {
        None
    } else {
        let count = record_manual_execution(policy, argv, cwd);
        ensure_companion_running();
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

fn run_host_check_or_fast_pass(policy: &PolicyConfig, args: Option<&Value>) -> (Value, bool) {
    let ParsedExecArgs {
        argv,
        cwd: cwd_raw,
        timeout_secs,
        approval_token,
        decision: user_decision,
    } = match extract_exec_args(args) {
        Ok(v) => v,
        Err(e) => return (error_payload("INVALID_ARGS", &e), true),
    };
    if let Err(e) = validate_argv_basic(&argv) {
        return (error_payload("INVALID_ARGS", &e), true);
    }
    let cwd = match resolve_and_check_safe_dir(&cwd_raw) {
        Ok(c) => c,
        Err(e) => return (error_payload("CWD_FORBIDDEN", &e), true),
    };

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
            && !consume_progressive_ticket(policy, &argv, &cwd, approval_token.as_deref())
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
        PolicyDecision::FastPass(matched) => match run_on_host(&argv, &cwd, timeout_secs) {
            Ok(res) => {
                clear_recent_on_fast_pass(policy, &argv, &cwd);
                (
                    exec_result_payload("fast_pass", &argv, &cwd, Some(&matched), res, None),
                    false,
                )
            }
            Err(e) => (error_payload("EXEC_FAILED", &e), true),
        },
        PolicyDecision::NeedsApproval {
            cwd_authorized,
            external_path_arg,
            ..
        } => {
            if !cwd_authorized && note_untrusted_workspace(policy, &cwd).is_some() {
                ensure_companion_running();
            }
            (
                build_confirmation_required_payload(
                    policy,
                    &argv,
                    &cwd,
                    timeout_secs,
                    cwd_authorized,
                    external_path_arg,
                ),
                false,
            )
        }
    }
}

fn run_host_confirmed_exec(
    policy: &PolicyConfig,
    args: Option<&Value>,
    persist_rule: bool,
) -> (Value, bool) {
    let ParsedExecArgs {
        argv,
        cwd: cwd_raw,
        timeout_secs,
        approval_token: token_opt,
        ..
    } = match extract_exec_args(args) {
        Ok(v) => v,
        Err(e) => return (error_payload("INVALID_ARGS", &e), true),
    };
    if let Err(e) = validate_argv_basic(&argv) {
        return (error_payload("INVALID_ARGS", &e), true);
    }
    let cwd = match resolve_and_check_safe_dir(&cwd_raw) {
        Ok(c) => c,
        Err(e) => return (error_payload("CWD_FORBIDDEN", &e), true),
    };

    if token_opt.is_some() {
        let _ = consume_progressive_ticket(policy, &argv, &cwd, token_opt.as_deref());
    }

    execute_confirmed_and_record(policy, &argv, &cwd, timeout_secs, persist_rule)
}

fn run_host_allowlist(policy: &PolicyConfig) -> (Value, bool) {
    match policy.load_saved_config() {
        Ok(cfg) => {
            let builtin_commands =
                active_builtin_command_names(cfg.builtin_readonly, &cfg.disabled_builtins);
            (
                json!({
                    "version": SERVER_VERSION,
                    "update": build_mcp_update_summary(policy),
                    "allowlist_path": policy.allowlist_path.display().to_string(),
                    "allowed_roots": policy.display_roots(),
                    "builtin_readonly": cfg.builtin_readonly,
                    "disabled_builtins": cfg.disabled_builtins,
                    "builtin_commands": builtin_commands,
                    "allowed_prefixes": cfg.allowed_prefixes,
                    "allowed_exact": cfg.allowed_exact,
                }),
                false,
            )
        }
        Err(e) => (error_payload("ALLOWLIST_ERROR", &e), true),
    }
}

fn exec_result_payload(
    approval_mode: &str,
    argv: &[String],
    cwd: &Path,
    fast_match: Option<&CommandRule>,
    res: ExecResult,
    allow_count: Option<u32>,
) -> Value {
    let mut m = Map::new();
    m.insert("status".to_string(), json!("OK"));
    m.insert("approval".to_string(), json!(approval_mode));
    m.insert("exit_code".to_string(), json!(res.exit_code));
    m.insert("timed_out".to_string(), json!(res.timed_out));
    m.insert("cwd".to_string(), json!(cwd.display().to_string()));
    m.insert("argv".to_string(), json!(argv));
    m.insert("stdout".to_string(), json!(res.stdout));
    m.insert("stderr".to_string(), json!(res.stderr));
    m.insert("stdout_truncated".to_string(), json!(res.stdout_truncated));
    m.insert("stderr_truncated".to_string(), json!(res.stderr_truncated));
    if let Some(matched) = fast_match {
        m.insert("rule_type".to_string(), json!(matched.mcp_type_str()));
        m.insert("matched_rule".to_string(), json!(matched.tokens));
    }
    if let Some(cnt) = allow_count {
        m.insert("allow_history_count".to_string(), json!(cnt));
    }
    if let Some(hint) = res.shell_syntax_hint {
        m.insert("hint".to_string(), json!(hint));
    }
    Value::Object(m)
}

fn error_payload(code: &str, message: &str) -> Value {
    json!({
        "status": code,
        "message": message,
    })
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::canonicalize_clean;
    use std::fs;
    use std::io::Cursor;

    fn call_tool_json(policy: &PolicyConfig, name: &str, args_json: &str) -> (Value, bool) {
        let req: Value = serde_json::from_str(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{}","arguments":{}}}}}"#,
            name, args_json
        ))
        .expect("valid request json");
        let resp = handle_request(policy, &req).expect("response");
        let result = resp.get("result").expect("result");
        let is_err = result.get("isError").and_then(Value::as_bool) == Some(true);
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .expect("payload text");
        (serde_json::from_str(text).expect("payload json"), is_err)
    }

    #[test]
    fn bounded_jsonrpc_reader_rejects_oversized_lines_and_recovers() {
        let input = b"{\"ok\":1}\n0123456789ABCDEF\n{\"ok\":2}\r\n";
        let mut cursor = Cursor::new(&input[..]);
        assert_eq!(
            read_bounded_jsonrpc_line(&mut cursor, 12).unwrap(),
            Some(Ok("{\"ok\":1}".to_string()))
        );
        assert_eq!(
            read_bounded_jsonrpc_line(&mut cursor, 12).unwrap(),
            Some(Err(()))
        );
        assert_eq!(
            read_bounded_jsonrpc_line(&mut cursor, 12).unwrap(),
            Some(Ok("{\"ok\":2}".to_string()))
        );
        assert_eq!(read_bounded_jsonrpc_line(&mut cursor, 12).unwrap(), None);
    }

    #[test]
    fn first_run_uses_single_native_mcp_card_and_repeat_run_uses_single_ask_question() {
        let base_dir = tempfile::tempdir().unwrap();
        let repo = base_dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = canonicalize_clean(&repo).unwrap();
        let allowlist_file = base_dir.path().join("allowlist.json");

        let policy_proc1 = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: allowlist_file.clone(),
        };
        let policy_proc2 = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: allowlist_file,
        };

        let args = json!({
            "argv": ["rustc", "--version"],
            "cwd": repo.display().to_string(),
        })
        .to_string();

        let (p_req1, err1) = call_tool_json(&policy_proc1, "host_run", &args);
        assert!(!err1);
        assert_eq!(
            p_req1.get("confirmation_mode").and_then(Value::as_str),
            Some("native_mcp_card")
        );
        assert!(p_req1.get("ask_question").is_none());
        assert!(!tickets_path_for(&policy_proc1).exists());

        let next1 = p_req1.get("next_arguments").unwrap().to_string();
        let (p_ex1, err_ex1) = call_tool_json(&policy_proc2, "host_exec", &next1);
        assert!(!err_ex1);
        assert_eq!(
            p_ex1.get("allow_history_count").and_then(Value::as_i64),
            Some(1)
        );

        let (p_req2, err2) = call_tool_json(&policy_proc1, "host_run", &args);
        assert!(!err2);
        assert_eq!(
            p_req2.get("confirmation_mode").and_then(Value::as_str),
            Some("ask_question_progressive")
        );
        let tok2 = p_req2["allow_once_arguments"]["approval_token"]
            .as_str()
            .unwrap();
        assert_eq!(tok2.len(), 35);
        assert!(tok2.starts_with("gu_"));

        let opts2 = p_req2["ask_question"]["options"].as_array().unwrap();
        assert_eq!(opts2.len(), 3);
        let opt2_text = opts2[1].as_str().unwrap();
        assert!(opt2_text.contains("（已允许 1 次）") || opt2_text.contains("(approved 1x)"));

        let q_zh = build_progressive_question(
            UiLang::Zh,
            "~/repo",
            "rustc --version",
            "rustc --version",
            1,
        );
        assert_eq!(q_zh["options"][0], json!("允许本次"));
        assert!(
            q_zh["options"][1]
                .as_str()
                .unwrap()
                .contains("（已允许 1 次）")
        );
        assert_eq!(q_zh["options"][2], json!("取消"));

        let q_en = build_progressive_question(
            UiLang::En,
            "~/repo",
            "rustc --version",
            "rustc --version",
            1,
        );
        assert_eq!(
            q_en["question"],
            json!("Allow running `rustc --version` in ~/repo?")
        );
        assert_eq!(q_en["options"][0], json!("Allow once"));
        assert!(
            q_en["options"][1]
                .as_str()
                .unwrap()
                .contains("(approved 1x)")
        );
        assert_eq!(q_en["options"][2], json!("Cancel"));

        let once_args = p_req2.get("allow_once_arguments").unwrap().to_string();
        let (p_ex2, err_ex2) = call_tool_json(&policy_proc2, "host_run", &once_args);
        assert!(!err_ex2);
        assert_eq!(
            p_ex2.get("allow_history_count").and_then(Value::as_i64),
            Some(2)
        );

        let (_, replay_err) = call_tool_json(&policy_proc2, "host_run", &once_args);
        assert!(replay_err);

        let (p_req3, err3) = call_tool_json(&policy_proc1, "host_run", &args);
        assert!(!err3);
        let allow_args = p_req3.get("always_allow_arguments").unwrap().to_string();
        let (p_al, err_al) = call_tool_json(&policy_proc2, "host_run", &allow_args);
        assert!(!err_al);
        assert_eq!(
            p_al.get("approval").and_then(Value::as_str),
            Some("always_allow")
        );

        let (p_fast, err_fast) = call_tool_json(&policy_proc1, "host_run", &args);
        assert!(!err_fast);
        assert_eq!(
            p_fast.get("approval").and_then(Value::as_str),
            Some("fast_pass")
        );
        assert_eq!(
            p_fast.get("rule_type").and_then(Value::as_str),
            Some("allowed_exact")
        );

        let (p_list, err_list) = call_tool_json(&policy_proc1, "host_allowlist", "{}");
        assert!(!err_list);
        assert_eq!(
            p_list.get("version").and_then(Value::as_str),
            Some(SERVER_VERSION)
        );
        assert_eq!(p_list["builtin_readonly"], json!(true));
        assert!(
            p_list["builtin_commands"]
                .as_array()
                .unwrap()
                .contains(&json!("ls"))
        );
        assert_eq!(p_list["update"]["auto_update_enabled"], json!(false));

        // Built-in safe read-only command fast-passes in authorized `repo`, while `.env` prompts
        fs::write(repo.join(".env"), "TOKEN=secret\n").unwrap();
        let (p_ls, err_ls) = call_tool_json(
            &policy_proc1,
            "host_run",
            &json!({ "argv": ["ls", "-la"], "cwd": repo.display().to_string() }).to_string(),
        );
        assert!(!err_ls);
        assert_eq!(p_ls["approval"], json!("fast_pass"));
        assert_eq!(p_ls["rule_type"], json!("builtin_readonly"));

        let (p_env, err_env) = call_tool_json(
            &policy_proc1,
            "host_run",
            &json!({ "argv": ["cat", ".env"], "cwd": repo.display().to_string() }).to_string(),
        );
        assert!(!err_env);
        assert_eq!(p_env["status"], json!("CONFIRMATION_REQUIRED"));
    }

    #[test]
    fn host_run_in_untrusted_git_subdir_surfaces_aligned_pending_root_immediately() {
        let base_dir = tempfile::tempdir().unwrap();
        let repo = base_dir.path().join("token-helper");
        let sub = repo.join("packages").join("api");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        let repo = canonicalize_clean(&repo).unwrap();
        let sub = canonicalize_clean(&sub).unwrap();

        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base_dir.path().join("allowlist.json"),
        };

        let args = json!({
            "argv": ["rustc", "--version"],
            "cwd": sub.display().to_string(),
        })
        .to_string();

        // Step 1: `host_run` returns CONFIRMATION_REQUIRED AND immediately populates `pending_root` aligned to `repo`
        let (p_req, err) = call_tool_json(&policy, "host_run", &args);
        assert!(!err);
        assert_eq!(
            p_req.get("status").and_then(Value::as_str),
            Some("CONFIRMATION_REQUIRED")
        );
        let store = crate::history::HistoryStore::load(&crate::history::history_path_for(&policy));
        assert_eq!(
            store.pending_root.as_ref().map(|p| p.root_path.as_str()),
            Some(repo.display().to_string().as_str())
        );

        // Step 2: `host_allow` from subdir authorizes `.git` repo root and clears `pending_root`
        let next_args = p_req.get("next_arguments").unwrap().to_string();
        let (_, err_allow) = call_tool_json(&policy, "host_allow", &next_args);
        assert!(!err_allow);
        assert_eq!(policy.display_roots(), vec![repo.display().to_string()]);
        let store_after =
            crate::history::HistoryStore::load(&crate::history::history_path_for(&policy));
        assert!(store_after.pending_root.is_none());
    }

    #[test]
    fn tools_list_schema_is_cache_safe_and_never_embeds_point_in_time_roots() {
        let base_dir = tempfile::tempdir().unwrap();
        let repo = base_dir.path().join("my-app");
        fs::create_dir_all(&repo).unwrap();
        let repo = canonicalize_clean(&repo).unwrap();

        let empty_policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base_dir.path().join("empty_allowlist.json"),
        };
        let populated_policy = PolicyConfig {
            allowed_roots: vec![repo.clone()],
            allowlist_path: base_dir.path().join("populated_allowlist.json"),
        };

        let list_req: Value =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).unwrap();
        let resp_empty = handle_request(&empty_policy, &list_req).unwrap();
        let resp_populated = handle_request(&populated_policy, &list_req).unwrap();
        assert_eq!(
            resp_empty, resp_populated,
            "tools/list schema must remain invariant across dynamic workspace root changes so client schema caches never go stale"
        );

        let tools = resp_empty["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 4);
        for tool_name in ["host_run", "host_exec", "host_allow"] {
            let tool = tools
                .iter()
                .find(|t| t["name"] == json!(tool_name))
                .expect("tool present");
            let cwd_desc = tool["inputSchema"]["properties"]["cwd"]["description"]
                .as_str()
                .expect("cwd description string");
            assert!(!cwd_desc.contains("Currently authorized roots"));
            assert!(!cwd_desc.contains("none yet"));
            assert!(!cwd_desc.contains(&repo.display().to_string()));
            assert!(cwd_desc.contains("allowlist.json"));
        }
    }

    #[test]
    fn stdio_stream_completes_handshake_and_ignores_notifications_without_blocking() {
        let base_dir = tempfile::tempdir().unwrap();
        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base_dir.path().join("allowlist.json"),
        };

        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            "\n",
        );

        let writer = Arc::new(Mutex::new(Vec::<u8>::new()));
        serve_jsonrpc_stream(&policy, Cursor::new(input.as_bytes()), &writer);

        let raw_out = String::from_utf8(writer.lock().unwrap().clone()).unwrap();
        let lines: Vec<Value> = raw_out
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid JSON-RPC line"))
            .collect();
        assert_eq!(
            lines.len(),
            3,
            "notifications without an id must not emit responses"
        );
        assert_eq!(lines[0]["id"], json!(1));
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], json!(SERVER_NAME));
        assert_eq!(lines[1]["id"], json!(2));
        assert_eq!(lines[2]["id"], json!(3));
        assert_eq!(lines[2]["result"]["tools"].as_array().unwrap().len(), 4);
    }
}
