//! Execution history & prior `Allow` counter (`history.json`).
//!
//! Tracks manually approved commands (`host_exec`) so:
//! 1. First-time commands present a minimal 2-option `ask_question` card (`允许` / `取消`).
//! 2. Commands with prior `Allow` history (`prior_count >= 1`) surface a 3rd option right on the
//!    `ask_question` card: `始终允许 <rule>（已 Allow N 次）`.
//! 3. The collapsible bottom-right `◆ Unbox` capsule displays deduplicated recent commands with
//!    their `Allow` counts for 1-click promotion anytime.

use crate::json::{self, JsonValue};
use crate::policy::{PolicyConfig, ScopeRule};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_RECENT_ITEMS: usize = 16;
const MAX_COUNTER_ITEMS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestedKind {
    Prefix,
    Exact,
    FolderOnly,
}

impl SuggestedKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SuggestedKind::Prefix => "prefix",
            SuggestedKind::Exact => "exact",
            SuggestedKind::FolderOnly => "folder_only",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "prefix" => Some(SuggestedKind::Prefix),
            "exact" => Some(SuggestedKind::Exact),
            "folder_only" => Some(SuggestedKind::FolderOnly),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestedRule {
    pub kind: SuggestedKind,
    pub tokens: Vec<String>,
    pub display: String,
}

impl SuggestedRule {
    pub fn from_scope_rule(rule: &ScopeRule, cwd_display: &str) -> Self {
        match rule {
            ScopeRule::Prefix(tokens) => Self {
                kind: SuggestedKind::Prefix,
                display: format!("{} *", tokens.join(" ")),
                tokens: tokens.clone(),
            },
            ScopeRule::Exact(tokens) => Self {
                kind: SuggestedKind::Exact,
                display: tokens.join(" "),
                tokens: tokens.clone(),
            },
            ScopeRule::FolderOnly => Self {
                kind: SuggestedKind::FolderOnly,
                display: format!("目录 {}", shorten_tail(cwd_display, 24)),
                tokens: Vec::new(),
            },
        }
    }

    pub fn to_scope_rule(&self) -> ScopeRule {
        match self.kind {
            SuggestedKind::Prefix => ScopeRule::Prefix(self.tokens.clone()),
            SuggestedKind::Exact => ScopeRule::Exact(self.tokens.clone()),
            SuggestedKind::FolderOnly => ScopeRule::FolderOnly,
        }
    }

