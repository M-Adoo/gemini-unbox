//! Layer 1: Execution history, progressive `Allow` counter, and untrusted workspace prompt state (`history.json`).
//!
//! Directly reuses `policy::ScopeRule` without duplicate rule wrapper structs, records
//! `matched_allowlist` when an already-allowlisted command was routed through `host_exec`
//! by client-side security review, tracks active untrusted workspace candidates (`pending_root`)
//! with `.git` root alignment and per-folder dismissal cooldown (`dismissed_roots`), and supports
//! auto-clearing on `fast_pass`, 20-minute TTL expiry for non-promotable hints, and 1-click UI dismissal (`×`).

use crate::fs_store::{now_unix_secs, read_json_or_default, update_json_locked};
use crate::paths::{canonicalize_clean, expand_tilde, paths_equal};
use crate::policy::{
    PolicyConfig, PolicyDecision, ScopeRule, is_path_inside_roots, suggest_workspace_root,
    validate_safe_workspace_dir,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const MAX_RECENT_ITEMS: usize = 16;
const MAX_COUNTER_ITEMS: usize = 128;
const MAX_DISMISSED_ROOTS: usize = 32;

/// Informational non-promotable entries (`客户端复核` / `仅单次确认`) auto-expire after 20 minutes.
pub const INFO_RECENT_TTL_SECS: u64 = 20 * 60;

/// Untrusted workspace root capsule prompt auto-expires after 12 hours of inactivity.
pub const PENDING_ROOT_TTL_SECS: u64 = 12 * 60 * 60;

/// Dismissed workspace root prompt stays muted for 24 hours unless manually added.
pub const DISMISSED_ROOT_COOLDOWN_SECS: u64 = 24 * 60 * 60;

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
    /// Populated when `argv` already matched an active `allowlist.json` rule at execution time,
    /// meaning the prompt came from Gemini Desktop App's client-side policy rather than `gemini-unbox`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_allowlist: Option<String>,
}

impl RecentEntry {
    pub fn is_expired_informational(&self, now_secs: u64) -> bool {
        self.scope.is_none()
            && (self.timestamp_secs == 0
                || now_secs.saturating_sub(self.timestamp_secs) > INFO_RECENT_TTL_SECS)
    }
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

/// Newly observed, safe, not-yet-authorized project root surfaced on the Dynamic Prism Island.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRoot {
    pub root_path: String,
    #[serde(default)]
    pub last_cwd: String,
    #[serde(default)]
    pub timestamp_secs: u64,
}

/// Cooldown record when the user clicks `×` to dismiss a workspace prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DismissedRoot {
    pub root_path: String,
    #[serde(default)]
    pub dismissed_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryStore {
    #[serde(default = "default_one")]
    pub version: u32,
    #[serde(default)]
    pub recent: Vec<RecentEntry>,
    #[serde(default)]
    pub counters: Vec<RuleCounter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_root: Option<PendingRoot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed_roots: Vec<DismissedRoot>,
}

