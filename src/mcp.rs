//! MCP stdio JSON-RPC 2.0 server tailored for Gemini App on macOS & Windows.
//! Exposes a minimal 2-tool surface (`host_run` + `host_allowlist`) backed by a
//! bottom-positioned, draggable, position-remembering native 3-button approval bar.

use crate::dialog::{self, ApprovalRequest, UserChoice};
use crate::exec;
use crate::json::{self, JsonValue};
use crate::policy::{self, FastPassMatch, PolicyConfig, PolicyDecision};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

type SharedApprovalResult = Arc<(Mutex<Option<(JsonValue, bool)>>, Condvar)>;
type InFlightKey = (Vec<String>, PathBuf);

fn in_flight_approvals() -> &'static Mutex<HashMap<InFlightKey, SharedApprovalResult>> {
    static MAP: OnceLock<Mutex<HashMap<InFlightKey, SharedApprovalResult>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

const SERVER_NAME: &str = "gemini-unbox";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const SERVER_INSTRUCTIONS: &str = "gemini-unbox executes CLI commands, build/test workflows, system utilities, and network operations on the real macOS/Windows host (real $HOME/USERPROFILE, full toolchain PATH, live OS Keychain/SSH credentials, and live network) instead of Gemini App's restricted sandbox. Zero-assumption policy: no directories or commands are pre-authorized without user consent. Send host commands one at a time to host_run(argv, cwd). If already authorized in allowlist.json, host_run executes immediately with 0 popups; otherwise gemini-unbox opens a compact, draggable approval bar anchored to Gemini App (Allow Once / Always Allow / Cancel) and returns the execution result in a single step.";

