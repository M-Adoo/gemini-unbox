//! Layer 1: Unified command rule representations, program-name normalization,
//! workspace-anchored script file & task-runner classification, and `Always Allow` scope derivation.
//!
//! Security boundary:
//! - **Bare shells, bare interpreters, inline code flags (`-c`, `-e`, `-m`, `-`), and privilege/env
//!   wrappers (`sudo`, `env`, `xargs`, `osascript`)** are `DynamicBlocked` and can NEVER be allowlisted.
//! - **Concrete workspace script files** (`./scripts/build.sh`, `bash scripts/release.sh`,
//!   `python3 tools/gen.py`) CAN be allowlisted as `Prefix` or `Exact` rules ONLY when the script
//!   token resolves to an existing regular file inside authorized workspace roots and is pinned to
//!   its canonical absolute path (preventing cross-repository same-name collisions).
//! - **Task / package runners** (`uv run pytest`, `npx tsc --noEmit`, `mise run lint`) CAN be
//!   allowlisted ONLY as `Exact` full-argument rules (unless targeting a concrete workspace script file).

use super::workspace::is_path_inside_roots;
use crate::paths::{canonicalize_clean, expand_tilde, shorten_home_path, shorten_tail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Kind of an active command rule (`allowlist.json` or built-in safe read-only layer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    Prefix,
    Exact,
    Builtin,
}

/// Active command rule used across policy evaluation, MCP `host_allowlist`, and UI tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRule {
    pub kind: RuleKind,
    pub tokens: Vec<String>,
}

impl CommandRule {
    pub fn display(&self) -> String {
        let formatted = format_rule_tokens_for_display(&self.tokens);
        match self.kind {
            RuleKind::Prefix | RuleKind::Builtin => format!("{} *", formatted),
            RuleKind::Exact => formatted,
        }
    }