impl Default for HistoryStore {
    fn default() -> Self {
        Self {
            version: 1,
            recent: Vec::new(),
            counters: Vec::new(),
            pending_root: None,
            dismissed_roots: Vec::new(),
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
        if store
            .pending_root
            .as_ref()
            .is_some_and(|p| p.root_path.trim().is_empty())
        {
            store.pending_root = None;
        }
        store
            .dismissed_roots
            .retain(|d| !d.root_path.trim().is_empty());
        store
    }
}

pub fn history_path_for(policy: &PolicyConfig) -> PathBuf {
    policy.state_dir().join("history.json")
}

pub fn is_path_dismissed(target: &Path, dismissed: &[DismissedRoot], now_secs: u64) -> bool {
    let active_roots: Vec<PathBuf> = dismissed
        .iter()
        .filter(|d| {
            d.dismissed_secs > 0
                && now_secs.saturating_sub(d.dismissed_secs) <= DISMISSED_ROOT_COOLDOWN_SECS
        })
        .map(|d| expand_tilde(&d.root_path))
        .collect();
    !active_roots.is_empty() && is_path_inside_roots(target, &active_roots)
}

pub fn active_pending_root_in(
    store: &HistoryStore,
    effective_roots: &[PathBuf],
    now_secs: u64,
) -> Option<PendingRoot> {
    let pr = store.pending_root.as_ref()?;
    if pr.timestamp_secs == 0 || now_secs.saturating_sub(pr.timestamp_secs) > PENDING_ROOT_TTL_SECS
    {
        return None;
    }
    let canon = canonicalize_clean(Path::new(&pr.root_path)).ok()?;
    if !canon.is_dir() || validate_safe_workspace_dir(&canon).is_err() {
        return None;
    }
    if is_path_inside_roots(&canon, effective_roots)
        || is_path_dismissed(&canon, &store.dismissed_roots, now_secs)
    {
        return None;
    }
    Some(PendingRoot {
        root_path: canon.display().to_string(),
        last_cwd: pr.last_cwd.clone(),
        timestamp_secs: pr.timestamp_secs,
    })
}

fn prune_expired_dismissals(dismissed: &mut Vec<DismissedRoot>, now_secs: u64) {
    dismissed.retain(|d| {
        d.dismissed_secs > 0
            && now_secs.saturating_sub(d.dismissed_secs) <= DISMISSED_ROOT_COOLDOWN_SECS
    });
}

fn upsert_pending_root_in_store(
    store: &mut HistoryStore,
    cwd: &Path,
    effective_roots: &[PathBuf],
    now_secs: u64,
) -> Option<PathBuf> {
    prune_expired_dismissals(&mut store.dismissed_roots, now_secs);

    if is_path_inside_roots(cwd, effective_roots) {
        if store
            .pending_root
            .as_ref()
            .is_some_and(|pr| is_path_inside_roots(Path::new(&pr.root_path), effective_roots))
        {
            store.pending_root = None;
        }
        return None;
    }

    let candidate = suggest_workspace_root(cwd);
    if !candidate.is_dir()
        || validate_safe_workspace_dir(&candidate).is_err()
        || is_path_inside_roots(&candidate, effective_roots)
        || is_path_dismissed(&candidate, &store.dismissed_roots, now_secs)
    {
        return None;
    }

    store.pending_root = Some(PendingRoot {
        root_path: candidate.display().to_string(),
        last_cwd: cwd.display().to_string(),
        timestamp_secs: now_secs,
    });
    Some(candidate)
}

/// Record an observed working directory when `host_run` encounters an unauthorized `cwd`.
/// Aligns subdirectories to their `.git` repository root and respects the 24h dismissal cooldown.
pub fn note_untrusted_workspace(policy: &PolicyConfig, cwd: &Path) -> Option<PathBuf> {
    let roots = policy.effective_roots();
    let path = history_path_for(policy);
    let now = now_unix_secs();

    if is_path_inside_roots(cwd, &roots) {
        if path.exists() {
            let snap = HistoryStore::load(&path);
            if snap
                .pending_root
                .as_ref()
                .is_some_and(|pr| is_path_inside_roots(Path::new(&pr.root_path), &roots))
            {
                let _ =
                    update_json_locked(&path, true, |store: &mut HistoryStore| {
                        if store.pending_root.as_ref().is_some_and(|pr| {
                            is_path_inside_roots(Path::new(&pr.root_path), &roots)
                        }) {
                            store.pending_root = None;
                        }
                        Ok(())
                    });
            }
        }
        return None;
    }

    let candidate = suggest_workspace_root(cwd);
    if !candidate.is_dir()
        || validate_safe_workspace_dir(&candidate).is_err()
        || is_path_inside_roots(&candidate, &roots)
    {
        return None;
    }

    if path.exists() {
        let snap = HistoryStore::load(&path);
        if is_path_dismissed(&candidate, &snap.dismissed_roots, now) {
            return None;
        }
        if let Some(ref pr) = snap.pending_root
            && paths_equal(Path::new(&pr.root_path), &candidate)
            && now.saturating_sub(pr.timestamp_secs) < 60
        {
            return Some(candidate);
        }
    }

    update_json_locked(&path, true, |store: &mut HistoryStore| {
        store.version = 1;
        Ok(upsert_pending_root_in_store(store, cwd, &roots, now))
    })
    .ok()
    .flatten()
}

/// Clear `pending_root`, matching `dismissed_roots`, and redundant `FolderOnly` entries once a
/// workspace directory has been authorized.
pub fn clear_root_state_after_authorize(policy: &PolicyConfig, authorized_root: &Path) {
    let path = history_path_for(policy);
    if !path.exists() {
        return;
    }
    let auth_vec = vec![authorized_root.to_path_buf()];
    let _ = update_json_locked(&path, true, |store: &mut HistoryStore| {
        if store
            .pending_root
            .as_ref()
            .is_some_and(|pr| is_path_inside_roots(Path::new(&pr.root_path), &auth_vec))
        {
            store.pending_root = None;
        }
        store
            .dismissed_roots
            .retain(|d| !paths_equal(Path::new(&d.root_path), authorized_root));
        store.recent.retain(|r| {
            !(r.scope == Some(ScopeRule::FolderOnly)
                && is_path_inside_roots(Path::new(&r.cwd), &auth_vec))
        });
        Ok(())
    });
}

/// Approve the currently pending workspace root (1-click `+ Trust` / `+ 信任` on Dynamic Prism Island).
#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub fn approve_pending_root(policy: &PolicyConfig) -> Result<Option<String>, String> {
    let path = history_path_for(policy);
    let snap = HistoryStore::load(&path);
    let Some(pr) = active_pending_root_in(&snap, &policy.effective_roots(), now_unix_secs()) else {
        return Ok(None);
    };
    let (_, canon) = policy.add_allowed_root(&pr.root_path)?;
    clear_root_state_after_authorize(policy, Path::new(&canon));
    Ok(Some(canon))
}

