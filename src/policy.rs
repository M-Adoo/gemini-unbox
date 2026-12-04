//! Zero-assumption workspace & command policy, user allowlist persistence,
//! syntactic scope rules, and structural workspace confinement.

use crate::json::{self, JsonValue};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeRule {
    /// Authorize only the workspace directory (used when command rule is already allowed).
    FolderOnly,
    /// Match any command whose normalized program & leading tokens match this prefix.
    Prefix(Vec<String>),
    /// Match only this exact token-for-token command invocation.
    Exact(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct ScopeOption {
    #[allow(dead_code)]
    pub label: String,
    pub rule: ScopeRule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastPassMatch {
    Prefix(Vec<String>),
    Exact(Vec<String>),
}

impl FastPassMatch {
    pub fn kind_str(&self) -> &'static str {
        match self {
            FastPassMatch::Prefix(_) => "allowed_prefix",
            FastPassMatch::Exact(_) => "allowed_exact",
        }
    }

    pub fn tokens(&self) -> &[String] {
        match self {
            FastPassMatch::Prefix(t) | FastPassMatch::Exact(t) => t.as_slice(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PolicyDecision {
    FastPass(FastPassMatch),
    NeedsApproval {
        cwd_authorized: bool,
        cmd_already_covered: bool,
        external_path_arg: Option<String>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct SavedConfig {
    pub allowed_roots: Vec<String>,
    pub allowed_prefixes: Vec<Vec<String>>,
    pub allowed_exact: Vec<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct PolicyConfig {
    /// Optional static CLI / env root overrides (`--root` or `GEMINI_UNBOX_ALLOWED_ROOTS`).
    /// Empty by default — zero directories or commands are ever pre-assumed!
    pub allowed_roots: Vec<PathBuf>,
    pub allowlist_path: PathBuf,
}

pub fn user_home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
        if let Some(p) = env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(p) = env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
        if let Some(p) = env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
    }
    env::temp_dir()
}

/// Expand leading `~` (`~/...` or `~\...`) to the user's home directory.
pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return user_home_dir();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return user_home_dir().join(rest);
    }
    PathBuf::from(trimmed)
}

/// Strip Windows extended-length path prefixes (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share` -> `\\server\share`) produced by `fs::canonicalize`.
pub fn clean_canonical_string(raw: &str) -> String {
    if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", unc_rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

pub fn clean_canonical_path(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(s) if s.starts_with(r"\\?\") => PathBuf::from(clean_canonical_string(s)),
        _ => path,
    }
}

/// Normalize a bare program name by lowercasing ASCII and stripping Windows executable suffixes
/// (`.exe`, `.cmd`, `.bat`, `.com`, `.ps1`). Path-qualified executables keep their normalized path.
pub fn normalize_program_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if is_path_qualified(trimmed) {
        return trimmed.to_string();
    }
    let mut lower = trimmed.to_ascii_lowercase();
    loop {
        let stripped = lower
            .strip_suffix(".exe")
            .or_else(|| lower.strip_suffix(".cmd"))
            .or_else(|| lower.strip_suffix(".bat"))
            .or_else(|| lower.strip_suffix(".com"))
            .or_else(|| lower.strip_suffix(".ps1"));
        match stripped {
            Some(s) if !s.is_empty() => lower = s.to_string(),
            _ => break,
        }
    }
    lower
}

pub fn is_path_qualified(prog: &str) -> bool {
    prog.contains('/') || prog.contains('\\') || prog.contains(':')
}

/// Canonicalize `raw_cwd` and verify it is NOT an overly broad root (`/`, `$HOME`, `/Users`)
/// or a sensitive OS/credential directory (`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config`, `~/Library`, `/System`, `/etc`).
pub fn resolve_and_check_safe_dir(raw_cwd: &str) -> Result<PathBuf, String> {
    if raw_cwd.trim().is_empty() {
        return Err("cwd must not be empty".to_string());
    }
    let expanded = expand_tilde(raw_cwd);
    let target = fs::canonicalize(&expanded)
        .map(clean_canonical_path)
        .map_err(|e| format!("failed to resolve directory '{}': {}", raw_cwd, e))?;
    if !target.is_dir() {
        return Err(format!("'{}' is not a directory", target.display()));
    }
    validate_safe_workspace_dir(&target)?;
    Ok(target)
}

pub fn validate_safe_workspace_dir(canon: &Path) -> Result<(), String> {
    if canon.parent().is_none() {
        return Err(format!(
            "filesystem root '{}' is too broad to use as a workspace",
            canon.display()
        ));
    }

    let home = user_home_dir();
    let home_canon = fs::canonicalize(&home)
        .map(clean_canonical_path)
        .unwrap_or(home);

    if paths_match(canon, &home_canon) {
        return Err(format!(
            "home directory '{}' itself is too broad to use as a workspace; specify a project directory instead",
            canon.display()
        ));
    }
    if let Some(users_parent) = home_canon.parent()
        && paths_match(canon, users_parent)
    {
        return Err(format!(
            "top-level users directory '{}' cannot be used as a workspace",
            canon.display()
        ));
    }

    for rel in [
        ".ssh", ".gnupg", ".aws", ".kube", ".config", ".docker", "Library",
    ] {
        let sensitive = home_canon.join(rel);
        let sens_canon = fs::canonicalize(&sensitive)
            .map(clean_canonical_path)
            .unwrap_or(sensitive);
        if path_starts_with_root(canon, &sens_canon) {
            return Err(format!(
                "directory '{}' is inside protected credential/config path '{}' and cannot be used as a workspace",
                canon.display(),
                sens_canon.display()
            ));
        }
    }

    #[cfg(not(windows))]
    for sys in ["/System", "/etc", "/private/etc", "/bin", "/sbin", "/usr"] {
        let sys_path = Path::new(sys);
        if path_starts_with_root(canon, sys_path) {
            return Err(format!(
                "system directory '{}' cannot be used as a workspace",
                canon.display()
            ));
        }
    }

    #[cfg(windows)]
    {
        let temp_raw = env::temp_dir();
        let temp_canon = fs::canonicalize(&temp_raw)
            .map(clean_canonical_path)
            .unwrap_or(temp_raw);
        let is_temp_subdir =
            path_starts_with_root(canon, &temp_canon) && !paths_match(canon, &temp_canon);

        if !is_temp_subdir {
            for env_key in ["APPDATA", "LOCALAPPDATA", "SystemRoot"] {
                if let Some(val) = env::var_os(env_key).filter(|s| !s.is_empty()) {
                    let p = PathBuf::from(val);
                    let p_canon = fs::canonicalize(&p).map(clean_canonical_path).unwrap_or(p);
                    if path_starts_with_root(canon, &p_canon) {
                        return Err(format!(
                            "protected Windows directory '{}' cannot be used as a workspace",
                            canon.display()
                        ));
                    }
                }
            }
        }
    }

    Ok(())
}

impl PolicyConfig {
    pub fn from_env_and_overrides(
        cli_roots: &[PathBuf],
        cli_allowlist_path: Option<PathBuf>,
    ) -> Self {
        let home = user_home_dir();

        let allowed_roots = if !cli_roots.is_empty() {
            cli_roots.to_vec()
        } else if let Some(raw) = env::var_os("GEMINI_UNBOX_ALLOWED_ROOTS")
            .or_else(|| env::var_os("GEMINI_MCP_ALLOWED_ROOTS"))
            .filter(|s| !s.is_empty())
        {
            env::split_paths(&raw)
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| match p.to_str() {
                    Some(s) => expand_tilde(s),
                    None => p,
                })
                .collect()
        } else {
            Vec::new()
        };

        let allowlist_path = if let Some(custom) = cli_allowlist_path {
            custom
        } else if let Some(raw) = env::var_os("GEMINI_UNBOX_ALLOWLIST_PATH")
            .or_else(|| env::var_os("GEMINI_MCP_ALLOWLIST_PATH"))
            .filter(|s| !s.is_empty())
        {
            match raw.to_str() {
                Some(s) => expand_tilde(s),
                None => PathBuf::from(raw),
            }
        } else {
            default_allowlist_path(&home)
        };

        Self {
            allowed_roots,
            allowlist_path,
        }
    }

    pub fn effective_roots(&self) -> Vec<PathBuf> {
        let mut combined = self.allowed_roots.clone();
        if let Ok(cfg) = self.load_saved_config() {
            for r in cfg.allowed_roots {
                let expanded = expand_tilde(&r);
                let canon_or_raw = fs::canonicalize(&expanded)
                    .map(clean_canonical_path)
                    .unwrap_or(expanded);
                if !combined.iter().any(|existing| {
                    let ex = fs::canonicalize(existing)
                        .map(clean_canonical_path)
                        .unwrap_or_else(|_| existing.clone());
                    paths_match(&ex, &canon_or_raw)
                }) {
                    combined.push(canon_or_raw);
                }
            }
        }
        combined
    }

    pub fn display_roots(&self) -> Vec<String> {
        self.effective_roots()
            .iter()
            .map(|r| match fs::canonicalize(r) {
                Ok(c) => clean_canonical_path(c).display().to_string(),
                Err(_) => r.display().to_string(),
            })
            .collect()
    }

    pub fn load_saved_config(&self) -> Result<SavedConfig, String> {
        if !self.allowlist_path.exists() {
            return Ok(SavedConfig::default());
        }
        let content = fs::read_to_string(&self.allowlist_path).map_err(|e| {
            format!(
                "failed to read allowlist '{}': {}",
                self.allowlist_path.display(),
                e
            )
        })?;
        let parsed = json::parse(&content).map_err(|e| {
            format!(
                "invalid allowlist JSON in '{}': {}",
                self.allowlist_path.display(),
                e
            )
        })?;

        let allowed_prefixes = match parsed.get("allowed_prefixes") {
            Some(v) => parse_token_matrix(v, "allowed_prefixes")?,
            None => Vec::new(),
        };
        let allowed_exact = match parsed.get("allowed_exact") {
            Some(v) => parse_token_matrix(v, "allowed_exact")?,
            None => Vec::new(),
        };

        let mut allowed_roots = Vec::new();
        for key in ["allowed_roots", "extra_roots"] {
            if let Some(roots_arr) = parsed.get(key).and_then(|v| v.as_array()) {
                for item in roots_arr {
                    if let Some(s) = item.as_str() {
                        let trimmed = s.trim().to_string();
                        if !trimmed.is_empty() && !allowed_roots.contains(&trimmed) {
                            allowed_roots.push(trimmed);
                        }
                    }
                }
            }
        }

        Ok(SavedConfig {
            allowed_roots,
            allowed_prefixes,
            allowed_exact,
        })
    }

    pub fn ensure_allowlist_initialized(&self) -> Result<bool, String> {
        if self.allowlist_path.exists() {
            let _ = self.load_saved_config()?;
            return Ok(false);
        }
        self.save_config(&SavedConfig::default())?;
        Ok(true)
    }

    pub fn evaluate_command(&self, argv: &[String], cwd: &Path) -> Result<PolicyDecision, String> {
        validate_argv_basic(argv)?;
        let cfg = self.load_saved_config()?;
        let roots = self.effective_roots();
        let cwd_authorized = is_path_inside_roots(cwd, &roots);
        let script_or_shell = is_script_or_shell_argv(argv);

        let exact_match = if script_or_shell {
            None
        } else {
            cfg.allowed_exact
                .iter()
                .find(|rule| tokens_match_exact(argv, rule))
                .cloned()
        };

        let prefix_match = if script_or_shell {
            None
        } else {
            cfg.allowed_prefixes
                .iter()
                .find(|prefix| tokens_match_prefix(argv, prefix))
                .cloned()
        };

        // Check if any positional/flag value references a filesystem path outside authorized roots.
        let mut check_roots = roots.clone();
        if !cwd_authorized {
            check_roots.push(cwd.to_path_buf());
        }
        let external_path_arg = find_external_path_arg(&argv[1..], cwd, &check_roots);

        if cwd_authorized && !script_or_shell {
            if let Some(ref exact) = exact_match {
                return Ok(PolicyDecision::FastPass(FastPassMatch::Exact(
                    exact.clone(),
                )));
            }
            if let Some(ref prefix) = prefix_match
                && external_path_arg.is_none()
            {
                return Ok(PolicyDecision::FastPass(FastPassMatch::Prefix(
                    prefix.clone(),
                )));
            }
        }

        let cmd_already_covered = !script_or_shell
            && (exact_match.is_some() || (prefix_match.is_some() && external_path_arg.is_none()));

        Ok(PolicyDecision::NeedsApproval {
            cwd_authorized,
            cmd_already_covered,
            external_path_arg,
        })
    }

    pub fn apply_scope_rule(
        &self,
        cwd: &Path,
        authorize_cwd: bool,
        rule: &ScopeRule,
    ) -> Result<(), String> {
        if authorize_cwd {
            let _ = self.add_extra_root(&cwd.display().to_string())?;
        }
        match rule {
            ScopeRule::FolderOnly => Ok(()),
            ScopeRule::Prefix(prefix) => {
                let _ = self.add_allowlist_prefix(prefix)?;
                Ok(())
            }
            ScopeRule::Exact(exact) => {
                let _ = self.add_allowlist_exact(exact)?;
                Ok(())
            }
        }
    }

    pub fn add_allowlist_prefix(&self, prefix: &[String]) -> Result<(bool, Vec<String>), String> {
        let canonical = canonicalize_rule_tokens(prefix)?;
        if is_script_or_shell_argv(&canonical) {
            return Err(
                "shells, script interpreters, and dynamic script runners cannot be permanently allowlisted; approve per run with Allow Once"
                    .to_string(),
            );
        }
        let mut cfg = self.load_saved_config()?;
        if cfg
            .allowed_prefixes
            .iter()
            .any(|existing| rules_equal_normalized(existing, &canonical))
        {
            return Ok((false, canonical));
        }
        cfg.allowed_prefixes.push(canonical.clone());
        cfg.allowed_prefixes.sort();
        self.save_config(&cfg)?;
        Ok((true, canonical))
    }

    pub fn add_allowlist_exact(&self, exact: &[String]) -> Result<(bool, Vec<String>), String> {
        let canonical = canonicalize_rule_tokens(exact)?;
        if is_script_or_shell_argv(&canonical) {
            return Err(
                "shells, script interpreters, and dynamic script runners cannot be permanently allowlisted; approve per run with Allow Once"
                    .to_string(),
            );
        }
        let mut cfg = self.load_saved_config()?;
        if cfg
            .allowed_exact
            .iter()
            .any(|existing| rules_equal_normalized(existing, &canonical))
        {
            return Ok((false, canonical));
        }
        cfg.allowed_exact.push(canonical.clone());
        cfg.allowed_exact.sort();
        self.save_config(&cfg)?;
        Ok((true, canonical))
    }

    pub fn remove_allowlist_prefix(&self, tokens: &[String]) -> Result<bool, String> {
        let target = canonicalize_rule_tokens(tokens)?;
        let mut cfg = self.load_saved_config()?;
        let before_p = cfg.allowed_prefixes.len();
        let before_e = cfg.allowed_exact.len();
        cfg.allowed_prefixes
            .retain(|existing| !rules_equal_normalized(existing, &target));
        cfg.allowed_exact
            .retain(|existing| !rules_equal_normalized(existing, &target));
        if cfg.allowed_prefixes.len() == before_p && cfg.allowed_exact.len() == before_e {
            return Ok(false);
        }
        self.save_config(&cfg)?;
        Ok(true)
    }

    pub fn remove_specific_rule(&self, is_exact: bool, tokens: &[String]) -> Result<bool, String> {
        let target = canonicalize_rule_tokens(tokens)?;
        let mut cfg = self.load_saved_config()?;
        let changed = if is_exact {
            let before = cfg.allowed_exact.len();
            cfg.allowed_exact
                .retain(|existing| !rules_equal_normalized(existing, &target));
            cfg.allowed_exact.len() != before
        } else {
            let before = cfg.allowed_prefixes.len();
            cfg.allowed_prefixes
                .retain(|existing| !rules_equal_normalized(existing, &target));
            cfg.allowed_prefixes.len() != before
        };
        if changed {
            self.save_config(&cfg)?;
        }
        Ok(changed)
    }

    /// Compute the primary `Always Allow` promotion candidate (and whether `cwd` also needs
    /// to be added to `allowed_roots`) for a manually approved command.
    /// Returns `Ok(None)` if the command is already `FastPass` or is a shell/script interpreter.
    pub fn primary_promotion_option(
        &self,
        argv: &[String],
        cwd: &Path,
    ) -> Result<Option<(ScopeOption, bool)>, String> {
        match self.evaluate_command(argv, cwd)? {
            PolicyDecision::FastPass(_) => Ok(None),
            PolicyDecision::NeedsApproval {
                cwd_authorized,
                cmd_already_covered,
                external_path_arg,
            } => {
                let opts = build_scope_options(
                    argv,
                    cwd_authorized,
                    cmd_already_covered,
                    external_path_arg.is_some(),
                );
                Ok(opts.into_iter().next().map(|opt| (opt, !cwd_authorized)))
            }
        }
    }

    pub fn add_extra_root(&self, raw_dir: &str) -> Result<(bool, String), String> {
        let canon = resolve_and_check_safe_dir(raw_dir)?;
        let canon_str = canon.display().to_string();
        let mut cfg = self.load_saved_config()?;
        if cfg.allowed_roots.iter().any(|existing| {
            let ex_path = fs::canonicalize(expand_tilde(existing))
                .map(clean_canonical_path)
                .unwrap_or_else(|_| PathBuf::from(existing));
            paths_match(&ex_path, &canon)
        }) {
            return Ok((false, canon_str));
        }
        cfg.allowed_roots.push(canon_str.clone());
        cfg.allowed_roots.sort();
        self.save_config(&cfg)?;
        Ok((true, canon_str))
    }

    pub fn remove_extra_root(&self, raw_dir: &str) -> Result<bool, String> {
        let expanded = expand_tilde(raw_dir);
        let target_canon = fs::canonicalize(&expanded)
            .map(clean_canonical_path)
            .unwrap_or(expanded);
        let mut cfg = self.load_saved_config()?;
        let before = cfg.allowed_roots.len();
        cfg.allowed_roots.retain(|existing| {
            let ex_path = fs::canonicalize(expand_tilde(existing))
                .map(clean_canonical_path)
                .unwrap_or_else(|_| PathBuf::from(existing));
            !paths_match(&ex_path, &target_canon) && existing != raw_dir.trim()
        });
        if cfg.allowed_roots.len() == before {
            return Ok(false);
        }
        self.save_config(&cfg)?;
        Ok(true)
    }

    fn save_config(&self, cfg: &SavedConfig) -> Result<(), String> {
        if let Some(parent) = self.allowlist_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create allowlist directory '{}': {}",
                    parent.display(),
                    e
                )
            })?;
        }
        let mut fields = vec![
            ("version", JsonValue::Int(1)),
            (
                "allowed_roots",
                JsonValue::Array(cfg.allowed_roots.iter().map(JsonValue::str).collect()),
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
        ];
        if !cfg.allowed_exact.is_empty() {
            fields.push((
                "allowed_exact",
                JsonValue::Array(
                    cfg.allowed_exact
                        .iter()
                        .map(|p| JsonValue::Array(p.iter().map(JsonValue::str).collect()))
                        .collect(),
                ),
            ));
        }
        let doc = JsonValue::obj(fields);
        let serialized = doc.to_json_pretty();

        let tmp_path = self.allowlist_path.with_extension("json.tmp");
        fs::write(&tmp_path, serialized)
            .map_err(|e| format!("failed to write temp allowlist: {}", e))?;
        #[cfg(windows)]
        if self.allowlist_path.exists() {
            let _ = fs::remove_file(&self.allowlist_path);
        }
        fs::rename(&tmp_path, &self.allowlist_path)
            .map_err(|e| format!("failed to atomically replace allowlist: {}", e))?;
        Ok(())
    }
}

/// Returns `true` if `argv` invokes a shell, script interpreter, dynamic code/package runner,
/// indirection wrapper (`env`, `sudo`, `xargs`, etc.), or direct script file (`.sh`, `.py`, `./...`).
///
/// Such commands can execute arbitrary logic depending on script contents or inline flags,
/// so `Always Allow` is disabled for them (only one-time `Allow Once` or `Cancel` is offered).
pub fn is_script_or_shell_argv(argv: &[String]) -> bool {
    if argv.is_empty() {
        return false;
    }
    let raw0 = argv[0].trim();
    if raw0.is_empty() {
        return false;
    }

    // 1. Relative local script/executable paths (`./foo`, `.\foo`, `../foo`, `..\foo`)
    if raw0.starts_with("./")
        || raw0.starts_with(".\\")
        || raw0.starts_with("../")
        || raw0.starts_with("..\\")
    {
        return true;
    }

    let file_name = raw0.rsplit(['/', '\\']).next().unwrap_or(raw0);
    let lower_file = file_name.to_ascii_lowercase();

    // 2. Direct script file extensions on argv[0]
    // (`.cmd` is omitted here so Windows package shims like `npm.cmd` remain normal CLIs,
    // while `cmd` / `cmd.exe` itself is matched as a shell stem below.)
    const SCRIPT_EXTS: &[&str] = &[
        ".sh",
        ".bash",
        ".zsh",
        ".fish",
        ".ksh",
        ".csh",
        ".py",
        ".pyw",
        ".js",
        ".mjs",
        ".cjs",
        ".ts",
        ".mts",
        ".cts",
        ".rb",
        ".pl",
        ".pm",
        ".php",
        ".lua",
        ".awk",
        ".ps1",
        ".bat",
        ".vbs",
        ".wsf",
        ".scpt",
        ".applescript",
    ];
    if SCRIPT_EXTS.iter().any(|ext| lower_file.ends_with(ext)) {
        return true;
    }

    let mut stem = lower_file.as_str();
    loop {
        let stripped = stem
            .strip_suffix(".exe")
            .or_else(|| stem.strip_suffix(".cmd"))
            .or_else(|| stem.strip_suffix(".bat"))
            .or_else(|| stem.strip_suffix(".com"))
            .or_else(|| stem.strip_suffix(".ps1"));
        match stripped {
            Some(s) if !s.is_empty() => stem = s,
            _ => break,
        }
    }

    // 3. Shells, script interpreters, dynamic package runners & indirection wrappers
    const EXACT_INTERPRETERS_AND_SHELLS: &[&str] = &[
        "sh",
        "bash",
        "zsh",
        "fish",
        "dash",
        "ksh",
        "mksh",
        "ash",
        "csh",
        "tcsh",
        "nu",
        "nushell",
        "elvish",
        "xonsh",
        "osh",
        "ysh",
        "cmd",
        "powershell",
        "pwsh",
        "wsl",
        "busybox",
        "py",
        "deno",
        "bun",
        "npx",
        "bunx",
        "pnpx",
        "uvx",
        "pipx",
        "tsx",
        "ts-node",
        "ts-node-esm",
        "irb",
        "luajit",
        "wish",
        "rscript",
        "julia",
        "groovy",
        "awk",
        "gawk",
        "nawk",
        "mawk",
        "osascript",
        "cscript",
        "wscript",
        "mshta",
        "rundll32",
        "regsvr32",
        "expect",
        "env",
        "xargs",
        "nohup",
        "sudo",
        "su",
        "doas",
        "pkexec",
        "arch",
        "nice",
        "timeout",
        "watch",
        "eval",
        "exec",
    ];
    if EXACT_INTERPRETERS_AND_SHELLS.contains(&stem) {
        return true;
    }

    const VERSIONED_FAMILIES: &[&str] = &[
        "python", "pypy", "ipython", "node", "nodejs", "ruby", "perl", "php", "lua", "tclsh",
    ];
    if VERSIONED_FAMILIES
        .iter()
        .any(|base| stem_matches_versioned(stem, base))
    {
        return true;
    }

    // 4. Package-manager ad-hoc script / command execution subcommands (`uv run`, `npm exec`, `pnpm dlx`, etc.)
    if let Some(sub) = argv.get(1).map(|s| s.trim().to_ascii_lowercase()) {
        let is_sub_exec = match stem {
            "uv" | "poetry" | "pipenv" | "pdm" | "hatch" | "conda" | "mamba" => sub == "run",
            "mise" => matches!(sub.as_str(), "exec" | "x" | "run"),
            "asdf" | "direnv" | "bundle" => sub == "exec",
            "npm" => matches!(sub.as_str(), "exec" | "x"),
            "pnpm" | "yarn" => matches!(sub.as_str(), "exec" | "dlx"),
            "cargo" => sub == "script",
            _ => false,
        };
        if is_sub_exec {
            return true;
        }
    }

    false
}

fn stem_matches_versioned(stem: &str, base: &str) -> bool {
    if stem == base {
        return true;
    }
    if let Some(rest) = stem.strip_prefix(base) {
        return rest.bytes().any(|b| b.is_ascii_digit())
            && rest
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-');
    }
    false
}

/// Build syntactic `Always Allow` scope choices for the native approval panel.
/// Shells, script interpreters, and dynamic script runners return an empty `Vec`
/// so the approval bar hides `Scope` and `Always Allow` completely.
pub fn build_scope_options(
    argv: &[String],
    cwd_authorized: bool,
    cmd_already_covered: bool,
    has_external_path: bool,
) -> Vec<ScopeOption> {
    let mut options = Vec::new();
    if argv.is_empty() || is_script_or_shell_argv(argv) {
        return options;
    }

    if !cwd_authorized && cmd_already_covered && !has_external_path {
        options.push(ScopeOption {
            label: "Scope: folder only".to_string(),
            rule: ScopeRule::FolderOnly,
        });
    }

    let prog = normalize_program_name(&argv[0]);
    let mut exact_tokens = argv.to_vec();
    exact_tokens[0] = prog.clone();
    let exact_preview = truncate_middle(&exact_tokens.join(" "), 26);

    if has_external_path {
        options.push(ScopeOption {
            label: format!("Scope: {}", exact_preview),
            rule: ScopeRule::Exact(exact_tokens),
        });
        return options;
    }

    let is_info_probe = argv.len() == 2
        && matches!(
            argv[1].as_str(),
            "-v" | "-V" | "--version" | "-h" | "--help"
        );

    if argv.len() == 1 || is_info_probe {
        options.push(ScopeOption {
            label: format!("Scope: {}", exact_preview),
            rule: ScopeRule::Exact(exact_tokens),
        });
        options.push(ScopeOption {
            label: format!("Scope: {} *", prog),
            rule: ScopeRule::Prefix(vec![prog]),
        });
        return options;
    }

    let t1_is_subcmd = is_subcommand_token(&argv[1]);
    let t2_is_subcmd = t1_is_subcmd && argv.len() >= 3 && is_subcommand_token(&argv[2]);

    if t1_is_subcmd {
        let p2 = vec![prog.clone(), argv[1].clone()];
        options.push(ScopeOption {
            label: format!("Scope: {} {} *", prog, argv[1]),
            rule: ScopeRule::Prefix(p2),
        });
        if t2_is_subcmd && argv.len() > 3 {
            let p3 = vec![prog.clone(), argv[1].clone(), argv[2].clone()];
            options.push(ScopeOption {
                label: format!("Scope: {} {} {} *", prog, argv[1], argv[2]),
                rule: ScopeRule::Prefix(p3),
            });
        }
        options.push(ScopeOption {
            label: format!("Scope: {} *", prog),
            rule: ScopeRule::Prefix(vec![prog]),
        });
        options.push(ScopeOption {
            label: "Scope: Exact command".to_string(),
            rule: ScopeRule::Exact(exact_tokens),
        });
    } else {
        options.push(ScopeOption {
            label: format!("Scope: {} *", prog),
            rule: ScopeRule::Prefix(vec![prog]),
        });
        options.push(ScopeOption {
            label: "Scope: Exact command".to_string(),
            rule: ScopeRule::Exact(exact_tokens),
        });
    }

    options
}

fn is_subcommand_token(tok: &str) -> bool {
    !tok.is_empty()
        && tok.len() <= 24
        && !tok.starts_with('-')
        && tok.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && tok
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn truncate_middle(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        return s.to_string();
    }
    let head = max_chars.saturating_sub(3) / 2;
    let tail = max_chars.saturating_sub(3) - head;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{}...{}", start, end)
}

fn parse_token_matrix(val: &JsonValue, field_name: &str) -> Result<Vec<Vec<String>>, String> {
    let arr = val
        .as_array()
        .ok_or_else(|| format!("'{}' in allowlist JSON must be an array", field_name))?;
    let mut out = Vec::new();
    for entry in arr {
        let tokens = entry
            .as_array()
            .ok_or_else(|| format!("each entry in '{}' must be an array of strings", field_name))?;
        let mut row = Vec::with_capacity(tokens.len());
        for tok in tokens {
            let s = tok
                .as_str()
                .ok_or_else(|| format!("tokens in '{}' must be strings", field_name))?;
            row.push(s.to_string());
        }
        if !row.is_empty() {
            out.push(row);
        }
    }
    Ok(out)
}

fn canonicalize_rule_tokens(tokens: &[String]) -> Result<Vec<String>, String> {
    validate_argv_basic(tokens)?;
    let mut out = tokens.to_vec();
    out[0] = normalize_program_name(&out[0]);
    Ok(out)
}

fn rules_equal_normalized(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    normalize_program_name(&a[0]) == normalize_program_name(&b[0]) && a[1..] == b[1..]
}

fn tokens_match_exact(argv: &[String], rule: &[String]) -> bool {
    if argv.len() != rule.len() || rule.is_empty() {
        return false;
    }
    normalize_program_name(&argv[0]) == normalize_program_name(&rule[0]) && argv[1..] == rule[1..]
}

fn tokens_match_prefix(argv: &[String], prefix: &[String]) -> bool {
    if prefix.is_empty() || argv.len() < prefix.len() {
        return false;
    }
    normalize_program_name(&argv[0]) == normalize_program_name(&prefix[0])
        && argv[1..prefix.len()] == prefix[1..]
}

/// Generic workspace confinement check for prefix-matched commands:
/// If any argument (or `--flag=value`) looks like a local path outside `authorized_roots`
/// (such as `~/.ssh`, `../other-repo`, `/etc/passwd`, or `C:\Windows`), require explicit user approval.
pub fn find_external_path_arg(
    args: &[String],
    cwd: &Path,
    authorized_roots: &[PathBuf],
) -> Option<String> {
    for arg in args {
        if let Some(val) = extract_candidate_path_str(arg)
            && is_external_filesystem_ref(val, cwd, authorized_roots)
        {
            return Some(arg.clone());
        }
    }
    None
}

fn extract_candidate_path_str(arg: &str) -> Option<&str> {
    if arg.is_empty() || arg == "-" || arg == "--" {
        return None;
    }
    if arg.starts_with('-') {
        let (_, val) = arg.split_once('=')?;
        if val.is_empty() {
            return None;
        }
        return Some(val);
    }
    Some(arg)
}

fn is_external_filesystem_ref(raw: &str, cwd: &Path, authorized_roots: &[PathBuf]) -> bool {
    // Skip URLs and git SCP-style remotes (e.g. https://..., ssh://..., git@github.com:owner/repo).
    if raw.contains("://") || (raw.contains('@') && raw.contains(':') && !raw.starts_with('/')) {
        return false;
    }
    if raw == "/dev/null" || raw.eq_ignore_ascii_case("NUL") {
        return false;
    }

    let bytes = raw.as_bytes();
    let is_win_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let is_tilde = raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\");
    let is_abs = raw.starts_with('/') || raw.starts_with('\\') || is_win_drive;
    let has_parent_traversal = raw.split(['/', '\\']).any(|seg| seg == "..");

    if !is_tilde && !is_abs && !has_parent_traversal {
        return false;
    }

    let candidate = if is_tilde {
        expand_tilde(raw)
    } else if is_abs {
        PathBuf::from(raw)
    } else {
        cwd.join(raw)
    };

    let resolved = resolve_existing_or_lexical(&candidate);
    !is_path_inside_roots(&resolved, authorized_roots)
}

fn resolve_existing_or_lexical(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return clean_canonical_path(canon);
    }
    // Walk up to the nearest existing ancestor so paths to not-yet-created files
    // (e.g. `~/.local/bin/new-file` or `../other-repo/out.txt`) still resolve symlinks accurately.
    let mut cur = path;
    let mut tail = Vec::new();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let mut out = clean_canonical_path(canon_parent);
            for comp in tail.into_iter().rev() {
                if comp == ".." {
                    let _ = out.pop();
                } else if comp != "." {
                    out.push(comp);
                }
            }
            return out;
        }
        cur = parent;
    }
    lexical_normalize(path)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_path_inside_roots(target: &Path, roots: &[PathBuf]) -> bool {
    for root in roots {
        let canon_root = fs::canonicalize(root)
            .map(clean_canonical_path)
            .unwrap_or_else(|_| root.clone());
        if path_starts_with_root(target, &canon_root) {
            return true;
        }
    }
    false
}

