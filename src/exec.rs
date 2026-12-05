//! Layer 2: Direct `argv` OS process execution (no shell), cross-platform toolchain `PATH`
//! discovery, `env.json` variable injection, process-group timeout termination, bounded output
//! capture, and macOS launchd session inspection.
//!
//! Depends only on `L0` (`paths`) and `L1` (`policy`, `env_bridge`) — zero upward dependencies
//! on `runner` or `ui`.

use crate::env_bridge::{EnvBridge, default_env_bridge_path};
use crate::paths::{raw_paths_equal, user_home_dir};
use crate::policy::is_path_qualified;
use std::env;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_TIMEOUT_SECS: u64 = 300;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

const SHELL_OPERATOR_TOKENS: &[&str] = &["|", "||", "&&", ";", ">", ">>", "<", "2>", "&>"];

#[derive(Debug, Clone)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub shell_syntax_hint: Option<String>,
}

pub struct BoundedSpawnOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ActiveExecRecord {
    pid: u32,
    label: String,
    started_secs: u64,
}

pub fn active_exec_path() -> PathBuf {
    crate::paths::config_dir().join("active_exec.json")
}

/// Read any currently executing host command label (auto-expiring stale records >180s).
pub fn current_active_command_label() -> Option<String> {
    let path = active_exec_path();
    let raw = std::fs::read_to_string(&path).ok()?;
    let rec: ActiveExecRecord = serde_json::from_str(&raw).ok()?;
    let now = crate::fs_store::now_unix_secs();
    if now.saturating_sub(rec.started_secs) > 180 {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(rec.label)
}

struct ActiveExecGuard {
    #[cfg(not(test))]
    pid: u32,
}

impl ActiveExecGuard {
    fn start(argv: &[String]) -> Self {
        #[cfg(not(test))]
        {
            let pid = std::process::id();
            let prog = argv
                .first()
                .and_then(|s| s.rsplit(['/', '\\']).next())
                .unwrap_or("exec");
            let raw_label = match argv.get(1) {
                Some(sub) if !sub.starts_with('-') => format!("{} {}…", prog, sub),
                _ => format!("{}…", prog),
            };
            let label = crate::paths::truncate_end(&raw_label, 18);
            let rec = ActiveExecRecord {
                pid,
                label,
                started_secs: crate::fs_store::now_unix_secs(),
            };
            let path = active_exec_path();
            if let Ok(json) = serde_json::to_string(&rec) {
                let _ = crate::fs_store::write_private_bytes_atomic(&path, json.as_bytes());
            }
            Self { pid }
        }
        #[cfg(test)]
        {
            let _ = argv;
            Self {}
        }
    }
}

impl Drop for ActiveExecGuard {
    fn drop(&mut self) {
        #[cfg(not(test))]
        {
            let path = active_exec_path();
            if let Ok(raw) = std::fs::read_to_string(&path)
                && let Ok(rec) = serde_json::from_str::<ActiveExecRecord>(&raw)
                && rec.pid == self.pid
            {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

pub fn run_command_direct(
    argv: &[String],
    cwd: &Path,
    timeout_secs: Option<u64>,
) -> Result<ExecResult, String> {
    let _active_guard = ActiveExecGuard::start(argv);
    let timeout = Duration::from_secs(
        timeout_secs
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS),
    );

    let out = spawn_and_capture_bounded(
        &argv[0],
        &argv[1..],
        cwd,
        timeout,
        MAX_OUTPUT_BYTES,
        MAX_OUTPUT_BYTES,
        false,
    )?;

    let shell_syntax_hint = if argv
        .iter()
        .skip(1)
        .any(|a| SHELL_OPERATOR_TOKENS.contains(&a.as_str()))
    {
        Some(
            "Note: gemini-unbox executes argv directly without a shell, so operators like |, &&, or > were passed as literal arguments. Split pipelines into separate tool calls or use native CLI flags.".to_string(),
        )
    } else {
        None
    };

    Ok(ExecResult {
        exit_code: out.exit_code,
        timed_out: out.timed_out,
        stdout: out.stdout,
        stderr: out.stderr,
        stdout_truncated: out.stdout_truncated,
        stderr_truncated: out.stderr_truncated,
        shell_syntax_hint,
    })
}

/// Shared direct process runner with host `PATH`/`env.json` injection, process-group timeout
/// cleanup, and bounded stdout/stderr capture.
pub fn spawn_and_capture_bounded<S: AsRef<str>>(
    program: &str,
    args: &[S],
    cwd: &Path,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
    hide_window_on_windows: bool,
) -> Result<BoundedSpawnOutput, String> {
    let host_path = build_host_path();
    let program_path = resolve_executable(program, &host_path);

    let mut cmd = Command::new(&program_path);
    for a in args {
        cmd.arg(a.as_ref());
    }
    cmd.current_dir(cwd)
        .env("PATH", &host_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Isolate child into its own process group so timeouts terminate grandchild pipe holders too.
        cmd.process_group(0);
    }

    #[cfg(windows)]
    if hide_window_on_windows {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = hide_window_on_windows;

    #[cfg(target_os = "macos")]
    let mut has_ssh_sock = env::var_os("SSH_AUTH_SOCK").is_some_and(|v| !v.is_empty());
    if let Ok(bridge) = EnvBridge::load(&default_env_bridge_path()) {
        for (k, v) in bridge.env_for_program(program) {
            #[cfg(target_os = "macos")]
            if k == "SSH_AUTH_SOCK" && !v.is_empty() {
                has_ssh_sock = true;
            }
            cmd.env(k, v);
        }
    }

    #[cfg(target_os = "macos")]
    if !has_ssh_sock && let Some(sock) = discover_macos_ssh_auth_sock() {
        cmd.env("SSH_AUTH_SOCK", sock);
    }

    #[cfg(not(windows))]
    if env::var_os("SSL_CERT_FILE").is_none()
        && let Some(cert_path) = default_ssl_cert_file()
    {
        cmd.env("SSL_CERT_FILE", cert_path);
    }

    let mut child = cmd.spawn().map_err(|e| {
        format!(
            "failed to spawn '{}': {}. Make sure '{}' is installed on the host PATH.",
            program, e, program
        )
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = thread::spawn(move || read_bounded(stdout_pipe, stdout_limit));
    let stderr_handle = thread::spawn(move || read_bounded(stderr_pipe, stderr_limit));

    let start = Instant::now();
    let mut timed_out = false;
    let exit_code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    kill_child_tree(&mut child);
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                kill_child_tree(&mut child);
                return Err(format!("failed while waiting for '{}': {}", program, e));
            }
        }
    };

    let (stdout_bytes, stdout_truncated) = stdout_handle.join().unwrap_or_default();
    let (stderr_bytes, stderr_truncated) = stderr_handle.join().unwrap_or_default();

    Ok(BoundedSpawnOutput {
        exit_code,
        timed_out,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        stdout_truncated,
        stderr_truncated,
    })
}

fn kill_child_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        if pid > 0 {
            unsafe {
                let _ = libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

fn read_bounded<R: Read>(pipe: Option<R>, limit: usize) -> (Vec<u8>, bool) {
    let Some(mut reader) = pipe else {
        return (Vec::new(), false);
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < limit {
                    let take = (limit - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (buf, truncated)
}

/// Build an enriched host `PATH` so GUI-spawned MCP processes on macOS and Windows
/// automatically find Homebrew, mise, Cargo, uv, Scoop, WinGet, Git, and GitHub CLI binaries.
pub fn build_host_path() -> OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let home = user_home_dir();

    for candidate in extra_toolchain_dirs(&home) {
        if candidate.is_dir() && !dirs.iter().any(|d| raw_paths_equal(d, &candidate)) {
            dirs.push(candidate);
        }
    }

    if let Some(existing) = env::var_os("PATH") {
        for part in env::split_paths(&existing) {
            if !part.as_os_str().is_empty() && !dirs.iter().any(|d| raw_paths_equal(d, &part)) {
                dirs.push(part);
            }
        }
    } else {
        #[cfg(not(windows))]
        for fallback in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            dirs.push(PathBuf::from(fallback));
        }
    }

    env::join_paths(&dirs).unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
}

/// Resolve a bare program name across `host_path` (supporting Windows `.exe`/`.cmd`/`.bat`).
pub fn resolve_executable(prog: &str, host_path: &OsString) -> PathBuf {
    if is_path_qualified(prog) {
        return PathBuf::from(prog);
    }

    #[cfg(windows)]
    let extensions: &[&str] = if Path::new(prog).extension().is_some() {
        &[""]
    } else {
        &[".exe", ".cmd", ".bat", ".com", ""]
    };

    #[cfg(not(windows))]
    let extensions: &[&str] = &[""];

    for dir in env::split_paths(host_path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for ext in extensions {
            let file_name = if ext.is_empty() {
                prog.to_string()
            } else {
                format!("{}{}", prog, ext)
            };
            let candidate = dir.join(file_name);
            if is_executable_file(&candidate) {
                return candidate;
            }
        }
    }

    PathBuf::from(prog)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Single shared query for the current macOS `launchctl managername` (`"Aqua"`, `"Background"`, etc.).
#[cfg(target_os = "macos")]
pub fn macos_session_name() -> String {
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

#[cfg(target_os = "macos")]
pub fn is_macos_aqua_session() -> bool {
    macos_session_name() == "Aqua"
}

/// Detect whether the current process is confined inside a macOS Seatbelt sandbox
/// (such as Gemini Desktop App's MCP stdio subprocess, which reports `"Aqua"` via
/// `launchctl managername` yet cannot connect to WindowServer to render `NSPanel` windows).
#[cfg(target_os = "macos")]
pub fn is_macos_sandboxed() -> bool {
    unsafe extern "C" {
        fn sandbox_check(
            pid: libc::pid_t,
            operation: *const libc::c_char,
            sandbox_filter_type: libc::c_int,
        ) -> libc::c_int;
    }
    // SANDBOX_FILTER_NONE = 0: returns >0 when sandboxed, 0 when unsandboxed.
    unsafe { sandbox_check(libc::getpid(), std::ptr::null(), 0) > 0 }
}

/// True only when running inside an unsandboxed macOS `Aqua` GUI session capable of
/// connecting to WindowServer to render `NSPanel` companion capsules and toast banners.
#[cfg(target_os = "macos")]
pub fn can_host_macos_gui() -> bool {
    is_macos_aqua_session() && !is_macos_sandboxed()
}

#[cfg(target_os = "macos")]
fn discover_macos_ssh_auth_sock() -> Option<String> {
    let out = Command::new("/bin/launchctl")
        .args(["getenv", "SSH_AUTH_SOCK"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !s.is_empty() && Path::new(&s).exists() {
        Some(s)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn extra_toolchain_dirs(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".local").join("share").join("mise").join("shims"),
        home.join(".cargo").join("bin"),
        home.join(".local").join("bin"),
        home.join(".bun").join("bin"),
        home.join(".deno").join("bin"),
        home.join("go").join("bin"),
        home.join(".orbstack").join("bin"),
        home.join(".rd").join("bin"),
        home.join(".volta").join("bin"),
        home.join(".asdf").join("shims"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/opt/homebrew/sbin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/local/share/mise/shims"),
    ]
}

#[cfg(windows)]
fn extra_toolchain_dirs(home: &Path) -> Vec<PathBuf> {
    let mut v = vec![
        home.join(".cargo").join("bin"),
        home.join(".local").join("bin"),
        home.join("scoop").join("shims"),
        home.join("go").join("bin"),
        home.join(".bun").join("bin"),
        home.join(".deno").join("bin"),
        home.join(".volta").join("bin"),
    ];
    if let Some(local_appdata) = env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        let la = PathBuf::from(local_appdata);
        v.push(la.join("Microsoft").join("WinGet").join("Links"));
        v.push(la.join("mise").join("shims"));
        v.push(la.join("Programs").join("Git").join("cmd"));
    }
    if let Some(appdata) = env::var_os("APPDATA").filter(|s| !s.is_empty()) {
        v.push(PathBuf::from(appdata).join("npm"));
    }
    let program_files = env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    v.push(program_files.join("Git").join("cmd"));
    v.push(program_files.join("Git").join("bin"));
    v.push(program_files.join("GitHub CLI"));
    v.push(program_files.join("nodejs"));
    v.push(
        program_files
            .join("Docker")
            .join("Docker")
            .join("resources")
            .join("bin"),
    );
    v
}

#[cfg(not(windows))]
fn default_ssl_cert_file() -> Option<&'static str> {
    const CANDIDATES: &[&str] = &[
        "/etc/ssl/cert.pem",
        "/opt/homebrew/etc/ca-certificates/cert.pem",
        "/etc/ssl/certs/ca-certificates.crt",
    ];
    CANDIDATES.iter().copied().find(|p| Path::new(p).is_file())
}
