//! Layer 1: Unified command rule representations, program-name normalization,
//! script/shell interpreter guardrails, and syntactic `Always Allow` scope derivation.

use crate::paths::shorten_tail;
use serde::{Deserialize, Serialize};

/// Kind of an active command rule in `allowlist.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    Prefix,
    Exact,
}

/// Active command rule used across policy evaluation, MCP `host_allowlist`, and UI tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRule {
    pub kind: RuleKind,
    pub tokens: Vec<String>,
}

impl CommandRule {
    pub fn display(&self) -> String {
        match self.kind {
            RuleKind::Prefix => format!("{} *", self.tokens.join(" ")),
            RuleKind::Exact => self.tokens.join(" "),
        }
    }

    pub const fn mcp_type_str(&self) -> &'static str {
        match self.kind {
            RuleKind::Prefix => "allowed_prefix",
            RuleKind::Exact => "allowed_exact",
        }
    }
}

/// Unified promotion / scope rule shared directly by `policy`, `history`, `mcp`, and `ui`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "tokens", rename_all = "snake_case")]
pub enum ScopeRule {
    /// Authorize only the workspace directory (used when command rule is already allowed).
    FolderOnly,
    /// Match any command whose normalized program & leading tokens match this prefix.
    Prefix(Vec<String>),
    /// Match only this exact token-for-token command invocation.
    Exact(Vec<String>),
}

impl ScopeRule {
    pub fn display(&self, cwd_display: &str) -> String {
        match self {
            Self::Prefix(tokens) => format!("{} *", tokens.join(" ")),
            Self::Exact(tokens) => tokens.join(" "),
            Self::FolderOnly => format!("目录 {}", shorten_tail(cwd_display, 24)),
        }
    }

    pub fn counter_key(&self, cwd: &str) -> String {
        match self {
            Self::FolderOnly => format!("folder_only::{}", cwd),
            Self::Prefix(tokens) => format!("prefix::{}", tokens.join("\x1f")),
            Self::Exact(tokens) => format!("exact::{}", tokens.join("\x1f")),
        }
    }

    pub fn is_well_formed(&self) -> bool {
        match self {
            Self::FolderOnly => true,
            Self::Prefix(tokens) | Self::Exact(tokens) => !tokens.is_empty(),
        }
    }
}

pub fn is_path_qualified(prog: &str) -> bool {
    prog.contains('/') || prog.contains('\\') || prog.contains(':')
}

/// Strip Windows executable suffixes (`.exe`, `.cmd`, `.bat`, `.com`, `.ps1`) from a lowercased name.
pub fn strip_exec_extensions(mut lower: &str) -> &str {
    loop {
        let stripped = lower
            .strip_suffix(".exe")
            .or_else(|| lower.strip_suffix(".cmd"))
            .or_else(|| lower.strip_suffix(".bat"))
            .or_else(|| lower.strip_suffix(".com"))
            .or_else(|| lower.strip_suffix(".ps1"));
        match stripped {
            Some(s) if !s.is_empty() => lower = s,
            _ => return lower,
        }
    }
}

/// Normalize a bare program name by lowercasing ASCII and stripping Windows executable suffixes.
/// Path-qualified executables keep their normalized path.
pub fn normalize_program_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if is_path_qualified(trimmed) {
        return trimmed.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    strip_exec_extensions(&lower).to_string()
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

pub fn canonicalize_rule_tokens(tokens: &[String]) -> Result<Vec<String>, String> {
    validate_argv_basic(tokens)?;
    let mut out = tokens.to_vec();
    out[0] = normalize_program_name(&out[0]);
    Ok(out)
}

pub fn rules_equal_normalized(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    normalize_program_name(&a[0]) == normalize_program_name(&b[0]) && a[1..] == b[1..]
}

pub fn tokens_match_exact(argv: &[String], rule: &[String]) -> bool {
    rules_equal_normalized(argv, rule)
}

pub fn tokens_match_prefix(argv: &[String], prefix: &[String]) -> bool {
    if prefix.is_empty() || argv.len() < prefix.len() {
        return false;
    }
    normalize_program_name(&argv[0]) == normalize_program_name(&prefix[0])
        && argv[1..prefix.len()] == prefix[1..]
}

/// Returns `true` if `argv` invokes a shell, script interpreter, dynamic code/package runner,
/// indirection wrapper (`env`, `sudo`, `xargs`, etc.), or direct script file (`.sh`, `.py`, `./...`).
pub fn is_script_or_shell_argv(argv: &[String]) -> bool {
    if argv.is_empty() {
        return false;
    }
    let raw0 = argv[0].trim();
    if raw0.is_empty() {
        return false;
    }

    if raw0.starts_with("./")
        || raw0.starts_with(".\\")
        || raw0.starts_with("../")
        || raw0.starts_with("..\\")
    {
        return true;
    }

    let file_name = raw0.rsplit(['/', '\\']).next().unwrap_or(raw0);
    let lower_file = file_name.to_ascii_lowercase();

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

    let stem = strip_exec_extensions(&lower_file);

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

/// Derive the primary syntactic `Always Allow` scope rule.
/// Shells, script interpreters, and dynamic script runners return `None`.
pub fn primary_scope_rule(
    argv: &[String],
    cwd_authorized: bool,
    cmd_already_covered: bool,
    has_external_path: bool,
) -> Option<ScopeRule> {
    if argv.is_empty() || is_script_or_shell_argv(argv) {
        return None;
    }

    if !cwd_authorized && cmd_already_covered && !has_external_path {
        return Some(ScopeRule::FolderOnly);
    }

    let prog = normalize_program_name(&argv[0]);
    let mut exact_tokens = argv.to_vec();
    exact_tokens[0] = prog.clone();

    let is_info_probe = argv.len() == 2
        && matches!(
            argv[1].as_str(),
            "-v" | "-V" | "--version" | "-h" | "--help"
        );

    if has_external_path || argv.len() == 1 || is_info_probe {
        return Some(ScopeRule::Exact(exact_tokens));
    }

    if is_subcommand_token(&argv[1]) {
        Some(ScopeRule::Prefix(vec![prog, argv[1].clone()]))
    } else {
        Some(ScopeRule::Prefix(vec![prog]))
    }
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