fn paths_match(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

pub fn default_config_dir(home: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(appdata) = env::var_os("APPDATA").filter(|s| !s.is_empty()) {
            return PathBuf::from(appdata).join("gemini-unbox");
        }
    }
    home.join(".config").join("gemini-unbox")
}

fn default_allowlist_path(home: &Path) -> PathBuf {
    default_config_dir(home).join("allowlist.json")
}

fn path_starts_with_root(target: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut target_iter = target.components();
        for root_comp in root.components() {
            let Some(t_comp) = target_iter.next() else {
                return false;
            };
            let r_str = root_comp.as_os_str().to_string_lossy();
            let t_str = t_comp.as_os_str().to_string_lossy();
            if !r_str.eq_ignore_ascii_case(&t_str) {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        target.starts_with(root)
    }
}

/// Basic structural validation for any `argv` (direct process spawn, never a shell).
pub fn validate_argv_basic(argv: &[String]) -> Result<(), String> {
    if argv.is_empty() {
        return Err("argv must contain at least one element (the program name)".to_string());
    }
    let prog = argv[0].trim();
    if prog.is_empty() {
        return Err("argv[0] (program name) must not be empty".to_string());
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err("argv elements must not contain NUL bytes".to_string());
    }
    if !is_path_qualified(prog) && prog.chars().any(char::is_whitespace) {
        let sample: Vec<&str> = prog.split_whitespace().take(3).collect();
        return Err(format!(
            "argv[0] ('{}') contains whitespace; pass each argument as a separate array item, e.g. {:?}",
            prog, sample
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn zero_assumption_policy_requires_explicit_root_and_rule() {
        let tmp = env::temp_dir().join(format!("gemini_unbox_pol_{}", std::process::id()));
        let repo_a = tmp.join("repo_a");
        let repo_b = tmp.join("repo_b");
        let _ = fs::create_dir_all(&repo_a);
        let _ = fs::create_dir_all(&repo_b);
        let repo_a = clean_canonical_path(fs::canonicalize(&repo_a).unwrap());
        let repo_b = clean_canonical_path(fs::canonicalize(&repo_b).unwrap());
        let allowlist = tmp.join("allowlist.json");
        let _ = fs::remove_file(&allowlist);

        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: allowlist,
        };

        // 1. Out of the box, nothing is assumed — even git status requires approval.
        assert!(matches!(
            policy
                .evaluate_command(&s(&["git", "status"]), &repo_a)
                .unwrap(),
            PolicyDecision::NeedsApproval {
                cwd_authorized: false,
                cmd_already_covered: false,
                ..
            }
        ));

        // 2. User approves repo_a + prefix ["git", "status"] (including custom scripts like ["npm", "run", "build"]!).
        policy
            .apply_scope_rule(&repo_a, true, &ScopeRule::Prefix(s(&["git", "status"])))
            .unwrap();
        policy
            .apply_scope_rule(
                &repo_a,
                false,
                &ScopeRule::Prefix(s(&["npm", "run", "build"])),
            )
            .unwrap();

        assert!(matches!(
            policy
                .evaluate_command(&s(&["git", "status", "-sb"]), &repo_a)
                .unwrap(),
            PolicyDecision::FastPass(FastPassMatch::Prefix(_))
        ));
        assert!(matches!(
            policy
                .evaluate_command(&s(&["npm.cmd", "run", "build"]), &repo_a)
                .unwrap(),
            PolicyDecision::FastPass(FastPassMatch::Prefix(_))
        ));

        // 3. Sibling repo_b is still isolated until authorized!
        assert!(matches!(
            policy
                .evaluate_command(&s(&["git", "status"]), &repo_b)
                .unwrap(),
            PolicyDecision::NeedsApproval {
                cwd_authorized: false,
                cmd_already_covered: true,
                ..
            }
        ));

        // 4. External path arguments escaping repo_a trigger approval even if prefix is allowed!
        policy
            .apply_scope_rule(&repo_a, false, &ScopeRule::Prefix(s(&["rg"])))
            .unwrap();
        assert!(matches!(
            policy
                .evaluate_command(&s(&["rg", "main", "src"]), &repo_a)
                .unwrap(),
            PolicyDecision::FastPass(_)
        ));
        assert!(matches!(
            policy
                .evaluate_command(&s(&["rg", "secret", "../repo_b"]), &repo_a)
                .unwrap(),
            PolicyDecision::NeedsApproval {
                external_path_arg: Some(_),
                ..
            }
        ));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn syntactic_scope_options_adapt_cleanly_without_hardcoded_lists() {
        let opts_sub = build_scope_options(
            &s(&["cargo", "check", "--all-targets"]),
            false,
            false,
            false,
        );
        assert_eq!(opts_sub[0].rule, ScopeRule::Prefix(s(&["cargo", "check"])));

        let opts_flag = build_scope_options(&s(&["ls", "-la"]), true, false, false);
        assert_eq!(opts_flag[0].rule, ScopeRule::Prefix(s(&["ls"])));

        let opts_ver = build_scope_options(&s(&["rustc", "--version"]), true, false, false);
        assert_eq!(
            opts_ver[0].rule,
            ScopeRule::Exact(s(&["rustc", "--version"]))
        );
    }

    #[test]
    fn shells_and_script_interpreters_never_offer_or_save_always_allow() {
        for blocked in [
            &["sh", "build.sh"][..],
            &["/bin/zsh", "-c", "echo hi"][..],
            &["bash", "test.sh"][..],
            &["python", "script.py"][..],
            &["python3", "-m", "http.server"][..],
            &["/opt/homebrew/bin/python3.13", "run.py"][..],
            &["node", "index.js"][..],
            &["npx", "create-vite"][..],
            &["uv", "run", "main.py"][..],
            &["./deploy.sh"][..],
            &["cmd.exe", "/c", "dir"][..],
            &["pwsh", "-File", "setup.ps1"][..],
            &["osascript", "-e", "beep"][..],
            &["env", "FOO=1", "cargo", "test"][..],
        ] {
            let argv = s(blocked);
            assert!(
                is_script_or_shell_argv(&argv),
                "expected {:?} to be classified as script/shell",
                argv
            );
            assert!(
                build_scope_options(&argv, true, false, false).is_empty(),
                "expected empty scope options for {:?}",
                argv
            );
        }

        for normal in [
            &["git", "status"][..],
            &["cargo", "clippy"][..],
            &["npm.cmd", "run", "build"][..],
            &["pytest", "-q"][..],
            &["pyright"][..],
            &["uv", "pip", "list"][..],
        ] {
            let argv = s(normal);
            assert!(
                !is_script_or_shell_argv(&argv),
                "expected {:?} NOT to be flagged as script/shell",
                argv
            );
            assert!(!build_scope_options(&argv, true, false, false).is_empty());
        }
    }

    #[test]
    fn windows_unc_and_suffix_normalization_works() {
        assert_eq!(normalize_program_name("Git.EXE"), "git");
        assert_eq!(normalize_program_name("npm.CMD"), "npm");
        assert_eq!(
            clean_canonical_string(r"\\?\C:\Users\alice\projects\repo"),
            r"C:\Users\alice\projects\repo"
        );
        assert_eq!(
            clean_canonical_string(r"\\?\UNC\server\share\repo"),
            r"\\server\share\repo"
        );
    }

    #[test]
    fn rejects_whitespace_shell_strings_in_argv0() {
        assert!(validate_argv_basic(&s(&["git status"])).is_err());
    }
}
