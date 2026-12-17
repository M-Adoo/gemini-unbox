//! Layer 4: CLI argument parsing (`lexopt`) & top-down orchestration of all subcommands.
//!
//! Coordinates pure `L2` outcomes (`UpdateTickOutcome`, `ManualUpdateOutcome`) with `L3`
//! platform services (`runner`, `ui`) so lower layers remain 100% acyclic.

use crate::env_bridge::{EnvBridge, default_env_bridge_path, mask_secret};
use crate::exec;
use crate::fs_store::{now_unix_secs, sha256_file_hex};
use crate::i18n::{parse_lang_tag, system_ui_lang_with_source};
use crate::installer::{
    cleanup_default_install_dir, cleanup_stale_old_binaries, install_binary_atomically,
};
use crate::mcp;
use crate::paths::{canonicalize_clean, default_install_dir, expand_tilde, installed_binary_name};
use crate::policy::{BUILTIN_READONLY_SPECS, PolicyConfig, RuleKind, active_builtin_command_names};
use crate::prompts::RECOMMENDED_DESCRIPTION;
use crate::runner;
use crate::ui;
use crate::update::{
    self, AutoUpdateCmd, ManualUpdateOutcome, UpdateOptions, UpdateState, UpdateTickOutcome,
};
use lexopt::prelude::*;
use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::PathBuf;