/// Dismiss the currently pending workspace root (`×` button) and mute re-prompts for 24 hours.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn dismiss_pending_root(policy: &PolicyConfig) -> Result<bool, String> {
    let path = history_path_for(policy);
    if !path.exists() {
        return Ok(false);
    }
    let now = now_unix_secs();
    update_json_locked(&path, true, |store: &mut HistoryStore| {
        prune_expired_dismissals(&mut store.dismissed_roots, now);
        let Some(pr) = store.pending_root.take() else {
            return Ok(false);
        };
        let pr_path = PathBuf::from(&pr.root_path);
        store
            .dismissed_roots
            .retain(|d| !paths_equal(Path::new(&d.root_path), &pr_path));
        store.dismissed_roots.push(DismissedRoot {
            root_path: pr.root_path.clone(),
            dismissed_secs: now,
        });
        if store.dismissed_roots.len() > MAX_DISMISSED_ROOTS {
            let drop_n = store.dismissed_roots.len() - MAX_DISMISSED_ROOTS;
            store.dismissed_roots.drain(0..drop_n);
        }
        let muted = vec![pr_path];
        store.recent.retain(|r| {
            !(r.scope == Some(ScopeRule::FolderOnly)
                && is_path_inside_roots(Path::new(&r.cwd), &muted))
        });
        Ok(true)
    })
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
    let effective_roots = policy.effective_roots();

    let already_matched = match policy.evaluate_command(argv, cwd) {
        Ok(PolicyDecision::FastPass(matched)) => Some(matched.display()),
        _ => None,
    };
    let promo = if already_matched.is_some() {
        None
    } else {
        policy.primary_promotion_rule(argv, cwd).ok().flatten()
    };

    update_json_locked(&path, true, |store: &mut HistoryStore| {
        store.version = 1;
        store.recent.retain(|r| !r.is_expired_informational(now));
        let _ = upsert_pending_root_in_store(store, cwd, &effective_roots, now);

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
                matched_allowlist: already_matched.clone(),
            },
        );
        if store.recent.len() > MAX_RECENT_ITEMS {
            store.recent.truncate(MAX_RECENT_ITEMS);
        }

        Ok(entry_count)
    })
    .unwrap_or(1)
}

