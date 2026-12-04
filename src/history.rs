//! Layer 1: Execution history & progressive `Allow` counter (`history.json`).
//!
//! Directly reuses `policy::ScopeRule` without duplicate rule wrapper structs.

use crate::fs_store::{now_unix_secs, read_json_or_default, update_json_locked};
use crate::policy::{PolicyConfig, ScopeRule};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const MAX_RECENT_ITEMS: usize = 16;
const MAX_COUNTER_ITEMS: usize = 128;

fn default_one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub argv: Vec<String>,
    pub cwd: String,
    #[serde(default)]
    pub timestamp_secs: u64,
    #[serde(default = "default_one")]
    pub count: u32,
    #[serde(default, alias = "suggested", skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleCounter {
    pub key: String,
    #[serde(alias = "rule")]
    pub scope: ScopeRule,
    #[serde(default)]
    pub last_cwd: String,
    #[serde(default)]
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryStore {
    #[serde(default = "default_one")]
    pub version: u32,
    #[serde(default)]
    pub recent: Vec<RecentEntry>,
    #[serde(default)]
    pub counters: Vec<RuleCounter>,
}

impl Default for HistoryStore {
    fn default() -> Self {
        Self {
            version: 1,
            recent: Vec::new(),
            counters: Vec::new(),
        }
    }
}

impl HistoryStore {
    pub fn load(path: &Path) -> Self {
        let mut store: Self = read_json_or_default(path);
        store.recent.retain(|r| !r.argv.is_empty());
        store
            .counters
            .retain(|c| !c.key.is_empty() && c.scope.is_well_formed());
        store
    }
}

pub fn history_path_for(policy: &PolicyConfig) -> PathBuf {
    policy.state_dir().join("history.json")
}

/// Return how many times `scope` has already been manually allowed.
pub fn lookup_prior_allow_count(policy: &PolicyConfig, scope: &ScopeRule, cwd: &Path) -> u32 {
    let store = HistoryStore::load(&history_path_for(policy));
    let key = scope.counter_key(&cwd.display().to_string());
    store
        .counters
        .iter()
        .find(|c| c.key == key)
        .map(|c| c.count)
        .unwrap_or(0)
}

/// Record a manually approved run in `history.json` under an exclusive file lock and return its updated count.
pub fn record_manual_execution(policy: &PolicyConfig, argv: &[String], cwd: &Path) -> u32 {
    let path = history_path_for(policy);
    let now = now_unix_secs();
    let cwd_str = cwd.display().to_string();
    let promo = policy.primary_promotion_rule(argv, cwd).ok().flatten();

    update_json_locked(&path, true, |store: &mut HistoryStore| {
        store.version = 1;
        let mut entry_count = 1u32;

        let scope_opt = if let Some((rule, _)) = promo.clone() {
            let key = rule.counter_key(&cwd_str);
            let idx = if let Some(pos) = store.counters.iter().position(|c| c.key == key) {
                pos
            } else {
                store.counters.push(RuleCounter {
                    key: key.clone(),
                    scope: rule.clone(),
                    last_cwd: cwd_str.clone(),
                    count: 0,
                });
                store.counters.len() - 1
            };

            let counter = &mut store.counters[idx];
            counter.count = counter.count.saturating_add(1);
            counter.last_cwd = cwd_str.clone();
            counter.scope = rule.clone();
            entry_count = counter.count;
            Some(rule)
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
            match (&existing.scope, &scope_opt) {
                (Some(a), Some(b)) => a.counter_key(&cwd_str) != b.counter_key(&cwd_str),
                _ => existing.argv != argv,
            }
        });

        store.recent.insert(
            0,
            RecentEntry {
                argv: argv.to_vec(),
                cwd: cwd_str.clone(),
                timestamp_secs: now,
                count: entry_count,
                scope: scope_opt,
            },
        );
        if store.recent.len() > MAX_RECENT_ITEMS {
            store.recent.truncate(MAX_RECENT_ITEMS);
        }

        Ok(entry_count)
    })
    .unwrap_or(1)
}

/// Promote a rule from the companion capsule's Recent list into `allowlist.json`.
#[cfg(any(target_os = "macos", windows, test))]
pub fn promote_rule_to_allowlist(
    policy: &PolicyConfig,
    scope: &ScopeRule,
    cwd_str: &str,
) -> Result<(), String> {
    let cwd_path = PathBuf::from(cwd_str);
    if cwd_path.is_dir() {
        let _ = policy.add_allowed_root(cwd_str)?;
    }
    policy.apply_scope_rule(&cwd_path, false, scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::canonicalize_clean;
    use crate::policy::PolicyDecision;
    use std::fs;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn tracks_prior_allow_counts_and_promotes_cleanly() {
        let base = tempfile::tempdir().unwrap();
        let repo = base.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = canonicalize_clean(&repo).unwrap();
        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base.path().join("allowlist.json"),
        };

        let rule = ScopeRule::Prefix(s(&["cargo", "clippy"]));

        assert_eq!(lookup_prior_allow_count(&policy, &rule, &repo), 0);
        assert_eq!(
            record_manual_execution(&policy, &s(&["cargo", "clippy"]), &repo),
            1
        );
        assert_eq!(lookup_prior_allow_count(&policy, &rule, &repo), 1);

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
    }

    #[test]
    fn shells_and_scripts_never_produce_suggested_rules() {
        let base = tempfile::tempdir().unwrap();
        let repo = base.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = canonicalize_clean(&repo).unwrap();
        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base.path().join("allowlist.json"),
        };

        let _ = record_manual_execution(&policy, &s(&["sh", "-c", "echo hi"]), &repo);
        let _ = record_manual_execution(&policy, &s(&["python3", "run.py"]), &repo);

        let store = HistoryStore::load(&history_path_for(&policy));
        assert!(store.counters.is_empty());
        assert!(store.recent.iter().all(|r| r.scope.is_none()));
    }
}