enum RootAction {
    List,
    Add(String),
    Remove(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuiltinAction {
    Status,
    On,
    Off,
    Reset,
}

enum UiCmd {
    Status,
    Show,
    Hide,
    Reset,
    Lang(Option<String>),
    Toast,
}

enum EnvAction {
    List,
    Set {
        key: String,
        value: String,
        scope_prog: Option<String>,
    },
    Unset {
        key: String,
        scope_prog: Option<String>,
    },
}

enum Subcommand {
    RunServer {
        force_stdio: bool,
    },
    RunnerDaemon,
    RebootstrapAgent,
    Companion,
    UpdateTick,
    ToastNotify {
        title: String,
        body: String,
        action_update: bool,
    },
    Install,
    Update(UpdateOptions),
    Uninstall,
    Setup,
    CopyDesc,
    Doctor,
    List,
    Builtin(BuiltinAction),
    Allow {
        tokens: Vec<String>,
        exact: bool,
    },
    Revoke(Vec<String>),
    Root(RootAction),
    Ui(UiCmd),
    Env(EnvAction),
}

pub fn run() {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let (cli_roots, cli_allowlist, subcmd) = match parse_cli(&raw_args) {
        Ok(v) => v,
        Err(msg) => {
            cleanup_default_install_dir();
            eprintln!("Error: {}\n\nRun 'gemini-unbox --help' for usage.", msg);
            std::process::exit(2);
        }
    };

    let policy = PolicyConfig::from_env_and_overrides(&cli_roots, cli_allowlist);

    if let Subcommand::RunServer { force_stdio } = subcmd {
        if !force_stdio && io::stdin().is_terminal() {
            cleanup_default_install_dir();
            print_interactive_welcome(&policy, &cli_roots);
            return;
        }
        mcp::run_stdio_server(policy);
        return;
    }

    cleanup_default_install_dir();

    match subcmd {
        Subcommand::RunServer { .. } => unreachable!(),
        Subcommand::RunnerDaemon => {
            #[cfg(target_os = "macos")]
            if let Err(e) = runner::run_daemon_loop() {
                eprintln!("Runner daemon error: {}", e);
                std::process::exit(1);
            }
            #[cfg(not(target_os = "macos"))]
            {
                eprintln!("--runner-daemon is only used on macOS.");
                std::process::exit(1);
            }
        }
        Subcommand::RebootstrapAgent => {
            #[cfg(target_os = "macos")]
            if let Err(e) = runner::run_detached_rebootstrap() {
                eprintln!("LaunchAgent re-bootstrap error: {}", e);
                std::process::exit(1);
            }
            #[cfg(not(target_os = "macos"))]
            {
                eprintln!("--rebootstrap-agent is only used on macOS.");
                std::process::exit(1);
            }
        }
        Subcommand::Companion => {
            if let Err(e) = ui::run_companion_process(&policy) {
                eprintln!("Companion UI error: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::UpdateTick => {
            cmd_update_tick();
        }
        Subcommand::ToastNotify {
            title,
            body,
            action_update,
        } => {
            let _ = ui::run_toast_process(&title, &body, action_update);
        }
        Subcommand::Install => {
            if let Err(e) = cmd_install(&policy, &cli_roots) {
                eprintln!("Install failed: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::Update(opts) => {
            if let Err(e) = cmd_update(&opts) {
                eprintln!("Update failed: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::Uninstall => {
            if let Err(e) = cmd_uninstall() {
                eprintln!("Uninstall failed: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::Setup => {
            if let Err(e) = cmd_setup(&policy, &cli_roots, None) {
                eprintln!("Setup failed: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::CopyDesc => {
            let copied = try_copy_to_clipboard(RECOMMENDED_DESCRIPTION);
            println!("{}", RECOMMENDED_DESCRIPTION);
            if copied {
                eprintln!("\n(Copied recommended Description to clipboard!)");
            }
        }
        Subcommand::Doctor => {
            cmd_doctor(&policy);
        }
        Subcommand::List => {
            if let Err(e) = cmd_list(&policy) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::Builtin(action) => {
            if let Err(e) = cmd_builtin(&policy, action) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::Allow { tokens, exact } => {
            let kind = if exact {
                RuleKind::Exact
            } else {
                RuleKind::Prefix
            };
            match policy.add_allowlist_rule(kind, &tokens) {
                Ok((true, canon)) => println!(
                    "Added {} {:?} to {}",
                    if exact { "exact rule" } else { "prefix" },
                    canon,
                    policy.allowlist_path.display()
                ),
                Ok((false, canon)) => println!(
                    "Rule {:?} is already present in {}",
                    canon,
                    policy.allowlist_path.display()
                ),
                Err(e) => {
                    eprintln!("Error: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Subcommand::Revoke(tokens) => {
            if let Err(e) = cmd_revoke(&policy, &tokens) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::Root(action) => {
            if let Err(e) = cmd_root(&policy, action) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::Ui(action) => {
            if let Err(e) = cmd_ui(&policy, action) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Subcommand::Env(action) => {
            if let Err(e) = cmd_env(action) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
    }
}

fn cmd_revoke(policy: &PolicyConfig, tokens: &[String]) -> Result<(), String> {
    let removed_custom = policy.remove_allowlist_any(tokens)?;
    let (builtin_on, _) = policy.builtin_readonly_status();
    let muted_builtin = if builtin_on {
        policy.disable_builtin_rule(tokens)?
    } else {
        None
    };

    if removed_custom {
        println!(
            "Removed {:?} from {}",
            tokens,
            policy.allowlist_path.display()
        );
    }
    if let Some((newly_muted, canon)) = muted_builtin {
        if newly_muted {
            println!(
                "Disabled built-in read-only rule {:?} in {} (restore anytime with 'gemini-unbox builtin reset')",
                canon,
                policy.allowlist_path.display()
            );
        } else if !removed_custom {
            println!(
                "Built-in read-only rule {:?} is already disabled in {}",
                canon,
                policy.allowlist_path.display()
            );
        }
    } else if !removed_custom {
        println!(
            "Rule {:?} was not found in {}",
            tokens,
            policy.allowlist_path.display()
        );
    }
    Ok(())
}

fn cmd_builtin(policy: &PolicyConfig, action: BuiltinAction) -> Result<(), String> {
    match action {
        BuiltinAction::Status => {
            let (enabled, disabled) = policy.builtin_readonly_status();
            let active = active_builtin_command_names(enabled, &disabled);
            println!(
                "Built-in Safe Read-Only Layer : {}",
                if enabled {
                    format!(
                        "ENABLED ({} of {} commands active inside authorized workspace roots)",
                        active.len(),
                        BUILTIN_READONLY_SPECS.len()
                    )
                } else {
                    "DISABLED (all read-only commands require manual approval or explicit allowlist rules)".to_string()
                }
            );
            println!(
                "Config file                   : {}",
                policy.allowlist_path.display()
            );
            if !disabled.is_empty() {
                let muted: Vec<String> = disabled.iter().map(|d| d.join(" ")).collect();
                println!("Muted built-in rules          : {}", muted.join(", "));
            }
            if enabled {
                println!(
                    "\nActive built-in commands (enforcing workspace boundary, FlagGuard & secret-file guard):\n  {}",
                    active.join(", ")
                );
            }
            println!(
                "\nManage anytime: gemini-unbox builtin [status | on | off | reset] (or via ◆ Unbox -> Allowlist)"
            );
            Ok(())
        }
        BuiltinAction::On => {
            let _ = policy.set_builtin_readonly(true)?;
            println!(
                "Built-in Safe Read-Only Layer: ENABLED in {}",
                policy.allowlist_path.display()
            );
            Ok(())
        }
        BuiltinAction::Off => {
            let _ = policy.set_builtin_readonly(false)?;
            println!(
                "Built-in Safe Read-Only Layer: DISABLED in {}",
                policy.allowlist_path.display()
            );
            Ok(())
        }
        BuiltinAction::Reset => {
            let _ = policy.reset_builtin_readonly()?;
            println!(
                "Built-in Safe Read-Only Layer: RESET to defaults (enabled, 0 muted commands) in {}",
                policy.allowlist_path.display()
            );
            Ok(())
        }
    }
}

fn cmd_update_tick() {
    let Ok(outcome) = update::run_background_update_tick() else {
        return;
    };
    match outcome {
        UpdateTickOutcome::NoAction => {}
        UpdateTickOutcome::UpdateAvailable {
            current_ver,
            latest_ver,
            should_notify_toast,
        } => {
            runner::ensure_companion_running();
            if should_notify_toast {
                ui::notify_update_available(&current_ver, &latest_ver);
            }
        }
        UpdateTickOutcome::AutoUpdated {
            previous_ver,
            installed_ver,
            binary_path,
            is_custom_dir,
        } => {
            runner::reload_after_binary_update(&binary_path, is_custom_dir, true);
            ui::notify_update_installed(&previous_ver, &installed_ver, true);
        }
    }
}

fn cmd_update(opts: &UpdateOptions) -> Result<(), String> {
    let res = update::run_manual_update(opts);
    if opts.from_ui
        && let Err(ref err) = res
    {
        update::record_last_update_error(err);
        ui::notify_update_failed(err);
    }
    let outcome = res?;

    match outcome {
        ManualUpdateOutcome::AutoModeChanged { cmd, state } => {
            print_auto_mode_outcome(cmd, &state);
        }
        ManualUpdateOutcome::CheckedOnly {
            current_ver,
            latest_ver,
            update_available,
            auto_enabled,
        } if !opts.from_ui => {
            let mode_note = if auto_enabled {
                "auto-update: ON"
            } else {
                "auto-update: OFF (check & notify every 12h)"
            };
            if update_available {
                println!(
                    "Update available: gemini-unbox v{} -> v{} ({})",
                    current_ver, latest_ver, mode_note
                );
                println!("Run 'gemini-unbox update' to verify SHA-256 and install.");
            } else {
                println!(
                    "gemini-unbox v{} is up to date (latest release: v{}, {}).",
                    current_ver, latest_ver, mode_note
                );
            }
        }
        ManualUpdateOutcome::CheckedOnly { .. } => {}
        ManualUpdateOutcome::AlreadyUpToDate {
            current_ver,
            latest_ver,
        } => {
            if !opts.from_ui {
                println!(
                    "gemini-unbox v{} is already up to date (latest release: v{}).",
                    current_ver, latest_ver
                );
            }
            #[cfg(target_os = "macos")]
            if let Some((_, daemon_ver)) = runner::ping_daemon()
                && daemon_ver != current_ver
                && let Some(session) = runner::reload_running_daemon()
                && !opts.from_ui
            {
                println!(
                    "Reloaded macOS Aqua LaunchAgent to match v{} (session: {}).",
                    current_ver, session
                );
            }
        }
        ManualUpdateOutcome::Updated {
            previous_ver,
            installed_ver,
            binary_path,
            is_custom_dir,
        } => {
            if !opts.from_ui {
                println!(
                    "Updated gemini-unbox v{} -> v{} at {}",
                    previous_ver,
                    installed_ver,
                    binary_path.display()
                );
            }
            runner::reload_after_binary_update(&binary_path, is_custom_dir, opts.from_ui);
            if opts.from_ui {
                ui::notify_update_installed(&previous_ver, &installed_ver, false);
            } else {
                println!(
                    "Note: Companion UI & Aqua runner reloaded live (start a new Task in Gemini App only if MCP tool schemas changed)."
                );
            }
        }
    }
    Ok(())
}

fn print_auto_mode_outcome(cmd: AutoUpdateCmd, st: &UpdateState) {
    let current_ver = env!("CARGO_PKG_VERSION");
    match cmd {
        AutoUpdateCmd::Enable => {
            println!(
                "Auto-update: ENABLED (saved to {})",
                update::update_state_path().display()
            );
            println!(
                "gemini-unbox will check GitHub Releases every 12 hours and automatically install SHA-256 verified updates."
            );
            if let Some(upg) = st.available_upgrade(current_ver) {
                println!(
                    "Tip: Release v{} is already available — run 'gemini-unbox update' to install immediately.",
                    upg
                );
            }
        }
        AutoUpdateCmd::Disable => {
            println!(
                "Auto-update: DISABLED / check-only (default, saved to {})",
                update::update_state_path().display()
            );
            println!(
                "gemini-unbox will check every 12 hours and notify you via the ◆ Unbox capsule dot and a focus-safe toast without replacing the binary automatically."
            );
        }
        AutoUpdateCmd::Status => {
            let auto_on = update::effective_auto_update_enabled(st);
            println!("Current version : v{}", current_ver);
            println!(
                "Auto-update     : {}",
                if auto_on {
                    "ON (checks every 12h & installs SHA-256 verified updates automatically)"
                } else if st.check_enabled && !update::is_env_check_disabled() {
                    "OFF (default — checks every 12h, notifies via ◆ Unbox capsule dot & toast)"
                } else {
                    "DISABLED (background checks turned off)"
                }
            );
            println!(
                "State file      : {}",
                update::update_state_path().display()
            );
            if st.last_check_secs == 0 {
                println!("Last check      : never");
            } else {
                let ago_mins = now_unix_secs().saturating_sub(st.last_check_secs) / 60;
                println!(
                    "Last check      : {} min(s) ago ({})",
                    ago_mins,
                    if st.last_check_ok { "OK" } else { "failed" }
                );
            }
            match st.latest_version.as_deref() {
                Some(latest) => match st.available_upgrade(current_ver) {
                    Some(upg) => println!(
                        "Latest release  : v{} (UPDATE AVAILABLE — run 'gemini-unbox update')",
                        upg
                    ),
                    None => println!("Latest release  : v{} (up to date)", latest),
                },
                None => println!("Latest release  : unknown (run 'gemini-unbox update --check')"),
            }
        }
    }
}

fn parse_cli(args: &[String]) -> Result<(Vec<PathBuf>, Option<PathBuf>, Subcommand), String> {
    let mut roots = Vec::new();
    let mut allowlist_path = None;
    let mut force_stdio = false;
    let mut parser = lexopt::Parser::from_args(args);

    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Short('V') | Long("version") => {
                println!("gemini-unbox {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            Short('h') | Long("help") => {
                print_help();
                std::process::exit(0);
            }
            Long("stdio") => force_stdio = true,
            Long("runner-daemon") => {
                return Ok((roots, allowlist_path, Subcommand::RunnerDaemon));
            }
            Long("rebootstrap-agent") => {
                return Ok((roots, allowlist_path, Subcommand::RebootstrapAgent));
            }
            Long("companion") => {
                return Ok((roots, allowlist_path, Subcommand::Companion));
            }
            Long("update-tick") => {
                return Ok((roots, allowlist_path, Subcommand::UpdateTick));
            }
            Long("toast-notify") => {
                let rest: Vec<String> = parser
                    .raw_args()
                    .map_err(|e| e.to_string())?
                    .map(|os| os.to_string_lossy().into_owned())
                    .collect();
                let title = rest
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "gemini-unbox".to_string());
                let body = rest.get(1).cloned().unwrap_or_default();
                let action_update = rest.iter().skip(2).any(|a| a == "--action-update");
                return Ok((
                    roots,
                    allowlist_path,
                    Subcommand::ToastNotify {
                        title,
                        body,
                        action_update,
                    },
                ));
            }
            Long("root") => {
                let val = parser
                    .value()
                    .map_err(|_| "missing directory path after --root".to_string())?
                    .string()
                    .map_err(|e| e.to_string())?;
                if val.trim().is_empty() {
                    return Err("empty path in --root".to_string());
                }
                roots.push(expand_tilde(&val));
            }
            Long("allowlist") => {
                let val = parser
                    .value()
                    .map_err(|_| "missing file path after --allowlist".to_string())?
                    .string()
                    .map_err(|e| e.to_string())?;
                if val.trim().is_empty() {
                    return Err("empty path in --allowlist".to_string());
                }
                allowlist_path = Some(expand_tilde(&val));
            }
            Value(val) => {
                let sub = val.string().map_err(|e| e.to_string())?;
                let tail: Vec<String> = parser
                    .raw_args()
                    .map_err(|e| e.to_string())?
                    .map(|os| os.to_string_lossy().into_owned())
                    .collect();
                return parse_subcommand(&sub, &tail, roots, allowlist_path);
            }
            other => return Err(other.unexpected().to_string()),
        }
    }

    Ok((roots, allowlist_path, Subcommand::RunServer { force_stdio }))
}

fn parse_subcommand(
    sub: &str,
    tail: &[String],
    mut roots: Vec<PathBuf>,
    mut allowlist_path: Option<PathBuf>,
) -> Result<(Vec<PathBuf>, Option<PathBuf>, Subcommand), String> {
    match sub {
        "help" => {
            print_help();
            std::process::exit(0);
        }
        "install" => {
            parse_global_tail_flags(tail, &mut roots, &mut allowlist_path)?;
            Ok((roots, allowlist_path, Subcommand::Install))
        }
        "update" | "upgrade" => {
            let opts = parse_update_args(tail)?;
            Ok((roots, allowlist_path, Subcommand::Update(opts)))
        }
        "uninstall" => Ok((roots, allowlist_path, Subcommand::Uninstall)),
        "setup" => {
            parse_global_tail_flags(tail, &mut roots, &mut allowlist_path)?;
            Ok((roots, allowlist_path, Subcommand::Setup))
        }
        "copy-desc" => Ok((roots, allowlist_path, Subcommand::CopyDesc)),
        "doctor" => {
            parse_global_tail_flags(tail, &mut roots, &mut allowlist_path)?;
            Ok((roots, allowlist_path, Subcommand::Doctor))
        }
        "list" | "ls" => {
            parse_global_tail_flags(tail, &mut roots, &mut allowlist_path)?;
            Ok((roots, allowlist_path, Subcommand::List))
        }
        "builtin" | "readonly" => {
            let act_raw = tail.first().map(|s| s.trim().to_ascii_lowercase());
            let action = match act_raw.as_deref() {
                None | Some("status") | Some("list") | Some("ls") => BuiltinAction::Status,
                Some("on") | Some("enable") | Some("enabled") | Some("true") | Some("1") => {
                    BuiltinAction::On
                }
                Some("off") | Some("disable") | Some("disabled") | Some("false") | Some("0") => {
                    BuiltinAction::Off
                }
                Some("reset") => BuiltinAction::Reset,
                Some(other) => {
                    return Err(format!(
                        "unknown 'builtin' action '{}' (expected: status, on, off, or reset)",
                        other
                    ));
                }
            };
            if tail.len() > 1 {
                parse_global_tail_flags(&tail[1..], &mut roots, &mut allowlist_path)?;
            }
            Ok((roots, allowlist_path, Subcommand::Builtin(action)))
        }
        "ui" => {
            let action = match tail.first().map(String::as_str).unwrap_or("status") {
                "status" => UiCmd::Status,
                "show" => UiCmd::Show,
                "hide" => UiCmd::Hide,
                "reset" => UiCmd::Reset,
                "lang" => UiCmd::Lang(tail.get(1).cloned()),
                "toast" => UiCmd::Toast,
                other => {
                    return Err(format!(
                        "unknown 'ui' action '{}' (expected: status, show, hide, reset, lang, or toast)",
                        other
                    ));
                }
            };
            Ok((roots, allowlist_path, Subcommand::Ui(action)))
        }
        "root" => {
            let action = match tail.first().map(String::as_str).unwrap_or("list") {
                "list" | "ls" => RootAction::List,
                "add" => {
                    let dir = tail.get(1).ok_or_else(|| {
                        "usage: gemini-unbox root add <DIR> (e.g. gemini-unbox root add ~/Work)"
                            .to_string()
                    })?;
                    RootAction::Add(dir.clone())
                }
                "remove" | "rm" => {
                    let dir = tail
                        .get(1)
                        .ok_or_else(|| "usage: gemini-unbox root remove <DIR>".to_string())?;
                    RootAction::Remove(dir.clone())
                }
                other => {
                    return Err(format!(
                        "unknown 'root' action '{}' (expected: add, remove, or list)",
                        other
                    ));
                }
            };
            Ok((roots, allowlist_path, Subcommand::Root(action)))
        }
        "env" => {
            let action = parse_env_args(tail)?;
            Ok((roots, allowlist_path, Subcommand::Env(action)))
        }
        "allow" => {
            let (exact, tokens) = match tail.first().map(String::as_str) {
                Some("--exact") => (true, tail[1..].to_vec()),
                _ => (false, tail.to_vec()),
            };
            if tokens.is_empty() {
                return Err(
                    "usage: gemini-unbox allow [--exact] <program> [args...] (e.g. gemini-unbox allow cargo check)"
                        .to_string(),
                );
            }
            Ok((roots, allowlist_path, Subcommand::Allow { tokens, exact }))
        }
        "revoke" => {
            if tail.is_empty() {
                return Err(
                    "usage: gemini-unbox revoke <program> [args...] (e.g. gemini-unbox revoke cargo check)"
                        .to_string(),
                );
            }
            Ok((roots, allowlist_path, Subcommand::Revoke(tail.to_vec())))
        }
        other => Err(format!("unknown subcommand '{}'", other)),
    }
}

fn parse_global_tail_flags(
    tail: &[String],
    roots: &mut Vec<PathBuf>,
    allowlist_path: &mut Option<PathBuf>,
) -> Result<(), String> {
    let mut parser = lexopt::Parser::from_args(tail);
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Long("root") => {
                let val = parser
                    .value()
                    .map_err(|_| "missing directory path after --root".to_string())?
                    .string()
                    .map_err(|e| e.to_string())?;
                roots.push(expand_tilde(&val));
            }
            Long("allowlist") => {
                let val = parser
                    .value()
                    .map_err(|_| "missing file path after --allowlist".to_string())?
                    .string()
                    .map_err(|e| e.to_string())?;
                *allowlist_path = Some(expand_tilde(&val));
            }
            other => return Err(other.unexpected().to_string()),
        }
    }
    Ok(())
}

fn parse_auto_update_mode(raw: &str) -> Result<AutoUpdateCmd, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "enable" | "enabled" | "true" | "1" => Ok(AutoUpdateCmd::Enable),
        "off" | "disable" | "disabled" | "false" | "0" => Ok(AutoUpdateCmd::Disable),
        "status" => Ok(AutoUpdateCmd::Status),
        other => Err(format!(
            "invalid '--auto' mode '{}' (expected: on, off, or status)",
            other
        )),
    }
}

fn parse_update_args(tail: &[String]) -> Result<UpdateOptions, String> {
    let mut opts = UpdateOptions::default();
    let mut parser = lexopt::Parser::from_args(tail);
    while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
        match arg {
            Short('c') | Long("check") => opts.check_only = true,
            Short('f') | Long("force") => opts.force = true,
            Long("from-ui") => opts.from_ui = true,
            Long("status") => opts.auto_cmd = Some(AutoUpdateCmd::Status),
            Long("auto") => {
                let val = match parser.optional_value() {
                    Some(v) => v.string().map_err(|e| e.to_string())?,
                    None => {
                        let mut rest = parser.raw_args().map_err(|e| e.to_string())?;
                        match rest.next_if(|os| !os.to_string_lossy().starts_with('-')) {
                            Some(v) => v.to_string_lossy().into_owned(),
                            None => "status".to_string(),
                        }
                    }
                };
                opts.auto_cmd = Some(parse_auto_update_mode(&val)?);
            }
            Long("tag") => {
                let val = parser
                    .value()
                    .map_err(|_| "missing version tag after --tag (e.g. v0.1.2)".to_string())?
                    .string()
                    .map_err(|e| e.to_string())?;
                if val.trim().is_empty() {
                    return Err("empty tag in --tag".to_string());
                }
                opts.target_tag = Some(val);
            }
            Value(v) if opts.target_tag.is_none() => {
                opts.target_tag = Some(v.string().map_err(|e| e.to_string())?);
            }
            other => return Err(other.unexpected().to_string()),
        }
    }
    Ok(opts)
}

fn parse_env_args(tail: &[String]) -> Result<EnvAction, String> {
    let sub = tail.first().map(String::as_str).unwrap_or("list");
    match sub {
        "list" | "ls" => Ok(EnvAction::List),
        "set" => {
            let mut pos = Vec::new();
            let mut scope_prog = None;
            let mut parser = lexopt::Parser::from_args(&tail[1..]);
            while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
                match arg {
                    Long("for") => {
                        scope_prog = Some(
                            parser
                                .value()
                                .map_err(|_| "missing program name after --for".to_string())?
                                .string()
                                .map_err(|e| e.to_string())?,
                        );
                    }
                    Value(v) => pos.push(v.string().map_err(|e| e.to_string())?),
                    other => return Err(other.unexpected().to_string()),
                }
            }
            if pos.len() != 2 {
                return Err(
                    "usage: gemini-unbox env set <KEY> <VALUE> [--for <program>]".to_string(),
                );
            }
            Ok(EnvAction::Set {
                key: pos[0].clone(),
                value: pos[1].clone(),
                scope_prog,
            })
        }
        "unset" | "rm" => {
            let mut key = None;
            let mut scope_prog = None;
            let mut parser = lexopt::Parser::from_args(&tail[1..]);
            while let Some(arg) = parser.next().map_err(|e| e.to_string())? {
                match arg {
                    Long("for") => {
                        scope_prog = Some(
                            parser
                                .value()
                                .map_err(|_| "missing program name after --for".to_string())?
                                .string()
                                .map_err(|e| e.to_string())?,
                        );
                    }
                    Value(v) if key.is_none() => {
                        key = Some(v.string().map_err(|e| e.to_string())?);
                    }
                    other => return Err(other.unexpected().to_string()),
                }
            }
            let key = key.ok_or_else(|| {
                "usage: gemini-unbox env unset <KEY> [--for <program>]".to_string()
            })?;
            Ok(EnvAction::Unset { key, scope_prog })
        }
        other => Err(format!(
            "unknown 'env' action '{}' (expected: list, set, or unset)",
            other
        )),
    }
}

fn current_binary_path() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|e| format!("failed to locate current binary: {}", e))?;
    Ok(canonicalize_clean(&exe).unwrap_or(exe))
}

fn current_binary_display() -> String {
    current_binary_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "gemini-unbox".to_string())
}

fn cmd_install(policy: &PolicyConfig, cli_roots: &[PathBuf]) -> Result<(), String> {
    let src = current_binary_path()?;
    let (install_dir, is_custom_dir) = default_install_dir();
    let dest = install_dir.join(installed_binary_name());
    let final_dest = install_binary_atomically(&src, &dest)?;

    for r in cli_roots {
        if r.is_dir() {
            let _ = policy.add_allowed_root(&r.display().to_string());
        }
    }

    println!("Installed binary to stable path: {}", final_dest.display());

    #[cfg(target_os = "macos")]
    if !is_custom_dir {
        match runner::install_launch_agent(&final_dest) {
            Ok(session) => {
                runner::ensure_companion_running();
                println!(
                    "Registered macOS Aqua LaunchAgent ({}) -> session: {} (live Keychain & companion capsule ready!)",
                    runner::LAUNCH_AGENT_LABEL,
                    session
                );
            }
            Err(e) => eprintln!("Warning: could not register macOS LaunchAgent ({})", e),
        }
    } else {
        ui::stop_companion_process();
        ui::spawn_companion_from_path(&final_dest);
    }
    #[cfg(windows)]
    if !is_custom_dir {
        ui::stop_companion_process();
        ui::spawn_companion_from_path(&final_dest);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = is_custom_dir;

    cmd_setup(policy, &[], Some(&final_dest.display().to_string()))?;
    print_toolchain_and_session_diagnostics();
    Ok(())
}

fn cmd_uninstall() -> Result<(), String> {
    ui::stop_companion_process();

    #[cfg(target_os = "macos")]
    {
        runner::uninstall_launch_agent()?;
        println!(
            "Unregistered macOS LaunchAgent ({}) and removed socket.",
            runner::LAUNCH_AGENT_LABEL
        );
    }

    let (install_dir, _) = default_install_dir();
    cleanup_stale_old_binaries(&install_dir);
    let bin_path = install_dir.join(installed_binary_name());

    if bin_path.exists() {
        fs::remove_file(&bin_path)
            .map_err(|e| format!("failed to remove '{}': {}", bin_path.display(), e))?;
        println!("Removed installed binary: {}", bin_path.display());
    }
    println!(
        "Uninstall complete. (Config files in ~/.config/gemini-unbox were preserved; delete them manually if desired.)"
    );
    Ok(())
}

fn cmd_ui(policy: &PolicyConfig, action: UiCmd) -> Result<(), String> {
    match action {
        UiCmd::Status => {
            let st = ui::load_saved_ui_state();
            let vis = if st.hidden { "hidden" } else { "enabled" };
            let (lang, lang_src) = system_ui_lang_with_source();
            println!(
                "Companion capsule: {} (bottom-right offset: right={}pt, bottom={}pt in {})",
                vis,
                st.right_inset,
                st.bottom_offset,
                ui::ui_state_path().display()
            );
            println!(
                "UI Language   : {} [{}] ({})",
                lang.label(),
                lang.code(),
                lang_src
            );
            for line in ui::diagnose_companion_runtime(policy) {
                println!("{}", line);
            }
            Ok(())
        }
        UiCmd::Show => {
            ui::stop_companion_process();
            ui::set_ui_hidden_state(false)?;
            runner::ensure_companion_running();
            println!("Companion capsule enabled and launched at Gemini's bottom-right corner.");
            Ok(())
        }
        UiCmd::Hide => {
            ui::set_ui_hidden_state(true)?;
            println!("Companion capsule hidden (re-enable anytime with 'gemini-unbox ui show').");
            Ok(())
        }
        UiCmd::Reset => {
            ui::stop_companion_process();
            let _ = ui::reset_saved_position_state()?;
            runner::ensure_companion_running();
            println!(
                "Reset companion capsule to default bottom-right above input bar (right={}pt, bottom={}pt).",
                ui::DEFAULT_RIGHT_INSET,
                ui::DEFAULT_BOTTOM_OFFSET
            );
            Ok(())
        }
        UiCmd::Lang(target_opt) => {
            match target_opt.as_deref().map(str::trim) {
                None | Some("") | Some("status") => {
                    let (lang, src) = system_ui_lang_with_source();
                    println!("UI Language : {} [{}] ({})", lang.label(), lang.code(), src);
                    println!("Switch live : gemini-unbox ui lang [auto | zh | en]");
                }
                Some(raw)
                    if matches!(
                        raw.to_ascii_lowercase().as_str(),
                        "auto" | "system" | "default" | "os"
                    ) =>
                {
                    ui::set_ui_lang_override(None)?;
                    runner::ensure_companion_running();
                    let (lang, src) = system_ui_lang_with_source();
                    println!(
                        "UI Language : {} [{}] (following host OS: {})",
                        lang.label(),
                        lang.code(),
                        src
                    );
                }
                Some(raw) => {
                    let Some(lang) = parse_lang_tag(raw) else {
                        return Err(format!(
                            "invalid UI language '{}' (expected: auto, zh, or en)",
                            raw
                        ));
                    };
                    ui::set_ui_lang_override(Some(lang))?;
                    runner::ensure_companion_running();
                    println!(
                        "UI Language : {} [{}] (saved to {}; live capsule switches automatically)",
                        lang.label(),
                        lang.code(),
                        ui::ui_state_path().display()
                    );
                }
            }
            Ok(())
        }
        UiCmd::Toast => {
            ui::notify_update_available(env!("CARGO_PKG_VERSION"), "0.2.0");
            println!("Spawned focus-safe update notification banner at top-right.");
            Ok(())
        }
    }
}

fn cmd_env(action: EnvAction) -> Result<(), String> {
    let path = default_env_bridge_path();
    let mut bridge = EnvBridge::load(&path)?;
    match action {
        EnvAction::List => {
            println!(
                "Custom environment overrides: {} (mode 0600)",
                path.display()
            );
            println!("\nGlobal host variables ({}):", bridge.global_env.len());
            if bridge.global_env.is_empty() {
                println!("  (none — add with: gemini-unbox env set <KEY> <VALUE>)");
            } else {
                for (k, v) in &bridge.global_env {
                    println!("  - {} = {}", k, mask_secret(v));
                }
            }
            println!("\nCommand-scoped variables ({}):", bridge.scoped_env.len());
            if bridge.scoped_env.is_empty() {
                println!("  (none — add with: gemini-unbox env set <KEY> <VALUE> --for <program>)");
            } else {
                for (prog, vars) in &bridge.scoped_env {
                    for (k, v) in vars {
                        println!("  - [only '{}'] {} = {}", prog, k, mask_secret(v));
                    }
                }
            }
            Ok(())
        }
        EnvAction::Set {
            key,
            value,
            scope_prog,
        } => {
            bridge.set_var(&key, &value, scope_prog.as_deref())?;
            bridge.save(&path)?;
            match scope_prog {
                Some(p) => println!(
                    "Saved scoped variable '{}' (injected ONLY for '{}') in {}",
                    key,
                    p,
                    path.display()
                ),
                None => println!("Saved global variable '{}' in {}", key, path.display()),
            }
            Ok(())
        }
        EnvAction::Unset { key, scope_prog } => {
            let removed = bridge.unset_var(&key, scope_prog.as_deref());
            if removed {
                bridge.save(&path)?;
                println!("Removed '{}' from {}", key, path.display());
            } else {
                println!("Variable '{}' was not found in {}", key, path.display());
            }
            Ok(())
        }
    }
}

fn cmd_root(policy: &PolicyConfig, action: RootAction) -> Result<(), String> {
    match action {
        RootAction::List => {
            let roots = policy.display_roots();
            println!("Authorized workspace roots ({}):", roots.len());
            if roots.is_empty() {
                println!(
                    "  (none yet — manage via bottom-right capsule or 'gemini-unbox root add <DIR>')"
                );
            } else {
                for r in roots {
                    println!("  - {}", r);
                }
            }
            Ok(())
        }
        RootAction::Add(dir) => {
            let (added, canon) = policy.add_allowed_root(&dir)?;
            if added {
                println!(
                    "Added workspace root '{}' to {} (takes effect immediately in Gemini App!)",
                    canon,
                    policy.allowlist_path.display()
                );
            } else {
                println!(
                    "Workspace root '{}' is already persisted in {}",
                    canon,
                    policy.allowlist_path.display()
                );
            }
            Ok(())
        }
        RootAction::Remove(dir) => {
            let removed = policy.remove_allowed_root(&dir)?;
            if removed {
                println!(
                    "Removed workspace root '{}' from {}",
                    dir,
                    policy.allowlist_path.display()
                );
            } else {
                println!(
                    "Workspace root '{}' was not found in {}",
                    dir,
                    policy.allowlist_path.display()
                );
            }
            Ok(())
        }
    }
}

fn try_copy_to_clipboard(text: &str) -> bool {
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = text;
        false
    }

    #[cfg(any(target_os = "macos", windows))]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};

        #[cfg(target_os = "macos")]
        let mut cmd = Command::new("/usr/bin/pbcopy");
        #[cfg(windows)]
        let mut cmd = Command::new("clip.exe");

        let Ok(mut child) = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(text.as_bytes()).is_err()
        {
            return false;
        }
        child.wait().map(|s| s.success()).unwrap_or(false)
    }
}

fn print_interactive_welcome(policy: &PolicyConfig, cli_roots: &[PathBuf]) {
    println!(
        "gemini-unbox {} — Host CLI & toolchain runner for Gemini Desktop App (macOS & Windows)\n",
        env!("CARGO_PKG_VERSION")
    );
    println!("This binary runs as an MCP stdio server when launched by Gemini App.");
    println!("To install or manage gemini-unbox from your terminal:\n");
    println!(
        "  gemini-unbox install            Install to ~/.local/bin, start Aqua runner & copy Command"
    );
    println!(
        "  gemini-unbox update [--check]   Verify SHA-256 & self-update (or --auto on|off|status)"
    );
    println!("  gemini-unbox root add ~/Work    Authorize a workspace folder dynamically");
    println!(
        "  gemini-unbox builtin [on|off]   Inspect or toggle built-in safe read-only commands"
    );
    println!("  gemini-unbox env set K V        Configure proxy or custom CLI env (--for <prog>)");
    println!("  gemini-unbox doctor             Verify roots, Aqua runner & host toolchains");
    println!("  gemini-unbox list               Show authorized roots and command rules");
    println!("  gemini-unbox ui [lang|show|hide] Manage capsule & live UI language (auto|zh|en)");
    println!("  gemini-unbox uninstall          Remove binary and macOS LaunchAgent\n");
    print_gemini_app_card(policy, cli_roots, None, false);
}

fn cmd_setup(
    policy: &PolicyConfig,
    cli_roots: &[PathBuf],
    override_bin: Option<&str>,
) -> Result<(), String> {
    let created = policy.ensure_allowlist_initialized()?;
    let bin_display = override_bin
        .map(str::to_string)
        .unwrap_or_else(current_binary_display);
    let copied = try_copy_to_clipboard(&bin_display);

    println!(
        "gemini-unbox {} — Ready for Gemini App!\n",
        env!("CARGO_PKG_VERSION")
    );
    if created {
        println!(
            "Created allowlist file: {}",
            policy.allowlist_path.display()
        );
    } else {
        println!(
            "Verified allowlist file: {}",
            policy.allowlist_path.display()
        );
    }
    println!(
        "Progressive confirmation + companion capsule active: first-time commands show only Allow/Cancel on Gemini's native card, repeated commands add 1-click Always Allow, and the bottom-right capsule manages rules anytime.\n"
    );
    print_gemini_app_card(policy, cli_roots, Some(&bin_display), copied);
    Ok(())
}

fn print_gemini_app_card(
    policy: &PolicyConfig,
    cli_roots: &[PathBuf],
    override_bin: Option<&str>,
    copied_to_clipboard: bool,
) {
    let bin = override_bin
        .map(str::to_string)
        .unwrap_or_else(current_binary_display);
    let args_line = if cli_roots.is_empty() {
        "(leave empty! Manage rules & folders via the bottom-right capsule or CLI)".to_string()
    } else {
        cli_roots
            .iter()
            .map(|r| format!("--root {}", r.display()))
            .collect::<Vec<_>>()
            .join(" ")
    };

    let clip_note = if copied_to_clipboard {
        "  <-- copied to clipboard!"
    } else {
        ""
    };

    println!("=== Paste into Gemini App -> Connected Apps -> + Custom -> Local MCP ===");
    println!("  Server Name: gemini-unbox");
    println!("  Description: {}", RECOMMENDED_DESCRIPTION);
    println!("  Command    : {}{}", bin, clip_note);
    println!("  Args       : {}", args_line);
    println!("========================================================================");
    println!(
        "Note: Gemini App Local MCP entries cannot be edited after creation (only deleted & recreated).\n\
         Keeping Command at ~/.local/bin/gemini-unbox and Args empty means future upgrades,\n\
         live Keychain access, and workspace/command rules all update without recreating!\n\
         After clicking Connect in Gemini App, switch to Task mode (not Chat mode) and start a new Task to activate.\n"
    );
    let roots = policy.display_roots();
    println!("Authorized workspace roots ({}):", roots.len());
    if roots.is_empty() {
        println!(
            "  (none by default — add anytime via the bottom-right capsule or 'gemini-unbox root add')"
        );
    } else {
        for r in roots {
            let exists = PathBuf::from(&r).is_dir();
            let status = if exists { "OK" } else { "missing on disk" };
            println!("  - {} ({})", r, status);
        }
    }
}

fn cmd_doctor(policy: &PolicyConfig) {
    println!(
        "gemini-unbox {} — Host Environment Doctor\n",
        env!("CARGO_PKG_VERSION")
    );
    println!("Binary        : {}", current_binary_display());
    if let Ok(exe) = current_binary_path()
        && let Ok(digest) = sha256_file_hex(&exe)
    {
        println!("Binary SHA256 : {}", digest);
    }
    println!("Allowlist file: {}", policy.allowlist_path.display());
    match policy.load_saved_config() {
        Ok(cfg) => {
            let active_builtins =
                active_builtin_command_names(cfg.builtin_readonly, &cfg.disabled_builtins);
            println!(
                "Allowlist JSON: OK ({} roots, {} prefix rules, {} exact rules, built-in read-only: {})",
                cfg.allowed_roots.len(),
                cfg.allowed_prefixes.len(),
                cfg.allowed_exact.len(),
                if cfg.builtin_readonly {
                    format!("ON [{} active]", active_builtins.len())
                } else {
                    "OFF".to_string()
                }
            );
        }
        Err(e) => println!("Allowlist JSON: ERROR ({})", e),
    }

    let ui_st = ui::load_saved_ui_state();
    let (ui_lang, ui_lang_src) = system_ui_lang_with_source();
    println!(
        "Companion UI  : {} (bottom-right: right={}pt, bottom={}pt)",
        if ui_st.hidden { "hidden" } else { "enabled" },
        ui_st.right_inset,
        ui_st.bottom_offset
    );
    println!(
        "UI Language   : {} [{}] ({})",
        ui_lang.label(),
        ui_lang.code(),
        ui_lang_src
    );

    let up_st = update::load_update_state();
    let auto_mode = if update::effective_auto_update_enabled(&up_st) {
        "ON (12h background SHA-256 auto-install)"
    } else if up_st.check_enabled && !update::is_env_check_disabled() {
        "OFF (default — 12h check + capsule dot & toast banner)"
    } else {
        "disabled"
    };
    match up_st.available_upgrade(env!("CARGO_PKG_VERSION")) {
        Some(upg) => println!(
            "Auto-Update   : {} [update available: v{}!]",
            auto_mode, upg
        ),
        None => println!("Auto-Update   : {}", auto_mode),
    }

    println!("\nAuthorized workspace roots:");
    let eff = policy.effective_roots();
    if eff.is_empty() {
        println!("  (none yet — zero directories assumed by default)");
    } else {
        for root in eff {
            match canonicalize_clean(&root) {
                Ok(canon) if canon.is_dir() => println!("  [OK]   {}", canon.display()),
                _ => println!("  [WARN] {} (directory missing on disk)", root.display()),
            }
        }
    }

    print_toolchain_and_session_diagnostics();
}

fn print_toolchain_and_session_diagnostics() {
    #[cfg(target_os = "macos")]
    {
        println!("\nmacOS Aqua Session Runner (Keychain & Companion Capsule):");
        match runner::ping_daemon() {
            Some((session, ver)) => println!(
                "  [OK]   active (v{}, session: {} — live Keychain & companion capsule ready!)",
                ver, session
            ),
            None => println!(
                "  [WARN] not running (run 'gemini-unbox install' in Terminal to enable Aqua session runner)"
            ),
        }
    }

    let host_path = exec::build_host_path();
    println!("\nKey host CLI tools resolved via enriched PATH:");
    for tool in [
        "git", "gh", "rg", "fd", "cargo", "node", "python3", "uv", "docker",
    ] {
        let resolved = exec::resolve_executable(tool, &host_path);
        if resolved.as_os_str() != tool || resolved.is_file() {
            println!("  [FOUND] {:<8} -> {}", tool, resolved.display());
        } else {
            println!("  [ - ]   {:<8}    (not installed)", tool);
        }
    }
}

fn cmd_list(policy: &PolicyConfig) -> Result<(), String> {
    let cfg = policy.load_saved_config()?;
    println!("Allowlist file : {}", policy.allowlist_path.display());
    let roots = policy.display_roots();
    if roots.is_empty() {
        println!("Allowed roots  : (none yet)");
    } else {
        println!("Allowed roots  : {}", roots.join(", "));
    }

    let active_builtins =
        active_builtin_command_names(cfg.builtin_readonly, &cfg.disabled_builtins);
    if cfg.builtin_readonly {
        println!(
            "Built-in safe  : ON ({} read-only commands active inside allowed roots)",
            active_builtins.len()
        );
        if !cfg.disabled_builtins.is_empty() {
            let muted: Vec<String> = cfg.disabled_builtins.iter().map(|d| d.join(" ")).collect();
            println!("Muted built-ins: {}", muted.join(", "));
        }
    } else {
        println!("Built-in safe  : OFF (re-enable with 'gemini-unbox builtin on')");
    }

    println!(
        "\nUser-approved prefix rules ({}):",
        cfg.allowed_prefixes.len()
    );
    if cfg.allowed_prefixes.is_empty() {
        println!("  (none yet)");
    } else {
        for p in &cfg.allowed_prefixes {
            println!("  - {} *", p.join(" "));
        }
    }

    println!("\nUser-approved exact rules ({}):", cfg.allowed_exact.len());
    if cfg.allowed_exact.is_empty() {
        println!("  (none yet)");
    } else {
        for e in &cfg.allowed_exact {
            println!("  - {}", e.join(" "));
        }
    }
    Ok(())
}

fn print_help() {
    println!(
        "gemini-unbox {} — Host CLI & toolchain runner for Gemini Desktop App (macOS & Windows)\n\n\
         USAGE:\n  \
           gemini-unbox [--root <DIR>...] [--allowlist <FILE>]          (MCP stdio server mode)\n  \
           gemini-unbox install [--root <DIR>...]                       (Self-install, start Aqua runner & copy Command)\n  \
           gemini-unbox update [--check] [--auto on|off|status]         (Verify SHA-256 & self-update, or configure 12h auto-update)\n  \
           gemini-unbox uninstall                                       (Remove binary and macOS LaunchAgent)\n  \
           gemini-unbox root [list | add <DIR> | remove <DIR>]          (Manage workspace folders dynamically)\n  \
           gemini-unbox builtin [status | on | off | reset]             (Inspect or toggle built-in safe read-only layer)\n  \
           gemini-unbox allow [--exact] <program> [args...]             (Add a prefix or exact command rule)\n  \
           gemini-unbox revoke <program> [args...]                      (Remove a saved rule or mute a built-in rule)\n  \
           gemini-unbox list                                            (Inspect authorized roots and command rules)\n  \
           gemini-unbox ui [status | show | hide | reset | lang]        (Manage capsule & live UI language: auto|zh|en)\n  \
           gemini-unbox env [list | set <K> <V> [--for <prog>] | unset] (Configure proxy or custom CLI env vars)\n  \
           gemini-unbox setup                                           (Print setup card & copy Command path)\n  \
           gemini-unbox copy-desc                                       (Copy recommended Gemini App Description)\n  \
           gemini-unbox doctor                                          (Check roots, Aqua runner & host toolchains)\n\n\
         OPTIONS:\n  \
           --root <DIR>        Additional workspace root directory (repeatable; ~ supported)\n  \
           --allowlist <FILE>  Custom allowlist JSON path\n  \
           --stdio             Force MCP stdio server mode even in an interactive terminal\n  \
           -h, --help          Print help\n  \
           -V, --version       Print version\n\n\
         ENVIRONMENT VARIABLES (Optional):\n  \
           GEMINI_UNBOX_CONFIG_DIR      Unified config & state directory (default: ~/.config/gemini-unbox)\n  \
           GEMINI_UNBOX_ALLOWED_ROOTS   Path-list of workspace roots (':' on macOS, ';' on Windows)\n  \
           GEMINI_UNBOX_ALLOWLIST_PATH  Custom allowlist JSON path\n  \
           GEMINI_UNBOX_ENV_PATH        Custom env overrides JSON path\n  \
           GEMINI_UNBOX_INSTALL_DIR     Custom install directory (default: ~/.local/bin)\n  \
           GEMINI_UNBOX_LANG            Override UI language ('zh' or 'en'; defaults to OS language)",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_cli_with_lexopt_handles_update_flags_and_subcommands() {
        let (_, _, cmd) = parse_cli(&vec_s(&["update", "--check"])).unwrap();
        match cmd {
            Subcommand::Update(opts) => {
                assert!(opts.check_only);
                assert!(!opts.force);
                assert!(opts.target_tag.is_none());
            }
            _ => panic!("expected Subcommand::Update"),
        }

        let (_, _, cmd2) = parse_cli(&vec_s(&["upgrade", "--force", "v0.2.0"])).unwrap();
        match cmd2 {
            Subcommand::Update(opts) => {
                assert!(!opts.check_only);
                assert!(opts.force);
                assert_eq!(opts.target_tag.as_deref(), Some("v0.2.0"));
            }
            _ => panic!("expected Subcommand::Update"),
        }

        let (_, _, cmd_auto) = parse_cli(&vec_s(&["update", "--auto", "on"])).unwrap();
        match cmd_auto {
            Subcommand::Update(opts) => {
                assert_eq!(opts.auto_cmd, Some(AutoUpdateCmd::Enable));
            }
            _ => panic!("expected Subcommand::Update"),
        }

        let (_, _, cmd_auto_off) = parse_cli(&vec_s(&["update", "--auto=off"])).unwrap();
        match cmd_auto_off {
            Subcommand::Update(opts) => {
                assert_eq!(opts.auto_cmd, Some(AutoUpdateCmd::Disable));
            }
            _ => panic!("expected Subcommand::Update"),
        }

        let (_, _, cmd_auto_status) = parse_cli(&vec_s(&["update", "--auto"])).unwrap();
        match cmd_auto_status {
            Subcommand::Update(opts) => {
                assert_eq!(opts.auto_cmd, Some(AutoUpdateCmd::Status));
            }
            _ => panic!("expected Subcommand::Update"),
        }

        let (roots, _, cmd_inst) = parse_cli(&vec_s(&["install", "--root=~/Work"])).unwrap();
        assert_eq!(roots.len(), 1);
        assert!(matches!(cmd_inst, Subcommand::Install));

        let (_, _, cmd_tick) = parse_cli(&vec_s(&["--update-tick"])).unwrap();
        assert!(matches!(cmd_tick, Subcommand::UpdateTick));

        let (_, _, cmd_reboot) = parse_cli(&vec_s(&["--rebootstrap-agent"])).unwrap();
        assert!(matches!(cmd_reboot, Subcommand::RebootstrapAgent));

        let (_, _, cmd_ui) = parse_cli(&vec_s(&["ui", "show"])).unwrap();
        assert!(matches!(cmd_ui, Subcommand::Ui(UiCmd::Show)));

        let (_, _, cmd_lang) = parse_cli(&vec_s(&["ui", "lang", "zh"])).unwrap();
        match cmd_lang {
            Subcommand::Ui(UiCmd::Lang(Some(v))) => assert_eq!(v, "zh"),
            _ => panic!("expected UiCmd::Lang(Some(\"zh\"))"),
        }

        let (_, _, cmd_lang_status) = parse_cli(&vec_s(&["ui", "lang"])).unwrap();
        assert!(matches!(cmd_lang_status, Subcommand::Ui(UiCmd::Lang(None))));

        let (_, _, cmd_b_status) = parse_cli(&vec_s(&["builtin"])).unwrap();
        assert!(matches!(
            cmd_b_status,
            Subcommand::Builtin(BuiltinAction::Status)
        ));

        let (_, _, cmd_b_off) = parse_cli(&vec_s(&["builtin", "off"])).unwrap();
        assert!(matches!(cmd_b_off, Subcommand::Builtin(BuiltinAction::Off)));

        let (_, _, cmd_b_reset) = parse_cli(&vec_s(&["builtin", "reset"])).unwrap();
        assert!(matches!(
            cmd_b_reset,
            Subcommand::Builtin(BuiltinAction::Reset)
        ));
    }
}