    pub fn counter_key(&self, cwd: &str) -> String {
        match self.kind {
            SuggestedKind::FolderOnly => format!("folder_only::{}", cwd),
            SuggestedKind::Prefix => format!("prefix::{}", self.tokens.join("\x1f")),
            SuggestedKind::Exact => format!("exact::{}", self.tokens.join("\x1f")),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::obj(vec![
            ("kind", JsonValue::str(self.kind.as_str())),
            (
                "tokens",
                JsonValue::Array(self.tokens.iter().map(JsonValue::str).collect()),
            ),
            ("display", JsonValue::str(&self.display)),
        ])
    }

    pub fn from_json(val: &JsonValue) -> Option<Self> {
        let kind = SuggestedKind::from_str(val.get("kind")?.as_str()?)?;
        let tokens = val
            .get("tokens")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if matches!(kind, SuggestedKind::Prefix | SuggestedKind::Exact) && tokens.is_empty() {
            return None;
        }
        let display = val
            .get("display")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| match kind {
                SuggestedKind::Prefix => format!("{} *", tokens.join(" ")),
                SuggestedKind::Exact => tokens.join(" "),
                SuggestedKind::FolderOnly => "当前工作区目录".to_string(),
            });
        Some(Self {
            kind,
            tokens,
            display,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentEntry {
    pub argv: Vec<String>,
    pub cwd: String,
    pub timestamp_secs: u64,
    pub count: u32,
    pub suggested: Option<SuggestedRule>,
}

impl RecentEntry {
    pub fn to_json(&self) -> JsonValue {
        let mut fields = vec![
            (
                "argv",
                JsonValue::Array(self.argv.iter().map(JsonValue::str).collect()),
            ),
            ("cwd", JsonValue::str(&self.cwd)),
            ("timestamp_secs", JsonValue::Int(self.timestamp_secs as i64)),
            ("count", JsonValue::Int(self.count as i64)),
        ];
        if let Some(s) = &self.suggested {
            fields.push(("suggested", s.to_json()));
        }
        JsonValue::obj(fields)
    }

    pub fn from_json(val: &JsonValue) -> Option<Self> {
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
        let timestamp_secs = val
            .get("timestamp_secs")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0) as u64;
        let count = val
            .get("count")
            .and_then(|v| v.as_i64())
            .unwrap_or(1)
            .max(1) as u32;
        let suggested = val.get("suggested").and_then(SuggestedRule::from_json);
        Some(Self {
            argv,
            cwd,
            timestamp_secs,
            count,
            suggested,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleCounter {
    pub key: String,
    pub rule: SuggestedRule,
    pub last_cwd: String,
    pub count: u32,
}

impl RuleCounter {
    fn to_json(&self) -> JsonValue {
        JsonValue::obj(vec![
            ("key", JsonValue::str(&self.key)),
            ("rule", self.rule.to_json()),
            ("last_cwd", JsonValue::str(&self.last_cwd)),
            ("count", JsonValue::Int(self.count as i64)),
        ])
    }

    fn from_json(val: &JsonValue) -> Option<Self> {
        let key = val.get("key")?.as_str()?.to_string();
        let rule = SuggestedRule::from_json(val.get("rule")?)?;
        let last_cwd = val
            .get("last_cwd")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let count = val
            .get("count")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0) as u32;
        Some(Self {
            key,
            rule,
            last_cwd,
            count,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct HistoryStore {
    pub recent: Vec<RecentEntry>,
    pub counters: Vec<RuleCounter>,
}

impl HistoryStore {
    pub fn load(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(parsed) = json::parse(&content) else {
            return Self::default();
        };
        let recent = parsed
            .get("recent")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(RecentEntry::from_json)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let counters = parsed
            .get("counters")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(RuleCounter::from_json)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        Self { recent, counters }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
        }
        let fields = vec![
            ("version", JsonValue::Int(1)),
            (
                "recent",
                JsonValue::Array(self.recent.iter().map(RecentEntry::to_json).collect()),
            ),
            (
                "counters",
                JsonValue::Array(self.counters.iter().map(RuleCounter::to_json).collect()),
            ),
        ];
        let serialized = JsonValue::obj(fields).to_json_pretty();
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serialized)
            .map_err(|e| format!("failed writing '{}': {}", tmp.display(), e))?;
        #[cfg(windows)]
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp, path).map_err(|e| format!("failed renaming '{}': {}", path.display(), e))
    }
}

pub fn history_path_for_policy(policy: &PolicyConfig) -> PathBuf {
    if let Some(raw) = env::var_os("GEMINI_UNBOX_HISTORY_PATH").filter(|s| !s.is_empty()) {
        return PathBuf::from(raw);
    }
    match policy.allowlist_path.parent() {
        Some(dir) => dir.join("history.json"),
        None => PathBuf::from("history.json"),
    }
}

/// Return how many times `rule` has already been manually allowed via `host_exec`.
pub fn lookup_prior_allow_count(policy: &PolicyConfig, rule: &SuggestedRule, cwd: &Path) -> u32 {
    let store = HistoryStore::load(&history_path_for_policy(policy));
    let key = rule.counter_key(&cwd.display().to_string());
    store
        .counters
        .iter()
        .find(|c| c.key == key)
        .map(|c| c.count)
        .unwrap_or(0)
}

/// Record a manually approved `host_exec` run in `history.json` and return its updated `Allow` count.
pub fn record_manual_execution(policy: &PolicyConfig, argv: &[String], cwd: &Path) -> u32 {
    let path = history_path_for_policy(policy);
    let mut store = HistoryStore::load(&path);
    let now = now_unix_secs();
    let cwd_str = cwd.display().to_string();

    let promo = policy.primary_promotion_option(argv, cwd).ok().flatten();
    let mut entry_count = 1u32;

    let suggested = if let Some((opt, _)) = promo {
        let s_rule = SuggestedRule::from_scope_rule(&opt.rule, &cwd_str);
        let key = s_rule.counter_key(&cwd_str);

        let idx = if let Some(pos) = store.counters.iter().position(|c| c.key == key) {
            pos
        } else {
            store.counters.push(RuleCounter {
                key: key.clone(),
                rule: s_rule.clone(),
                last_cwd: cwd_str.clone(),
                count: 0,
            });
            store.counters.len() - 1
        };

        let counter = &mut store.counters[idx];
        counter.count = counter.count.saturating_add(1);
        counter.last_cwd = cwd_str.clone();
        counter.rule = s_rule.clone();
        entry_count = counter.count;
        Some(s_rule)
    } else {
        if let Some(prev) = store
            .recent
            .iter()
            .find(|r| r.cwd == cwd_str && r.argv == argv)
        {
            entry_count = prev.count.saturating_add(1);
        }
        None
    };

    if store.counters.len() > MAX_COUNTER_ITEMS {
        let drop_n = store.counters.len() - MAX_COUNTER_ITEMS;
        store.counters.drain(0..drop_n);
    }

    store.recent.retain(|existing| {
        if existing.cwd != cwd_str {
            return true;
        }
        match (&existing.suggested, &suggested) {
            (Some(a), Some(b)) => a.counter_key(&cwd_str) != b.counter_key(&cwd_str),
            _ => existing.argv != argv,
        }
    });

    store.recent.insert(
        0,
        RecentEntry {
            argv: argv.to_vec(),
            cwd: cwd_str,
            timestamp_secs: now,
            count: entry_count,
            suggested,
        },
    );
    if store.recent.len() > MAX_RECENT_ITEMS {
        store.recent.truncate(MAX_RECENT_ITEMS);
    }

    let _ = store.save(&path);
    entry_count
}

/// Promote a rule from the companion capsule's Recent list into `allowlist.json`.
#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub fn promote_rule_to_allowlist(
    policy: &PolicyConfig,
    rule: &SuggestedRule,
    cwd_str: &str,
) -> Result<(), String> {
    let cwd_path = PathBuf::from(cwd_str);
    if cwd_path.is_dir() {
        let _ = policy.add_extra_root(cwd_str)?;
    }
    policy.apply_scope_rule(&cwd_path, false, &rule.to_scope_rule())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn shorten_tail(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let tail: String = chars[chars.len() - max_chars.saturating_sub(1)..]
            .iter()
            .collect();
        format!("…{}", tail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{PolicyDecision, clean_canonical_path};

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn tracks_prior_allow_counts_and_promotes_cleanly() {
        let base = env::temp_dir().join(format!("gemini_unbox_hist_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = clean_canonical_path(fs::canonicalize(&repo).unwrap());
        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base.join("allowlist.json"),
        };

        let rule = SuggestedRule {
            kind: SuggestedKind::Prefix,
            tokens: s(&["cargo", "clippy"]),
            display: "cargo clippy *".to_string(),
        };

        // Initially 0 prior allows
        assert_eq!(lookup_prior_allow_count(&policy, &rule, &repo), 0);

        // 1st manual run -> count becomes 1
        assert_eq!(
            record_manual_execution(&policy, &s(&["cargo", "clippy"]), &repo),
            1
        );
        assert_eq!(lookup_prior_allow_count(&policy, &rule, &repo), 1);

        // 2nd manual run with extra flags -> count becomes 2 under same `cargo clippy *` prefix
        assert_eq!(
            record_manual_execution(&policy, &s(&["cargo", "clippy", "--all-targets"]), &repo),
            2
        );
        assert_eq!(lookup_prior_allow_count(&policy, &rule, &repo), 2);

        promote_rule_to_allowlist(&policy, &rule, &repo.display().to_string()).unwrap();
        assert!(matches!(
            policy
                .evaluate_command(&s(&["cargo", "clippy"]), &repo)
                .unwrap(),
            PolicyDecision::FastPass(_)
        ));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn shells_and_scripts_never_produce_suggested_rules() {
        let base = env::temp_dir().join(format!("gemini_unbox_hist_sh_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = clean_canonical_path(fs::canonicalize(&repo).unwrap());
        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base.join("allowlist.json"),
        };

        let _ = record_manual_execution(&policy, &s(&["sh", "-c", "echo hi"]), &repo);
        let _ = record_manual_execution(&policy, &s(&["python3", "run.py"]), &repo);

        let store = HistoryStore::load(&history_path_for_policy(&policy));
        assert!(store.counters.is_empty());
        assert!(store.recent.iter().all(|r| r.suggested.is_none()));

        let _ = fs::remove_dir_all(&base);
    }
}
