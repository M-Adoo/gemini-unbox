//! Layer 3: Host execution & session bridge (`L3b`).
//!
//! - On macOS, manages the `Aqua` GUI session `LaunchAgent` (`io.gemini-unbox.runner`) + `0600`
//!   Unix Domain Socket (`runner.sock`) so `Background` MCP stdio processes gain live
//!   `login.keychain-db` access and can ensure the `◆ Unbox` companion capsule runs in `Aqua`.
//! - Exposes a clean cross-platform facade (`run_on_host`, `ensure_companion_running`,
//!   `trigger_background_update_check`, `reload_after_binary_update`) so `mcp` and `cli` (`L4`)
//!   call downward into `runner` without creating any `exec <-> runner` or `ui <-> runner` cycles.

use crate::exec::{ExecResult, run_command_direct};
use std::path::Path;

/// Execute `argv` on the real host (delegating through `runner.sock` to the `Aqua` session on
/// macOS when available, or spawning directly via `exec::run_command_direct`).
pub fn run_on_host(
    argv: &[String],
    cwd: &Path,
    timeout_secs: Option<u64>,
) -> Result<ExecResult, String> {
    #[cfg(all(target_os = "macos", not(test)))]
    {
        if let Some(res) = imp::try_exec_via_daemon(argv, cwd, timeout_secs) {
            return res;
        }
    }
    run_command_direct(argv, cwd, timeout_secs)
}

/// Ensure the `◆ Unbox` companion capsule is running inside the user's GUI desktop session.
pub fn ensure_companion_running() {
    #[cfg(not(test))]
    {
        if crate::ui::load_saved_ui_state().hidden {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            if imp::try_ensure_companion_via_daemon() {
                return;
            }
            if crate::exec::can_host_macos_gui() {
                crate::ui::spawn_companion_local();
            }
        }
        #[cfg(windows)]
        {
            crate::ui::spawn_companion_local();
        }
    }
}

/// Trigger a non-blocking 12h release check if due, routing through the `Aqua` daemon when
/// invoked from a macOS `Background` MCP stdio process so toast banners render in `Aqua`.
pub fn trigger_background_update_check() {
    if !crate::update::is_installed_binary_check_due() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        if !crate::exec::can_host_macos_gui() && imp::try_trigger_update_tick_via_daemon() {
            return;
        }
    }
    crate::update::spawn_update_tick_now();
}