    pub const fn mcp_type_str(&self) -> &'static str {
        match self.kind {
            RuleKind::Prefix => "allowed_prefix",
            RuleKind::Exact => "allowed_exact",
            RuleKind::Builtin => "builtin_readonly",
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
            Self::Prefix(tokens) => format!("{} *", format_rule_tokens_for_display(tokens)),
            Self::Exact(tokens) => format_rule_tokens_for_display(tokens),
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

fn format_rule_tokens_for_display(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|tok| {
            if tok.starts_with('/') || tok.contains('\\') {
                shorten_home_path(tok)
            } else {
                tok.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Fine-grained security classification for an `argv` evaluated in `(cwd, workspace_roots)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgvClassification {
    /// Standard compiled CLI tool (`git`, `cargo`, `rg`, `gh`, `rustc`, etc.).
    StandardCli,
    /// Direct script or `interpreter + script` targeting a verified regular file inside `workspace_roots`,
    /// with the script token rewritten to its canonical path for cross-project isolation.
    WorkspaceScript {
        canonical_prefix: Vec<String>,
        normalized_argv: Vec<String>,
    },
    /// Fixed task/package runner command (`uv run pytest`, `npx tsc --noEmit`, `mise run lint`)
    /// eligible ONLY for `RuleKind::Exact` allowlisting.
    FixedRunnerTask { exact_tokens: Vec<String> },
    /// Bare shell/interpreter, inline code (`-c`, `-e`, `-m`), privilege/env wrapper, or
    /// unverified/external script — strictly per-run manual confirmation only.
    DynamicBlocked,
}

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
    ".cmd",
    ".vbs",
    ".wsf",
    ".scpt",
    ".applescript",
];

const ALWAYS_BLOCKED_WRAPPERS: &[&str] = &[
    "cmd",
    "wsl",
    "busybox",
    "irb",
    "wish",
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

const POSIX_SHELL_STEMS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "ash", "csh", "tcsh", "nu", "nushell",
    "elvish", "xonsh", "osh", "ysh",
];

const POWERSHELL_STEMS: &[&str] = &["powershell", "pwsh"];

const NODE_FAMILY_STEMS: &[&str] = &["node", "nodejs", "tsx", "ts-node", "ts-node-esm"];

const SIMPLE_SCRIPT_INTERPRETERS: &[&str] = &[
    "ruby", "perl", "php", "lua", "luajit", "tclsh", "rscript", "julia",
];

const DIRECT_PACKAGE_RUNNERS: &[&str] = &["npx", "bunx", "pnpx", "uvx", "pipx"];

pub fn is_path_qualified(prog: &str) -> bool {
    prog.contains('/') || prog.contains('\\') || prog.contains(':')
}

pub fn has_script_extension(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SCRIPT_EXTS.iter().any(|ext| lower.ends_with(ext))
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

fn stem_of_program(raw0: &str) -> String {
    let file_name = raw0.trim().rsplit(['/', '\\']).next().unwrap_or(raw0);
    let lower_file = file_name.to_ascii_lowercase();
    strip_exec_extensions(&lower_file).to_string()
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

fn is_python_stem(stem: &str) -> bool {
    stem == "py"
        || stem_matches_versioned(stem, "python")
        || stem_matches_versioned(stem, "pypy")
        || stem_matches_versioned(stem, "ipython")
}

fn is_any_shell_or_interpreter_stem(stem: &str) -> bool {
    ALWAYS_BLOCKED_WRAPPERS.contains(&stem)
        || POSIX_SHELL_STEMS.contains(&stem)
        || POWERSHELL_STEMS.contains(&stem)
        || NODE_FAMILY_STEMS.contains(&stem)
        || SIMPLE_SCRIPT_INTERPRETERS.contains(&stem)
        || DIRECT_PACKAGE_RUNNERS.contains(&stem)
        || stem == "deno"
        || stem == "bun"
        || is_python_stem(stem)
        || stem_matches_versioned(stem, "ruby")
        || stem_matches_versioned(stem, "perl")
        || stem_matches_versioned(stem, "php")
        || stem_matches_versioned(stem, "lua")
}

/// Resolve `raw_script` relative to `cwd`, verifying it is an existing regular file on disk
/// and (when `workspace_roots` is provided) resides inside `workspace_roots`.
fn resolve_verified_script_file(
    raw_script: &str,
    cwd: Option<&Path>,
    workspace_roots: Option<&[PathBuf]>,
) -> Option<String> {
    let trimmed = raw_script.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    let expanded = if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        expand_tilde(trimmed)
    } else {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd?.join(p)
        }
    };

    let canon = canonicalize_clean(&expanded).ok()?;
    if !canon.is_file() {
        return None;
    }
    if let Some(roots) = workspace_roots
        && !is_path_inside_roots(&canon, roots)
    {
        return None;
    }
    Some(canon.display().to_string())
}

/// Locate the script file argument index for a shell or script interpreter if and ONLY if all
/// preceding flags are safe non-eval runtime switches (never `-c`, `-e`, `-m`, `-s`, `-`, etc.).
fn find_interpreter_script_slot(stem: &str, argv: &[String]) -> Option<usize> {
    if argv.len() < 2 {
        return None;
    }

    if POSIX_SHELL_STEMS.contains(&stem) {
        let mut i = 1;
        while i < argv.len() {
            let tok = argv[i].trim();
            if tok.is_empty() || tok == "-" {
                return None;
            }
            if tok == "--" {
                return (i + 1 < argv.len() && !argv[i + 1].starts_with('-')).then_some(i + 1);
            }
            if let Some(flags) = tok.strip_prefix('-') {
                if flags.is_empty()
                    || flags.starts_with('-')
                    || !flags
                        .chars()
                        .all(|c| matches!(c, 'e' | 'u' | 'x' | 'v' | 'f' | 'n'))
                {
                    return None;
                }
                i += 1;
                continue;
            }
            return Some(i);
        }
        return None;
    }

    if POWERSHELL_STEMS.contains(&stem) {
        let mut i = 1;
        while i < argv.len() {
            let lower = argv[i].trim().to_ascii_lowercase();
            match lower.as_str() {
                "-noprofile" | "-nop" | "-noninteractive" | "-noni" => {
                    i += 1;
                }
                "-file" | "-f" => {
                    return (i + 1 < argv.len()
                        && !argv[i + 1].starts_with('-')
                        && argv[i + 1].to_ascii_lowercase().ends_with(".ps1"))
                    .then_some(i + 1);
                }
                _ if lower.starts_with('-') => return None,
                _ => {
                    return lower.ends_with(".ps1").then_some(i);
                }
            }
        }
        return None;
    }

    if is_python_stem(stem) {
        let mut i = 1;
        while i < argv.len() {
            let tok = argv[i].trim();
            if tok.is_empty() || tok == "-" {
                return None;
            }
            if tok == "--" {
                return (i + 1 < argv.len() && !argv[i + 1].starts_with('-')).then_some(i + 1);
            }
            if let Some(flags) = tok.strip_prefix('-') {
                if flags.is_empty()
                    || flags.starts_with('-')
                    || !flags
                        .chars()
                        .all(|c| matches!(c, 'u' | 'B' | 'E' | 's' | 'S' | 'O' | 'q' | 'I'))
                {
                    return None;
                }
                i += 1;
                continue;
            }
            return Some(i);
        }
        return None;
    }

    if NODE_FAMILY_STEMS.contains(&stem) {
        let mut i = 1;
        while i < argv.len() {
            let tok = argv[i].trim();
            if tok == "--no-warnings" {
                i += 1;
                continue;
            }
            if tok.starts_with('-') {
                return None;
            }
            return Some(i);
        }
        return None;
    }

    if stem == "deno" || stem == "bun" {
        if argv[1].trim() == "run" {
            let mut i = 2;
            while i < argv.len() {
                let tok = argv[i].trim();
                if tok.starts_with("--allow-") || tok == "--quiet" || tok == "-q" {
                    i += 1;
                    continue;
                }
                if tok.starts_with('-') {
                    return None;
                }
                return has_script_extension(tok).then_some(i);
            }
            return None;
        }
        if !argv[1].starts_with('-') && has_script_extension(&argv[1]) {
            return Some(1);
        }
        return None;
    }

    if SIMPLE_SCRIPT_INTERPRETERS.contains(&stem)
        || stem_matches_versioned(stem, "ruby")
        || stem_matches_versioned(stem, "perl")
        || stem_matches_versioned(stem, "php")
        || stem_matches_versioned(stem, "lua")
    {
        return (!argv[1].trim().starts_with('-')).then_some(1);
    }

    None
}

fn is_subcommand_task_runner(stem: &str, sub: &str) -> bool {
    match stem {
        "uv" | "poetry" | "pipenv" | "pdm" | "hatch" | "conda" | "mamba" => sub == "run",
        "mise" => matches!(sub, "exec" | "x" | "run"),
        "asdf" | "direnv" | "bundle" => sub == "exec",
        "npm" => matches!(sub, "exec" | "x"),
        "pnpm" | "yarn" => matches!(sub, "exec" | "dlx"),
        _ => false,
    }
}

fn contains_inline_eval_tokens(tail: &[String]) -> bool {
    for (idx, raw) in tail.iter().enumerate() {
        let tok = raw.trim();
        if matches!(
            tok,
            "-c" | "-e"
                | "--eval"
                | "-p"
                | "--print"
                | "/c"
                | "/k"
                | "-Command"
                | "-EncodedCommand"
        ) {
            return true;
        }
        let stem = stem_of_program(tok);
        if idx == 0 && is_any_shell_or_interpreter_stem(&stem) && tail.len() == 1 {
            return true;
        }
    }
    false
}

/// Classify `argv` within `(cwd, workspace_roots)` to determine whether it is a standard CLI,
/// a workspace-pinned script file, an `Exact`-only task runner, or a dynamically blocked command.
pub fn classify_argv(
    argv: &[String],
    cwd: &Path,
    workspace_roots: &[PathBuf],
) -> ArgvClassification {
    if argv.is_empty() {
        return ArgvClassification::DynamicBlocked;
    }
    let raw0 = argv[0].trim();
    if raw0.is_empty() {
        return ArgvClassification::DynamicBlocked;
    }

    // 1. Direct script / local relative executable (`./deploy.sh`, `scripts/build.py`, `/abs/in/repo/run.sh`)
    let looks_direct_script = raw0.starts_with("./")
        || raw0.starts_with(".\\")
        || raw0.starts_with("../")
        || raw0.starts_with("..\\")
        || has_script_extension(raw0)
        || ((raw0.contains('/') || raw0.contains('\\'))
            && resolve_verified_script_file(raw0, Some(cwd), Some(workspace_roots)).is_some());

    if looks_direct_script {
        if let Some(canon_script) =
            resolve_verified_script_file(raw0, Some(cwd), Some(workspace_roots))
        {
            let mut normalized = argv.to_vec();
            normalized[0] = canon_script.clone();
            return ArgvClassification::WorkspaceScript {
                canonical_prefix: vec![canon_script],
                normalized_argv: normalized,
            };
        }
        return ArgvClassification::DynamicBlocked;
    }

    let stem = stem_of_program(raw0);

    // 2. Always-blocked privilege/env/eval wrappers (`sudo`, `env`, `xargs`, `osascript`, `cmd`, etc.)
    if ALWAYS_BLOCKED_WRAPPERS.contains(&stem.as_str()) {
        return ArgvClassification::DynamicBlocked;
    }

    // 3. `cargo script` dynamic single-file evaluation
    if stem == "cargo"
        && argv
            .get(1)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("script"))
    {
        return ArgvClassification::DynamicBlocked;
    }

    // 4. Direct package runners (`npx`, `bunx`, `pnpx`, `uvx`, `pipx`) -> Exact rule if fixed args
    if DIRECT_PACKAGE_RUNNERS.contains(&stem.as_str()) {
        if argv.len() < 2
            || argv[1].trim().starts_with('-')
            || contains_inline_eval_tokens(&argv[1..])
        {
            return ArgvClassification::DynamicBlocked;
        }
        let mut exact = argv.to_vec();
        exact[0] = normalize_program_name(&argv[0]);
        return ArgvClassification::FixedRunnerTask {
            exact_tokens: exact,
        };
    }

    // 5. Subcommand task runners (`uv run ...`, `mise run ...`, `poetry run ...`, `pnpm dlx ...`)
    if let Some(sub) = argv.get(1).map(|s| s.trim().to_ascii_lowercase())
        && is_subcommand_task_runner(&stem, &sub)
    {
        if argv.len() < 3 || contains_inline_eval_tokens(&argv[2..]) {
            return ArgvClassification::DynamicBlocked;
        }
        let prog = normalize_program_name(&argv[0]);
        // If `uv run scripts/foo.py` directly targets a workspace script file, pin to canonical script!
        if !argv[2].starts_with('-')
            && has_script_extension(&argv[2])
            && let Some(canon_script) =
                resolve_verified_script_file(&argv[2], Some(cwd), Some(workspace_roots))
        {
            let mut normalized = argv.to_vec();
            normalized[0] = prog.clone();
            normalized[2] = canon_script.clone();
            return ArgvClassification::WorkspaceScript {
                canonical_prefix: vec![prog, argv[1].clone(), canon_script],
                normalized_argv: normalized,
            };
        }

        let next_stem = stem_of_program(&argv[2]);
        if is_any_shell_or_interpreter_stem(&next_stem) {
            // e.g. `uv run python scripts/gen.py` -> check if argv[2..] is a valid workspace script!
            if let Some(rel_slot) = find_interpreter_script_slot(&next_stem, &argv[2..]) {
                let abs_slot = 2 + rel_slot;
                if let Some(canon_script) =
                    resolve_verified_script_file(&argv[abs_slot], Some(cwd), Some(workspace_roots))
                {
                    let mut normalized = argv.to_vec();
                    normalized[0] = prog;
                    normalized[2] = normalize_program_name(&argv[2]);
                    normalized[abs_slot] = canon_script;
                    let canonical_prefix = normalized[..=abs_slot].to_vec();
                    return ArgvClassification::WorkspaceScript {
                        canonical_prefix,
                        normalized_argv: normalized,
                    };
                }
            }
            return ArgvClassification::DynamicBlocked;
        }

        let mut exact = argv.to_vec();
        exact[0] = prog;
        return ArgvClassification::FixedRunnerTask {
            exact_tokens: exact,
        };
    }

    // 6. Shells & script interpreters (`sh`, `bash`, `zsh`, `python3`, `node`, `ruby`, `bun`, `deno`, ...)
    if is_any_shell_or_interpreter_stem(&stem) {
        if let Some(slot) = find_interpreter_script_slot(&stem, argv)
            && let Some(canon_script) =
                resolve_verified_script_file(&argv[slot], Some(cwd), Some(workspace_roots))
        {
            let prog = normalize_program_name(&argv[0]);
            let mut normalized = argv.to_vec();
            normalized[0] = prog;
            normalized[slot] = canon_script;
            let canonical_prefix = normalized[..=slot].to_vec();
            return ArgvClassification::WorkspaceScript {
                canonical_prefix,
                normalized_argv: normalized,
            };
        }
        // Fallback for `bun test` / `bun install` / `deno test` / `deno lint` standard subcommands
        if (stem == "bun" || stem == "deno")
            && let Some(sub) = argv.get(1).map(|s| s.trim())
            && matches!(sub, "test" | "check" | "lint" | "fmt")
        {
            return ArgvClassification::StandardCli;
        }
        return ArgvClassification::DynamicBlocked;
    }

    ArgvClassification::StandardCli
}

/// Canonicalize tokens for saving/removing in `allowlist.json`, resolving tilde or relative script
/// paths against `base_cwd` when present, and validating that dynamic shells/evals are never saved.
pub fn canonicalize_and_validate_rule(
    kind: RuleKind,
    tokens: &[String],
    base_cwd: Option<&Path>,
) -> Result<Vec<String>, String> {
    validate_argv_basic(tokens)?;
    let mut out = tokens.to_vec();

    let raw0 = out[0].trim().to_string();
    let looks_direct_script = raw0.starts_with("./")
        || raw0.starts_with(".\\")
        || raw0.starts_with("../")
        || raw0.starts_with("..\\")
        || raw0.starts_with("~/")
        || raw0.starts_with("~\\")
        || has_script_extension(&raw0);

    if looks_direct_script {
        let canon_script =
            resolve_verified_script_file(&raw0, base_cwd, None).ok_or_else(|| {
                format!(
                    "script file '{}' must exist on disk to be added to the allowlist",
                    raw0
                )
            })?;
        out[0] = canon_script;
        return Ok(out);
    }

    // Also allow already-canonical absolute script path in out[0] if it is an existing file
    if Path::new(&raw0).is_absolute()
        && let Some(canon_script) = resolve_verified_script_file(&raw0, base_cwd, None)
        && has_script_extension(&canon_script)
    {
        out[0] = canon_script;
        return Ok(out);
    }

    out[0] = normalize_program_name(&out[0]);
    let stem = stem_of_program(&out[0]);

    if ALWAYS_BLOCKED_WRAPPERS.contains(&stem.as_str()) {
        return Err(
            "shells, privilege wrappers, and inline eval tools cannot be permanently allowlisted"
                .to_string(),
        );
    }

    if stem == "cargo"
        && out
            .get(1)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("script"))
    {
        return Err("dynamic 'cargo script' cannot be permanently allowlisted".to_string());
    }

    if DIRECT_PACKAGE_RUNNERS.contains(&stem.as_str()) {
        if kind != RuleKind::Exact || out.len() < 2 || contains_inline_eval_tokens(&out[1..]) {
            return Err(format!(
                "package runner '{}' can only be allowlisted as an Exact command rule (e.g. --exact)",
                stem
            ));
        }
        return Ok(out);
    }

    if let Some(sub) = out.get(1).map(|s| s.trim().to_ascii_lowercase())
        && is_subcommand_task_runner(&stem, &sub)
    {
        if out.len() < 3 || contains_inline_eval_tokens(&out[2..]) {
            return Err(format!(
                "task runner '{} {}' requires a specific target task or script",
                stem, sub
            ));
        }
        if !out[2].starts_with('-')
            && has_script_extension(&out[2])
            && let Some(canon_script) = resolve_verified_script_file(&out[2], base_cwd, None)
        {
            out[2] = canon_script;
            return Ok(out);
        }
        let next_stem = stem_of_program(&out[2]);
        if is_any_shell_or_interpreter_stem(&next_stem) {
            if let Some(rel_slot) = find_interpreter_script_slot(&next_stem, &out[2..]) {
                let abs_slot = 2 + rel_slot;
                if let Some(canon_script) =
                    resolve_verified_script_file(&out[abs_slot], base_cwd, None)
                {
                    out[2] = normalize_program_name(&out[2]);
                    out[abs_slot] = canon_script;
                    return Ok(out);
                }
            }
            return Err(
                "inline interpreter execution inside a task runner cannot be allowlisted"
                    .to_string(),
            );
        }
        if kind != RuleKind::Exact {
            return Err(format!(
                "task runner '{} {}' can only be allowlisted as an Exact command rule",
                stem, sub
            ));
        }
        return Ok(out);
    }

    if is_any_shell_or_interpreter_stem(&stem) {
        if (stem == "bun" || stem == "deno")
            && out
                .get(1)
                .is_some_and(|s| matches!(s.trim(), "test" | "check" | "lint" | "fmt"))
        {
            return Ok(out);
        }
        let slot = find_interpreter_script_slot(&stem, &out).ok_or_else(|| {
            format!(
                "bare interpreter or inline code execution for '{}' cannot be allowlisted; specify a concrete script file instead",
                stem
            )
        })?;
        let canon_script =
            resolve_verified_script_file(&out[slot], base_cwd, None).ok_or_else(|| {
                format!(
                    "script file '{}' must exist on disk to allowlist '{}'",
                    out[slot], stem
                )
            })?;
        out[slot] = canon_script;
        return Ok(out);
    }

    Ok(out)
}

/// Normalize tokens solely for removing an existing rule from `allowlist.json` (even if the script
/// file on disk was already deleted, the user must still be able to revoke its rule!).
pub fn normalize_tokens_for_revoke(
    tokens: &[String],
    base_cwd: Option<&Path>,
) -> Result<Vec<String>, String> {
    validate_argv_basic(tokens)?;
    if let Ok(canon) = canonicalize_and_validate_rule(RuleKind::Exact, tokens, base_cwd) {
        return Ok(canon);
    }
    let mut out = tokens.to_vec();
    if out[0].starts_with("~/") || out[0].starts_with("~\\") {
        out[0] = expand_tilde(&out[0]).display().to_string();
    } else {
        out[0] = normalize_program_name(&out[0]);
    }
    for tok in out.iter_mut().skip(1) {
        if tok.starts_with("~/") || tok.starts_with("~\\") {
            *tok = expand_tilde(tok).display().to_string();
        }
    }
    Ok(out)
}

/// Derive the primary syntactic `Always Allow` scope rule within `(cwd, workspace_roots)`.
pub fn primary_scope_rule(
    argv: &[String],
    cwd: &Path,
    workspace_roots: &[PathBuf],
    cwd_authorized: bool,
    cmd_already_covered: bool,
    force_exact_scope: bool,
) -> Option<ScopeRule> {
    match classify_argv(argv, cwd, workspace_roots) {
        ArgvClassification::DynamicBlocked => None,
        ArgvClassification::WorkspaceScript {
            canonical_prefix,
            normalized_argv,
        } => {
            if !cwd_authorized && cmd_already_covered && !force_exact_scope {
                return Some(ScopeRule::FolderOnly);
            }
            if force_exact_scope {
                Some(ScopeRule::Exact(normalized_argv))
            } else {
                Some(ScopeRule::Prefix(canonical_prefix))
            }
        }
        ArgvClassification::FixedRunnerTask { exact_tokens } => {
            if !cwd_authorized && cmd_already_covered && !force_exact_scope {
                return Some(ScopeRule::FolderOnly);
            }
            Some(ScopeRule::Exact(exact_tokens))
        }
        ArgvClassification::StandardCli => {
            if !cwd_authorized && cmd_already_covered && !force_exact_scope {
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

            if force_exact_scope || argv.len() == 1 || is_info_probe {
                return Some(ScopeRule::Exact(exact_tokens));
            }

            if is_subcommand_token(&argv[1]) {
                Some(ScopeRule::Prefix(vec![prog, argv[1].clone()]))
            } else {
                Some(ScopeRule::Prefix(vec![prog]))
            }
        }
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