/// Automatically clear any stale `recent` entry for `(cwd, argv)` once that command succeeds via
/// `fast_pass` (performs a lock-free pre-check first so normal `fast_pass` calls incur zero writes).
pub fn clear_recent_on_fast_pass(policy: &PolicyConfig, argv: &[String], cwd: &Path) {
    let path = history_path_for(policy);
    if !path.exists() {
        return;
    }
    let cwd_str = cwd.display().to_string();
    let snapshot = HistoryStore::load(&path);
    let has_stale_recent = snapshot
        .recent
        .iter()
        .any(|r| r.cwd == cwd_str && r.argv == argv);
    let has_stale_root = snapshot.pending_root.as_ref().is_some_and(|pr| {
        is_path_inside_roots(Path::new(&pr.root_path), &policy.effective_roots())
    });
    if !has_stale_recent && !has_stale_root {
        return;
    }
    let roots = policy.effective_roots();
    let now = now_unix_secs();
    let _ = update_json_locked(&path, true, |store: &mut HistoryStore| {
        store
            .recent
            .retain(|r| !(r.cwd == cwd_str && r.argv == argv) && !r.is_expired_informational(now));
        if store
            .pending_root
            .as_ref()
            .is_some_and(|pr| is_path_inside_roots(Path::new(&pr.root_path), &roots))
        {
            store.pending_root = None;
        }
        Ok(())
    });
}