pub fn run_stdio_server(policy: PolicyConfig) {
    let (install_dir, _) = crate::installer::default_install_dir();
    crate::installer::cleanup_stale_old_binaries(&install_dir);

    #[cfg(target_os = "macos")]
    thread::spawn(|| {
        if let Some((_, daemon_ver)) = crate::runner::ping_daemon()
            && daemon_ver != SERVER_VERSION
        {
            let _ = crate::runner::reload_running_daemon();
        }
    });

    let stdin = io::stdin();
    let writer = Arc::new(Mutex::new(io::BufWriter::new(io::stdout())));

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
        thread::spawn(move || {
            if let Some(resp) = handle_request(&policy_clone, &req)
                && let Ok(mut out) = writer_clone.lock()
            {
                let _ = write_response(&mut *out, &resp);
            }
        });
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

fn build_tools_list(policy: &PolicyConfig) -> JsonValue {
    let roots = policy.display_roots();
    let roots_display = if roots.is_empty() {
        "none yet — user approves per project folder via bottom bar".to_string()
    } else {
        roots.join(", ")
    };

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

    JsonValue::Array(vec![
        JsonValue::obj(vec![
            ("name", JsonValue::str("host_run")),
            (
                "description",
                JsonValue::str(
                    "Run any CLI command, build/test workflow, or network tool on the real host (full PATH, live OS Keychain/SSH credentials, live network). Executes immediately if authorized in allowlist.json; otherwise opens gemini-unbox's draggable bottom approval bar (Always Allow / Allow Once / Cancel) and returns stdout/stderr in one step.",
                ),
            ),
            (
                "inputSchema",
                JsonValue::obj(vec![
                    ("type", JsonValue::str("object")),
                    (
                        "properties",
                        JsonValue::obj(vec![
                            ("argv", argv_schema),
                            ("cwd", cwd_schema),
                            ("timeout_secs", timeout_schema),
                        ]),
                    ),
                    (
                        "required",
                        JsonValue::Array(vec![JsonValue::str("argv"), JsonValue::str("cwd")]),
                    ),
                ]),
            ),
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
            ("name", JsonValue::str("host_allowlist")),
            (
                "description",
                JsonValue::str(
                    "Inspect currently authorized workspace directories and user-approved command rules in allowlist.json.",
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
        "host_run" | "host_try" | "host_exec" => run_host_run(policy, args),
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

fn extract_exec_args(
    args: Option<&JsonValue>,
) -> Result<(Vec<String>, String, Option<u64>), String> {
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
    Ok((argv, cwd, timeout_secs))
}

fn run_host_run(policy: &PolicyConfig, args: Option<&JsonValue>) -> (JsonValue, bool) {
    let (argv, cwd_raw, timeout_secs) = match extract_exec_args(args) {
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

    let decision = match policy.evaluate_command(&argv, &cwd) {
        Ok(d) => d,
        Err(e) => return (error_payload("ALLOWLIST_ERROR", &e), true),
    };

    match decision {
        PolicyDecision::FastPass(matched) => match exec::run_command(&argv, &cwd, timeout_secs) {
            Ok(res) => (
                exec_result_payload("fast_pass", &argv, &cwd, Some(&matched), res),
                false,
            ),
            Err(e) => (error_payload("EXEC_FAILED", &e), true),
        },
        PolicyDecision::NeedsApproval {
            cwd_authorized,
            cmd_already_covered,
            external_path_arg,
        } => {
            let key = (argv.clone(), cwd.clone());
            let (slot, is_leader) = {
                let mut map = in_flight_approvals()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = map.get(&key) {
                    (Arc::clone(existing), false)
                } else {
                    let created = Arc::new((Mutex::new(None), Condvar::new()));
                    map.insert(key.clone(), Arc::clone(&created));
                    (created, true)
                }
            };

            // Coalesce duplicate retries onto the already-open persistent approval window
            if !is_leader {
                let (lock, cvar) = &*slot;
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                while guard.is_none() {
                    guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                return guard.clone().unwrap();
            }

            let scope_options = policy::build_scope_options(
                &argv,
                cwd_authorized,
                cmd_already_covered,
                external_path_arg.is_some(),
            );
            let scope_labels = scope_options.iter().map(|o| o.label.clone()).collect();
            let req = ApprovalRequest {
                argv: argv.clone(),
                cwd: cwd.display().to_string(),
                cwd_authorized,
                external_path_arg,
                scope_labels,
            };

            let result = match dialog::prompt_approval(&req) {
                Err(e) => (error_payload("APPROVAL_UI_ERROR", &e), true),
                Ok(outcome) => match outcome.choice {
                    UserChoice::Cancel => (
                        error_payload(
                            "DENIED_BY_USER",
                            "Command execution was canceled by the user.",
                        ),
                        true,
                    ),
                    UserChoice::AllowOnce => match exec::run_command(&argv, &cwd, timeout_secs) {
                        Ok(res) => (
                            exec_result_payload("allow_once", &argv, &cwd, None, res),
                            false,
                        ),
                        Err(e) => (error_payload("EXEC_FAILED", &e), true),
                    },
                    UserChoice::AlwaysAllow => {
                        if scope_options.is_empty() || policy::is_script_or_shell_argv(&argv) {
                            match exec::run_command(&argv, &cwd, timeout_secs) {
                                Ok(res) => (
                                    exec_result_payload("allow_once", &argv, &cwd, None, res),
                                    false,
                                ),
                                Err(e) => (error_payload("EXEC_FAILED", &e), true),
                            }
                        } else if let Some(selected) = scope_options
                            .get(outcome.scope_index)
                            .or_else(|| scope_options.first())
                            && let Err(e) =
                                policy.apply_scope_rule(&cwd, !cwd_authorized, &selected.rule)
                        {
                            (error_payload("ALLOWLIST_SAVE_ERROR", &e), true)
                        } else {
                            match exec::run_command(&argv, &cwd, timeout_secs) {
                                Ok(res) => (
                                    exec_result_payload("always_allow", &argv, &cwd, None, res),
                                    false,
                                ),
                                Err(e) => (error_payload("EXEC_FAILED", &e), true),
                            }
                        }
                    }
                },
            };

            {
                let mut map = in_flight_approvals()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                map.remove(&key);
            }
            let (lock, cvar) = &*slot;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(result.clone());
            cvar.notify_all();
            result
        }
    }
}

fn run_host_allowlist(policy: &PolicyConfig) -> (JsonValue, bool) {
    match policy.load_saved_config() {
        Ok(cfg) => (
            JsonValue::obj(vec![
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
    cwd: &std::path::Path,
    fast_match: Option<&FastPassMatch>,
    res: exec::ExecResult,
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
    use crate::policy::{ScopeRule, clean_canonical_path};
    use std::env;
    use std::fs;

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
    fn tools_list_exposes_minimal_two_tools_and_fast_pass_works() {
        let base_dir = env::temp_dir().join(format!("gemini_unbox_mcp_{}", std::process::id()));
        let repo = base_dir.join("repo");
        let _ = fs::create_dir_all(&repo);
        let repo = clean_canonical_path(fs::canonicalize(&repo).unwrap());
        let allowlist_file = base_dir.join("allowlist.json");
        let _ = fs::remove_file(&allowlist_file);

        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: allowlist_file,
        };

        // Check tools/list exposes exactly 2 tools: host_run & host_allowlist
        let list_req = json::parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).unwrap();
        let list_resp = handle_request(&policy, &list_req).unwrap();
        let tools = list_resp
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(|t| t.as_array())
            .unwrap();
        assert_eq!(tools.len(), 2);

        // Sensitive/broad paths like $HOME are blocked before any dialog!
        let home_json =
            JsonValue::str(policy::user_home_dir().display().to_string()).to_json_string();
        let (p_err, is_err) = call_tool_json(
            &policy,
            "host_run",
            &format!(r#"{{"argv":["rustc","--version"],"cwd":{}}}"#, home_json),
        );
        assert!(is_err);
        assert_eq!(
            p_err.get("status").and_then(|v| v.as_str()),
            Some("CWD_FORBIDDEN")
        );

        // Once authorized in allowlist.json, host_run executes immediately with 0 popups!
        policy
            .apply_scope_rule(
                &repo,
                true,
                &ScopeRule::Exact(vec!["rustc".to_string(), "--version".to_string()]),
            )
            .unwrap();
        let repo_json = JsonValue::str(repo.display().to_string()).to_json_string();
        let (p_ok, is_err2) = call_tool_json(
            &policy,
            "host_run",
            &format!(r#"{{"argv":["rustc","--version"],"cwd":{}}}"#, repo_json),
        );
        assert!(!is_err2);
        assert_eq!(p_ok.get("status").and_then(|v| v.as_str()), Some("OK"));
        assert_eq!(
            p_ok.get("approval").and_then(|v| v.as_str()),
            Some("fast_pass")
        );

        let _ = fs::remove_dir_all(&base_dir);
    }
}