/// Reload host background services after installing or updating the binary at `final_dest`.
pub fn reload_after_binary_update(final_dest: &Path, is_custom_dir: bool, quiet: bool) {
    #[cfg(target_os = "macos")]
    if !is_custom_dir {
        match imp::install_launch_agent(final_dest) {
            Ok(session) => {
                ensure_companion_running();
                if !quiet {
                    println!(
                        "Reloaded macOS Aqua LaunchAgent ({}) -> session: {}",
                        imp::LAUNCH_AGENT_LABEL,
                        session
                    );
                }
            }
            Err(e) => {
                if !quiet {
                    eprintln!("Warning: could not reload macOS LaunchAgent ({})", e);
                }
            }
        }
    } else {
        crate::ui::stop_companion_process();
        crate::ui::spawn_companion_from_path(final_dest);
    }

    #[cfg(windows)]
    if !is_custom_dir {
        let _ = quiet;
        crate::ui::stop_companion_process();
        crate::ui::spawn_companion_from_path(final_dest);
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = (final_dest, is_custom_dir, quiet);
}

#[cfg(target_os = "macos")]
mod imp {
    #[cfg(not(test))]
    use crate::exec::ExecResult;
    use crate::exec::{macos_session_name, run_command_direct};
    use crate::paths::{config_dir, user_home_dir};
    use crate::policy::{resolve_and_check_safe_dir, validate_argv_basic};
    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    pub const LAUNCH_AGENT_LABEL: &str = "io.gemini-unbox.runner";
    const MAX_DAEMON_RPC_BYTES: usize = 256 * 1024;
    const MAX_ACTIVE_DAEMON_JOBS: usize = 16;
    static ACTIVE_EXEC_JOBS: AtomicUsize = AtomicUsize::new(0);
    static RELOADING: AtomicBool = AtomicBool::new(false);

    struct ActiveJobGuard;
    impl ActiveJobGuard {
        fn acquire() -> Self {
            ACTIVE_EXEC_JOBS.fetch_add(1, Ordering::SeqCst);
            Self
        }
    }
    impl Drop for ActiveJobGuard {
        fn drop(&mut self) {
            ACTIVE_EXEC_JOBS.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[derive(Serialize, Deserialize)]
    struct DaemonExecWire {
        ok: bool,
        #[serde(default)]
        exit_code: Option<i32>,
        #[serde(default)]
        timed_out: bool,
        #[serde(default)]
        stdout: String,
        #[serde(default)]
        stderr: String,
        #[serde(default)]
        stdout_truncated: bool,
        #[serde(default)]
        stderr_truncated: bool,
        #[serde(default)]
        shell_syntax_hint: Option<String>,
        #[serde(default)]
        error: Option<String>,
    }

    pub fn socket_path() -> PathBuf {
        config_dir().join("runner.sock")
    }

    pub fn plist_path() -> PathBuf {
        user_home_dir()
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{}.plist", LAUNCH_AGENT_LABEL))
    }

    pub fn run_daemon_loop() -> Result<(), String> {
        let sock = socket_path();
        if let Some(parent) = sock.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        if sock.exists() {
            let _ = fs::remove_file(&sock);
        }

        let listener = {
            let prev_mask = unsafe { libc::umask(0o077) };
            let res = UnixListener::bind(&sock);
            unsafe {
                libc::umask(prev_mask);
            }
            res.map_err(|e| format!("failed to bind '{}': {}", sock.display(), e))?
        };
        let _ = fs::set_permissions(&sock, fs::Permissions::from_mode(0o600));

        crate::ui::spawn_companion_local();
        crate::update::maybe_spawn_update_tick_direct();

        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let _ = handle_client(stream);
            });
        }
        Ok(())
    }

    fn send_json_line(stream: &mut UnixStream, val: &Value) -> bool {
        let Ok(s) = serde_json::to_string(val) else {
            return false;
        };
        writeln!(stream, "{}", s).is_ok() && stream.flush().is_ok()
    }

    fn rpc_call(req: &Value, read_timeout: Duration) -> Option<Value> {
        let sock = socket_path();
        if !sock.exists() {
            return None;
        }
        let mut stream = UnixStream::connect(&sock).ok()?;
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_read_timeout(Some(read_timeout));
        if !send_json_line(&mut stream, req) {
            return None;
        }
        let mut line = String::new();
        if BufReader::new(stream).read_line(&mut line).ok()? == 0 {
            return None;
        }
        serde_json::from_str(line.trim()).ok()
    }

    fn handle_client(mut stream: UnixStream) -> Option<()> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let mut line = String::new();
        {
            let cloned = stream.try_clone().ok()?;
            let mut reader = BufReader::new(cloned.take((MAX_DAEMON_RPC_BYTES + 1) as u64));
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
        }
        if line.len() > MAX_DAEMON_RPC_BYTES {
            let _ = send_json_line(
                &mut stream,
                &json!({ "ok": false, "error": "daemon RPC request exceeds 256 KiB limit" }),
            );
            return None;
        }
        let req: Value = serde_json::from_str(line.trim()).ok()?;

        if req.get("ping").and_then(Value::as_bool) == Some(true) {
            let session = macos_session_name();
            let _ = send_json_line(
                &mut stream,
                &json!({
                    "ok": true,
                    "session": session,
                    "version": env!("CARGO_PKG_VERSION"),
                    "pid": std::process::id(),
                }),
            );
            return Some(());
        }

        if req.get("ensure_companion").and_then(Value::as_bool) == Some(true) {
            if !RELOADING.load(Ordering::SeqCst) {
                crate::ui::spawn_companion_local();
            }
            let _ = send_json_line(&mut stream, &json!({ "ok": true }));
            return Some(());
        }

        if req.get("trigger_update_tick").and_then(Value::as_bool) == Some(true) {
            crate::update::spawn_update_tick_now();
            let _ = send_json_line(&mut stream, &json!({ "ok": true }));
            return Some(());
        }

        if req.get("rebootstrap").and_then(Value::as_bool) == Some(true) {
            let bin = installed_or_current_binary_path();
            let ok = spawn_rebootstrap_helper(&bin);
            let _ = send_json_line(&mut stream, &json!({ "ok": ok, "rebootstrapping": ok }));
            return Some(());
        }

        if req.get("reload").and_then(Value::as_bool) == Some(true) {
            RELOADING.store(true, Ordering::SeqCst);
            let _ = send_json_line(&mut stream, &json!({ "ok": true }));
            thread::spawn(|| {
                for _ in 0..300 {
                    if ACTIVE_EXEC_JOBS.load(Ordering::SeqCst) == 0 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                crate::ui::stop_companion_process();
                let _ = fs::remove_file(socket_path());
                std::process::exit(0);
            });
            return Some(());
        }

        let raw_arr = req.get("argv")?.as_array()?;
        let mut argv = Vec::with_capacity(raw_arr.len());
        for item in raw_arr {
            let Some(s) = item.as_str() else {
                let _ = send_json_line(
                    &mut stream,
                    &json!({ "ok": false, "error": "argv elements must all be strings" }),
                );
                return None;
            };
            argv.push(s.to_string());
        }
        let cwd = req.get("cwd")?.as_str()?;
        let timeout_secs = req
            .get("timeout_secs")
            .and_then(Value::as_i64)
            .map(|n| n.max(1) as u64);

        if ACTIVE_EXEC_JOBS.load(Ordering::SeqCst) >= MAX_ACTIVE_DAEMON_JOBS {
            let _ = send_json_line(
                &mut stream,
                &json!({ "ok": false, "error": "too many concurrent host commands running" }),
            );
            return None;
        }

        if let Err(err) = validate_argv_basic(&argv) {
            let _ = send_json_line(&mut stream, &json!({ "ok": false, "error": err }));
            return None;
        }
        let safe_cwd = match resolve_and_check_safe_dir(cwd) {
            Ok(p) => p,
            Err(err) => {
                let _ = send_json_line(&mut stream, &json!({ "ok": false, "error": err }));
                return None;
            }
        };

        let _job_guard = ActiveJobGuard::acquire();
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let wire = match run_command_direct(&argv, &safe_cwd, timeout_secs) {
            Ok(res) => DaemonExecWire {
                ok: true,
                exit_code: res.exit_code,
                timed_out: res.timed_out,
                stdout: res.stdout,
                stderr: res.stderr,
                stdout_truncated: res.stdout_truncated,
                stderr_truncated: res.stderr_truncated,
                shell_syntax_hint: res.shell_syntax_hint,
                error: None,
            },
            Err(err) => DaemonExecWire {
                ok: false,
                exit_code: None,
                timed_out: false,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                shell_syntax_hint: None,
                error: Some(err),
            },
        };

        if let Ok(val) = serde_json::to_value(wire) {
            let _ = send_json_line(&mut stream, &val);
        }
        Some(())
    }

    #[cfg(not(test))]
    pub fn try_ensure_companion_via_daemon() -> bool {
        rpc_call(&json!({ "ensure_companion": true }), Duration::from_secs(2))
            .and_then(|r| r.get("ok").and_then(Value::as_bool))
            == Some(true)
    }

    pub fn try_trigger_update_tick_via_daemon() -> bool {
        rpc_call(
            &json!({ "trigger_update_tick": true }),
            Duration::from_secs(2),
        )
        .and_then(|r| r.get("ok").and_then(Value::as_bool))
            == Some(true)
    }

    #[cfg(not(test))]
    pub fn try_exec_via_daemon(
        argv: &[String],
        cwd: &Path,
        timeout_secs: Option<u64>,
    ) -> Option<Result<ExecResult, String>> {
        let wait_secs = timeout_secs.unwrap_or(60).clamp(1, 300) + 10;
        let req = json!({
            "argv": argv,
            "cwd": cwd.display().to_string(),
            "timeout_secs": timeout_secs,
        });
        let resp_val = rpc_call(&req, Duration::from_secs(wait_secs))?;
        let wire: DaemonExecWire = serde_json::from_value(resp_val).ok()?;
        if !wire.ok {
            return Some(Err(wire
                .error
                .unwrap_or_else(|| "runner daemon execution failed".to_string())));
        }
        Some(Ok(ExecResult {
            exit_code: wire.exit_code,
            timed_out: wire.timed_out,
            stdout: wire.stdout,
            stderr: wire.stderr,
            stdout_truncated: wire.stdout_truncated,
            stderr_truncated: wire.stderr_truncated,
            shell_syntax_hint: wire.shell_syntax_hint,
        }))
    }

    pub fn ping_daemon_with_pid() -> Option<(String, String, Option<i64>)> {
        let resp = rpc_call(&json!({ "ping": true }), Duration::from_secs(2))?;
        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let session = resp
            .get("session")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let version = resp
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let pid = resp.get("pid").and_then(Value::as_i64);
        Some((session, version, pid))
    }

    pub fn ping_daemon() -> Option<(String, String)> {
        ping_daemon_with_pid().map(|(s, v, _)| (s, v))
    }

    fn installed_or_current_binary_path() -> PathBuf {
        let (install_dir, is_custom) = crate::paths::default_install_dir();
        let installed = install_dir.join(crate::paths::installed_binary_name());
        if !is_custom && installed.is_file() {
            return installed;
        }
        std::env::current_exe().unwrap_or(installed)
    }

    fn spawn_rebootstrap_helper(binary_path: &Path) -> bool {
        use std::os::unix::process::CommandExt;

        let mut cmd = Command::new(binary_path);
        cmd.arg("--rebootstrap-agent")
            .env_remove("GEMINI_UNBOX_INSIDE_RUNNER")
            .env_remove("XPC_SERVICE_NAME")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);

        match cmd.spawn() {
            Ok(mut child) => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
                true
            }
            Err(_) => false,
        }
    }

    fn request_daemon_rebootstrap() -> bool {
        rpc_call(&json!({ "rebootstrap": true }), Duration::from_secs(2))
            .and_then(|r| r.get("rebootstrapping").and_then(Value::as_bool))
            == Some(true)
    }

    fn write_launch_agent_plist(binary_path: &Path) -> Result<PathBuf, String> {
        let plist = plist_path();
        if let Some(parent) = plist.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
        }
        let sock = socket_path();
        if let Some(parent) = sock.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }

        let xml = render_plist_xml(&binary_path.display().to_string());
        fs::write(&plist, xml)
            .map_err(|e| format!("failed to write '{}': {}", plist.display(), e))?;
        let _ = fs::set_permissions(&plist, fs::Permissions::from_mode(0o644));
        Ok(plist)
    }

    /// Perform a full `launchctl bootout` + `launchctl bootstrap` cycle so macOS 15+ `launchd`
    /// refreshes its Managed Lightweight Code Requirement (LWCR) whenever the binary changes
    /// instead of locking the agent in `EX_CONFIG (78) / needs LWCR update`.
    fn bootout_and_bootstrap_agent(plist: &Path) -> Result<String, String> {
        crate::ui::stop_companion_process();

        let sock = socket_path();
        if sock.exists() && ping_daemon().is_some() {
            let _ = rpc_call(&json!({ "reload": true }), Duration::from_secs(2));
            for _ in 0..25 {
                if !sock.exists() || ping_daemon().is_none() {
                    break;
                }
                thread::sleep(Duration::from_millis(80));
            }
        }

        let uid = current_uid();
        let domain = format!("gui/{}", uid);
        let service = format!("{}/{}", domain, LAUNCH_AGENT_LABEL);
        let bg_service = format!("user/{}/{}", uid, LAUNCH_AGENT_LABEL);

        for svc in [&service, &bg_service] {
            let _ = Command::new("/bin/launchctl")
                .args(["bootout", svc])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = Command::new("/bin/launchctl")
            .args(["enable", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        let _ = fs::remove_file(&sock);

        let mut last_boot_err = String::new();
        let mut boot_ok = false;
        for attempt in 0..8 {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(250));
            }
            let boot = Command::new("/bin/launchctl")
                .args(["bootstrap", &domain])
                .arg(plist)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .map_err(|e| format!("failed to invoke launchctl bootstrap: {}", e))?;
            if boot.status.success() {
                boot_ok = true;
                break;
            }
            last_boot_err = String::from_utf8_lossy(&boot.stderr).trim().to_string();
            let err_lower = last_boot_err.to_ascii_lowercase();
            if err_lower.contains("already bootstrapped") || err_lower.contains("already loaded") {
                let _ = Command::new("/bin/launchctl")
                    .args(["bootout", &service])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                continue;
            }
            if !last_boot_err.contains("Input/output error") && !err_lower.contains("in progress") {
                break;
            }
        }

        if !boot_ok {
            let caller_session = macos_session_name();
            return Err(format!(
                "launchctl bootstrap {} failed (caller session: '{}'): {} — run 'gemini-unbox install' once directly in your macOS GUI Terminal so launchd starts the agent inside your Aqua session",
                domain, caller_session, last_boot_err
            ));
        }

        let _ = Command::new("/bin/launchctl")
            .args(["kickstart", "-k", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        for _ in 0..50 {
            if let Some((session, _)) = ping_daemon() {
                return Ok(session);
            }
            thread::sleep(Duration::from_millis(50));
        }

        Err("LaunchAgent bootstrapped, but runner.sock did not respond within 2.5s".to_string())
    }

    pub fn run_detached_rebootstrap() -> Result<(), String> {
        let lock_path = config_dir().join("rebootstrap.lock");
        let Some(_lock) = crate::fs_store::ProcessFileLock::try_acquire(&lock_path) else {
            return Ok(());
        };
        unsafe {
            let _ = libc::setsid();
        }
        // Give any in-flight runner.sock RPC response time to flush cleanly before bootout.
        thread::sleep(Duration::from_millis(350));

        let plist = {
            let p = plist_path();
            if p.is_file() {
                p
            } else {
                write_launch_agent_plist(&installed_or_current_binary_path())?
            }
        };
        let _ = bootout_and_bootstrap_agent(&plist)?;
        super::ensure_companion_running();
        Ok(())
    }

    pub fn reload_running_daemon() -> Option<String> {
        let old_pid = ping_daemon_with_pid().and_then(|(_, _, p)| p);
        if request_daemon_rebootstrap() {
            for _ in 0..60 {
                thread::sleep(Duration::from_millis(60));
                if let Some((session, _, new_pid)) = ping_daemon_with_pid()
                    && new_pid.is_some()
                    && new_pid != old_pid
                {
                    return Some(session);
                }
            }
            return None;
        }

        // Never kill or send KeepAlive-only reload from inside a Seatbelt sandbox when talking to
        // an older pre-v0.1.7 daemon, because Seatbelt cannot run `launchctl bootstrap` to refresh LWCR.
        if crate::exec::is_macos_sandboxed() {
            return None;
        }

        let plist = {
            let p = plist_path();
            if p.is_file() {
                p
            } else {
                write_launch_agent_plist(&installed_or_current_binary_path()).ok()?
            }
        };
        bootout_and_bootstrap_agent(&plist).ok()
    }

    pub fn install_launch_agent(binary_path: &Path) -> Result<String, String> {
        let plist = write_launch_agent_plist(binary_path)?;

        let inside_runner = std::env::var_os("GEMINI_UNBOX_INSIDE_RUNNER")
            .is_some_and(|v| v == "1")
            || std::env::var_os("XPC_SERVICE_NAME")
                .and_then(|v| v.into_string().ok())
                .is_some_and(|s| s == LAUNCH_AGENT_LABEL);
        if inside_runner {
            if spawn_rebootstrap_helper(binary_path) {
                return Ok("Aqua (scheduled LWCR LaunchAgent re-bootstrap)".to_string());
            }
            return Err("failed to spawn detached LaunchAgent re-bootstrap helper".to_string());
        }

        if crate::exec::is_macos_sandboxed()
            && let Some(session) = reload_running_daemon()
        {
            return Ok(session);
        }

        bootout_and_bootstrap_agent(&plist)
    }

    pub fn uninstall_launch_agent() -> Result<(), String> {
        crate::ui::stop_companion_process();
        let uid = current_uid();
        let service = format!("gui/{}/{}", uid, LAUNCH_AGENT_LABEL);
        let _ = Command::new("/bin/launchctl")
            .args(["bootout", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        let plist = plist_path();
        if plist.exists() {
            let _ = fs::remove_file(&plist);
        }
        let sock = socket_path();
        if sock.exists() {
            let _ = fs::remove_file(&sock);
        }
        Ok(())
    }

    pub fn ensure_daemon_loaded_best_effort() {
        if ping_daemon().is_some() {
            return;
        }
        let plist = plist_path();
        if !plist.exists() {
            return;
        }
        let uid = current_uid();
        let domain = format!("gui/{}", uid);
        let service = format!("{}/{}", domain, LAUNCH_AGENT_LABEL);
        if Command::new("/bin/launchctl")
            .args(["kickstart", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            for _ in 0..20 {
                if ping_daemon().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        if !crate::exec::is_macos_sandboxed() {
            let _ = bootout_and_bootstrap_agent(&plist);
        }
    }

    pub fn render_plist_xml(bin_path: &str) -> String {
        let escaped_bin = xml_escape(bin_path);
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\">\n\
             <dict>\n  \
               <key>Label</key>\n  \
               <string>{label}</string>\n  \
               <key>ProgramArguments</key>\n  \
               <array>\n    \
                 <string>{bin}</string>\n    \
                 <string>--runner-daemon</string>\n  \
               </array>\n  \
               <key>EnvironmentVariables</key>\n  \
               <dict>\n    \
                 <key>GEMINI_UNBOX_INSIDE_RUNNER</key>\n    \
                 <string>1</string>\n  \
               </dict>\n  \
               <key>LimitLoadToSessionType</key>\n  \
               <string>Aqua</string>\n  \
               <key>AbandonProcessGroup</key>\n  \
               <true/>\n  \
               <key>RunAtLoad</key>\n  \
               <true/>\n  \
               <key>KeepAlive</key>\n  \
               <true/>\n  \
               <key>ThrottleInterval</key>\n  \
               <integer>1</integer>\n\
             </dict>\n\
             </plist>\n",
            label = LAUNCH_AGENT_LABEL,
            bin = escaped_bin
        )
    }

    fn xml_escape(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        for ch in raw.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                _ => out.push(ch),
            }
        }
        out
    }

    fn current_uid() -> String {
        unsafe { libc::getuid() }.to_string()
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    LAUNCH_AGENT_LABEL, ensure_daemon_loaded_best_effort, install_launch_agent, ping_daemon,
    reload_running_daemon, run_daemon_loop, run_detached_rebootstrap, uninstall_launch_agent,
};

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::imp::render_plist_xml;
    use std::fs;
    use std::process::Command;

    #[test]
    fn generated_launch_agent_plist_passes_macos_plutil_lint() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("io.gemini-unbox.runner.plist");
        let xml = render_plist_xml("/Users/test/.local/bin/gemini-unbox");
        assert!(xml.contains("<key>AbandonProcessGroup</key>"));
        fs::write(&tmp, xml).unwrap();
        let status = Command::new("/usr/bin/plutil")
            .args(["-lint", &tmp.display().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }
}