/// Dismiss a single entry from `history.json` when the user clicks `×` in the `⚡ 待提权` drawer.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn dismiss_recent_entry(
    policy: &PolicyConfig,
    argv: &[String],
    cwd_str: &str,
) -> Result<bool, String> {
    let path = history_path_for(policy);
    if !path.exists() {
        return Ok(false);
    }
    update_json_locked(&path, true, |store: &mut HistoryStore| {
        let before = store.recent.len();
        store
            .recent
            .retain(|r| !(r.cwd == cwd_str && r.argv == argv));
        Ok(store.recent.len() != before)
    })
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
        let root = suggest_workspace_root(&cwd_path);
        let (_, canon) = policy.add_allowed_root(&root.display().to_string())?;
        clear_root_state_after_authorize(policy, Path::new(&canon));
    }
    policy.apply_scope_rule(&cwd_path, false, scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::canonicalize_clean;
    use crate::policy::{PolicyDecision, RuleKind};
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
    fn pending_root_aligns_git_subdir_respects_dismiss_cooldown_and_approves_cleanly() {
        let base = tempfile::tempdir().unwrap();
        let base_canon = canonicalize_clean(base.path()).unwrap();
        let repo_a = base_canon.join("token-helper");
        let sub_a = repo_a.join("packages").join("worker");
        let repo_b = base_canon.join("another-app");
        fs::create_dir_all(&sub_a).unwrap();
        fs::create_dir_all(repo_a.join(".git")).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base_canon.join("allowlist.json"),
        };

        // 1. Subdirectory activity inside Git repo aligns `pending_root` to `.git` root (`repo_a`)
        assert_eq!(
            note_untrusted_workspace(&policy, &sub_a),
            Some(repo_a.clone())
        );
        let store1 = HistoryStore::load(&history_path_for(&policy));
        let active1 = active_pending_root_in(&store1, &policy.effective_roots(), now_unix_secs())
            .expect("pending_root should be active");
        assert_eq!(active1.root_path, repo_a.display().to_string());

        // 2. Dismissing `repo_a` mutes both `repo_a` and its subdirectories during 24h cooldown
        assert!(dismiss_pending_root(&policy).unwrap());
        assert_eq!(note_untrusted_workspace(&policy, &sub_a), None);
        assert_eq!(note_untrusted_workspace(&policy, &repo_a), None);

        // 3. Another untrusted project `repo_b` still prompts normally while `repo_a` is muted
        assert_eq!(
            note_untrusted_workspace(&policy, &repo_b),
            Some(repo_b.clone())
        );

        // 4. Expiring cooldown (>24h) allows `repo_a` to surface again, and 1-click approve authorizes it
        update_json_locked(&history_path_for(&policy), true, |st: &mut HistoryStore| {
            for d in &mut st.dismissed_roots {
                d.dismissed_secs = now_unix_secs().saturating_sub(DISMISSED_ROOT_COOLDOWN_SECS + 5);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            note_untrusted_workspace(&policy, &sub_a),
            Some(repo_a.clone())
        );
        let approved = approve_pending_root(&policy).unwrap();
        assert_eq!(approved, Some(repo_a.display().to_string()));
        assert!(is_path_inside_roots(&sub_a, &policy.effective_roots()));
        let store_after = HistoryStore::load(&history_path_for(&policy));
        assert!(store_after.pending_root.is_none());
    }

    #[test]
    fn inline_shells_blocked_while_workspace_scripts_and_client_review_auto_clear() {
        let base = tempfile::tempdir().unwrap();
        let repo = base.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = canonicalize_clean(&repo).unwrap();
        let script = repo.join("run.py");
        fs::write(&script, "print('ok')\n").unwrap();

        let policy = PolicyConfig {
            allowed_roots: vec![repo.clone()],
            allowlist_path: base.path().join("allowlist.json"),
        };

        // 1. Inline `-c` shell/python never produces a suggested scope and can be dismissed
        let _ = record_manual_execution(&policy, &s(&["sh", "-c", "echo hi"]), &repo);
        let _ = record_manual_execution(&policy, &s(&["python3", "-c", "print(1)"]), &repo);
        let store = HistoryStore::load(&history_path_for(&policy));
        assert!(store.counters.is_empty());
        assert!(store.recent.iter().all(|r| r.scope.is_none()));
        assert!(
            dismiss_recent_entry(
                &policy,
                &s(&["sh", "-c", "echo hi"]),
                &repo.display().to_string()
            )
            .unwrap()
        );

        // 2. Concrete workspace `python3 run.py` DOES produce a canonical file-pinned scope
        let _ = record_manual_execution(&policy, &s(&["python3", "run.py", "--fast"]), &repo);
        let store2 = HistoryStore::load(&history_path_for(&policy));
        assert_eq!(store2.counters.len(), 1);
        assert_eq!(
            store2.recent[0].scope,
            Some(ScopeRule::Prefix(vec![
                "python3".to_string(),
                script.display().to_string()
            ]))
        );

        // 3. Client-review entry (`matched_allowlist`) is cleared automatically upon `fast_pass`
        policy
            .add_allowlist_rule(RuleKind::Prefix, &s(&["cargo", "run"]))
            .unwrap();
        let inst_argv = s(&["cargo", "run", "--release", "--", "install"]);
        let _ = record_manual_execution(&policy, &inst_argv, &repo);
        let store3 = HistoryStore::load(&history_path_for(&policy));
        assert_eq!(
            store3.recent[0].matched_allowlist.as_deref(),
            Some("cargo run *")
        );

        clear_recent_on_fast_pass(&policy, &inst_argv, &repo);
        let store4 = HistoryStore::load(&history_path_for(&policy));
        assert!(!store4.recent.iter().any(|r| r.argv == inst_argv));
    }
}
