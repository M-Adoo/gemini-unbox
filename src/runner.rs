//! Real-time macOS `Aqua` GUI session runner (`LaunchAgent` + local `0600` Unix Domain Socket).
//!
//! Bridges two critical macOS `Aqua` session capabilities when Gemini Desktop App spawns Local MCP
//! stdio servers in a `Background` launchd session:
//! 1. Live `login.keychain-db` access for `gh`, `glab`, `git` credential helpers, and cloud CLIs.
//! 2. Hosting the single-instance, non-blocking bottom-right companion capsule (`--companion`)
//!    inside the user's `Aqua` desktop session.

#[cfg(target_os = "macos")]
mod imp {
    use crate::exec::{ExecResult, run_command_direct};
    use crate::json::{self, JsonValue};
    use crate::policy::{default_config_dir, user_home_dir};
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    pub const LAUNCH_AGENT_LABEL: &str = "io.gemini-unbox.runner";
    static ACTIVE_EXEC_JOBS: AtomicUsize = AtomicUsize::new(0);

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

    pub fn socket_path() -> PathBuf {
        default_config_dir(&user_home_dir()).join("runner.sock")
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

        let listener = UnixListener::bind(&sock)
            .map_err(|e| format!("failed to bind '{}': {}", sock.display(), e))?;
        let _ = fs::set_permissions(&sock, fs::Permissions::from_mode(0o600));

        // Ensure the non-blocking Aqua companion capsule is running unless hidden by user.
        crate::dialog::spawn_companion_if_enabled();
        crate::update::maybe_spawn_background_update_check();

        // Periodic Aqua timer thread so 12h update checks run even when MCP/companion are idle.
        thread::spawn(|| {
            loop {
                thread::sleep(Duration::from_secs(30 * 60));
                crate::update::maybe_spawn_background_update_check();
            }
        });

        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let _ = handle_client(stream);
            });
        }
        Ok(())
    }

    fn handle_client(mut stream: UnixStream) -> Option<()> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let mut line = String::new();
        {
            let mut reader = BufReader::new(stream.try_clone().ok()?);
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
        }
        let req = json::parse(line.trim()).ok()?;

        if matches!(req.get("ping"), Some(JsonValue::Bool(true))) {
            let session = query_launchctl_managername();
            let resp = JsonValue::obj(vec![
                ("ok", JsonValue::Bool(true)),
                ("session", JsonValue::str(session)),
                ("version", JsonValue::str(env!("CARGO_PKG_VERSION"))),
                ("pid", JsonValue::Int(std::process::id() as i64)),
            ]);
            let _ = writeln!(stream, "{}", resp.to_json_string());
            let _ = stream.flush();
            return Some(());
        }

        if matches!(req.get("ensure_companion"), Some(JsonValue::Bool(true))) {
            crate::dialog::spawn_companion_if_enabled();
            let resp = JsonValue::obj(vec![("ok", JsonValue::Bool(true))]);
            let _ = writeln!(stream, "{}", resp.to_json_string());
            let _ = stream.flush();
            return Some(());
        }

        if matches!(req.get("trigger_update_tick"), Some(JsonValue::Bool(true))) {
            crate::update::spawn_update_tick_process_now();
            let resp = JsonValue::obj(vec![("ok", JsonValue::Bool(true))]);
            let _ = writeln!(stream, "{}", resp.to_json_string());
            let _ = stream.flush();
            return Some(());
        }

        if matches!(req.get("reload"), Some(JsonValue::Bool(true))) {
            let resp = JsonValue::obj(vec![("ok", JsonValue::Bool(true))]);
            let _ = writeln!(stream, "{}", resp.to_json_string());
            let _ = stream.flush();
            // Drain any in-flight command (such as self-install invoked via MCP!) before exiting
            // so its stdout/stderr response is delivered cleanly back to the MCP caller.
            thread::spawn(|| {
                for _ in 0..300 {
                    if ACTIVE_EXEC_JOBS.load(Ordering::SeqCst) == 0 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                crate::dialog::stop_companion_process();
                let _ = fs::remove_file(socket_path());
                std::process::exit(0);
            });
            return Some(());
        }

        let argv: Vec<String> = req
            .get("argv")?
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        let cwd = req.get("cwd")?.as_str()?;
        let timeout_secs = req
            .get("timeout_secs")
            .and_then(|v| v.as_i64())
            .map(|n| n.max(1) as u64);

        let _job_guard = ActiveJobGuard::acquire();
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let resp = match run_command_direct(&argv, Path::new(cwd), timeout_secs) {
            Ok(res) => JsonValue::obj(vec![
                ("ok", JsonValue::Bool(true)),
                (
                    "exit_code",
                    res.exit_code
                        .map(|c| JsonValue::Int(i64::from(c)))
                        .unwrap_or(JsonValue::Null),
                ),
                ("timed_out", JsonValue::Bool(res.timed_out)),
                ("stdout", JsonValue::str(res.stdout)),
                ("stderr", JsonValue::str(res.stderr)),
                ("stdout_truncated", JsonValue::Bool(res.stdout_truncated)),
                ("stderr_truncated", JsonValue::Bool(res.stderr_truncated)),
                (
                    "shell_syntax_hint",
                    res.shell_syntax_hint
                        .map(JsonValue::str)
                        .unwrap_or(JsonValue::Null),
                ),
            ]),
            Err(err) => JsonValue::obj(vec![
                ("ok", JsonValue::Bool(false)),
                ("error", JsonValue::str(err)),
            ]),
        };

        let _ = writeln!(stream, "{}", resp.to_json_string());
        let _ = stream.flush();
        Some(())
    }

    pub fn try_ensure_companion_via_daemon() -> bool {
        let sock = socket_path();
        if !sock.exists() {
            return false;
        }
        let Ok(mut stream) = UnixStream::connect(&sock) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let req = JsonValue::obj(vec![("ensure_companion", JsonValue::Bool(true))]);
        if writeln!(stream, "{}", req.to_json_string()).is_err() || stream.flush().is_err() {
            return false;
        }
        let mut line = String::new();
        if BufReader::new(stream).read_line(&mut line).is_err() {
            return false;
        }
        json::parse(line.trim())
            .ok()
            .and_then(|r| r.get("ok").cloned())
            == Some(JsonValue::Bool(true))
    }

    pub fn try_trigger_update_tick_via_daemon() -> bool {
        let sock = socket_path();
        if !sock.exists() {
            return false;
        }
        let Ok(mut stream) = UnixStream::connect(&sock) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let req = JsonValue::obj(vec![("trigger_update_tick", JsonValue::Bool(true))]);
        if writeln!(stream, "{}", req.to_json_string()).is_err() || stream.flush().is_err() {
            return false;
        }
        let mut line = String::new();
        if BufReader::new(stream).read_line(&mut line).is_err() {
            return false;
        }
        json::parse(line.trim())
            .ok()
            .and_then(|r| r.get("ok").cloned())
            == Some(JsonValue::Bool(true))
    }

    pub fn try_exec_via_daemon(
        argv: &[String],
        cwd: &Path,
        timeout_secs: Option<u64>,
    ) -> Option<Result<ExecResult, String>> {
        let sock = socket_path();
        if !sock.exists() {
            return None;
        }
        let mut stream = UnixStream::connect(&sock).ok()?;
        let wait_secs = timeout_secs.unwrap_or(60).clamp(1, 300) + 10;
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        let _ = stream.set_read_timeout(Some(Duration::from_secs(wait_secs)));

        let mut fields = vec![
            (
                "argv",
                JsonValue::Array(argv.iter().map(JsonValue::str).collect()),
            ),
            ("cwd", JsonValue::str(cwd.display().to_string())),
        ];
        if let Some(t) = timeout_secs {
            fields.push(("timeout_secs", JsonValue::Int(t as i64)));
        }
        let req = JsonValue::obj(fields);
        if writeln!(stream, "{}", req.to_json_string()).is_err() || stream.flush().is_err() {
            return None;
        }

        let mut line = String::new();
        let mut reader = BufReader::new(stream);
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let resp = json::parse(line.trim()).ok()?;
        if !matches!(resp.get("ok"), Some(JsonValue::Bool(true))) {
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("runner daemon execution failed")
                .to_string();
            return Some(Err(err));
        }

        let exit_code = resp
            .get("exit_code")
            .and_then(|v| v.as_i64())
            .map(|n| n as i32);
        let timed_out = matches!(resp.get("timed_out"), Some(JsonValue::Bool(true)));
        let stdout = resp
            .get("stdout")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let stderr = resp
            .get("stderr")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let stdout_truncated = matches!(resp.get("stdout_truncated"), Some(JsonValue::Bool(true)));
        let stderr_truncated = matches!(resp.get("stderr_truncated"), Some(JsonValue::Bool(true)));
        let shell_syntax_hint = resp
            .get("shell_syntax_hint")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        Some(Ok(ExecResult {
            exit_code,
            timed_out,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            shell_syntax_hint,
        }))
    }

    pub fn ping_daemon_with_pid() -> Option<(String, String, Option<i64>)> {
        let sock = socket_path();
        let mut stream = UnixStream::connect(&sock).ok()?;
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let req = JsonValue::obj(vec![("ping", JsonValue::Bool(true))]);
        writeln!(stream, "{}", req.to_json_string()).ok()?;
        stream.flush().ok()?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).ok()?;
        let resp = json::parse(line.trim()).ok()?;
        if !matches!(resp.get("ok"), Some(JsonValue::Bool(true))) {
            return None;
        }
        let session = resp
            .get("session")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let version = resp
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let pid = resp.get("pid").and_then(|v| v.as_i64());
        Some((session, version, pid))
    }

    pub fn ping_daemon() -> Option<(String, String)> {
        ping_daemon_with_pid().map(|(s, v, _)| (s, v))
    }

    /// Ask an already-running `KeepAlive` Aqua daemon to exit cleanly (or terminate older
    /// daemons lacking `reload`) so `launchd` immediately respawns the new binary in Aqua.
    pub fn reload_running_daemon() -> Option<String> {
        crate::dialog::stop_companion_process();
        let old_pid = ping_daemon_with_pid().and_then(|(_, _, p)| p);
        let sock = socket_path();
        if let Ok(mut stream) = UnixStream::connect(&sock) {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let req = JsonValue::obj(vec![("reload", JsonValue::Bool(true))]);
            let _ = writeln!(stream, "{}", req.to_json_string());
            let _ = stream.flush();
        }

        thread::sleep(Duration::from_millis(120));
        let still_old = match ping_daemon_with_pid() {
            Some((_, _, None)) => true,
            Some((_, _, Some(cur))) if Some(cur) == old_pid => true,
            _ => false,
        };
        if still_old && let Ok(uid) = current_uid() {
            let _ = Command::new("/usr/bin/pkill")
                .args(["-u", &uid, "-f", "gemini-unbox --runner-daemon"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }

        for _ in 0..40 {
            thread::sleep(Duration::from_millis(60));
            if let Some((session, _, new_pid)) = ping_daemon_with_pid()
                && new_pid.is_some()
                && new_pid != old_pid
            {
                return Some(session);
            }
        }
        None
    }

    pub fn install_launch_agent(binary_path: &Path) -> Result<String, String> {
        crate::dialog::stop_companion_process();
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

        let inside_runner = std::env::var_os("GEMINI_UNBOX_INSIDE_RUNNER")
            .is_some_and(|v| v == "1")
            || std::env::var_os("XPC_SERVICE_NAME")
                .and_then(|v| v.into_string().ok())
                .is_some_and(|s| s == LAUNCH_AGENT_LABEL);
        if inside_runner {
            if let Ok(mut stream) = UnixStream::connect(&sock) {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let req = JsonValue::obj(vec![("reload", JsonValue::Bool(true))]);
                let _ = writeln!(stream, "{}", req.to_json_string());
                let _ = stream.flush();
            }
            return Ok("Aqua (KeepAlive reload)".to_string());
        }

        if ping_daemon_with_pid().is_some()
            && let Some(session) = reload_running_daemon()
        {
            return Ok(session);
        }

        let uid = current_uid()?;
        let domain = format!("gui/{}", uid);
        let service = format!("{}/{}", domain, LAUNCH_AGENT_LABEL);
        let bg_service = format!("user/{}/{}", uid, LAUNCH_AGENT_LABEL);

        if Command::new("/bin/launchctl")
            .args(["kickstart", "-k", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            for _ in 0..60 {
                if let Some((session, _)) = ping_daemon() {
                    return Ok(session);
                }
                thread::sleep(Duration::from_millis(50));
            }
        }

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
        for attempt in 0..6 {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(250));
            }
            let boot = Command::new("/bin/launchctl")
                .args(["bootstrap", &domain])
                .arg(&plist)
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
            if !last_boot_err.contains("Input/output error") {
                break;
            }
        }

        if !boot_ok {
            let caller_session = query_launchctl_managername();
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

        for _ in 0..40 {
            if let Some((session, _)) = ping_daemon() {
                return Ok(session);
            }
            thread::sleep(Duration::from_millis(50));
        }

        Err("LaunchAgent bootstrapped, but runner.sock did not respond within 2s".to_string())
    }

    pub fn uninstall_launch_agent() -> Result<(), String> {
        crate::dialog::stop_companion_process();
        if let Ok(uid) = current_uid() {
            let service = format!("gui/{}/{}", uid, LAUNCH_AGENT_LABEL);
            let _ = Command::new("/bin/launchctl")
                .args(["bootout", &service])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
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
        let Ok(uid) = current_uid() else {
            return;
        };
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
        let _ = Command::new("/bin/launchctl")
            .args(["bootstrap", &domain])
            .arg(&plist)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for _ in 0..20 {
            if ping_daemon().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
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

    fn current_uid() -> Result<String, String> {
        let out = Command::new("/usr/bin/id")
            .arg("-u")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .map_err(|e| format!("failed to run 'id -u': {}", e))?;
        let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if uid.is_empty() {
            Err("empty UID from 'id -u'".to_string())
        } else {
            Ok(uid)
        }
    }

    fn query_launchctl_managername() -> String {
        Command::new("/bin/launchctl")
            .arg("managername")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    }
}

#[cfg(target_os = "macos")]
pub use imp::*;

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::process::Command;

    #[test]
    fn generated_launch_agent_plist_passes_macos_plutil_lint() {
        let tmp = env::temp_dir().join(format!("gemini_unbox_{}.plist", std::process::id()));
        let xml = render_plist_xml("/Users/test/.local/bin/gemini-unbox");
        fs::write(&tmp, xml).unwrap();
        let status = Command::new("/usr/bin/plutil")
            .args(["-lint", &tmp.display().to_string()])
            .status()
            .unwrap();
        let _ = fs::remove_file(&tmp);
        assert!(status.success());
    }
}
