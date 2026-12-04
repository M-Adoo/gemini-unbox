//! Layer 3: Cross-platform Companion Capsule state (`ui.json`), domain snapshot,
//! segmented drawer / pagination controller, and pre-formatted `CompanionViewModel`.
//!
//! All localized UI strings, drawer counters, pagination slices, tooltips, and row formatting
//! live here in one place so `ui/macos/companion.rs` and `ui/win32/companion.rs` only render controls.

use super::geometry::PanelMode;
use crate::env_bridge::{EnvBridge, env_bridge_path_for, mask_secret};
use crate::exec::{active_exec_path, current_active_command_label};
use crate::fs_store::{now_unix_secs, read_json_or_default, update_json_locked};
use crate::history::{
    HistoryStore, INFO_RECENT_TTL_SECS, dismiss_recent_entry, history_path_for,
    promote_rule_to_allowlist,
};
use crate::paths::{config_dir, shorten_home_path, truncate_end};
use crate::policy::{CommandRule, PolicyConfig, PolicyDecision, RuleKind, ScopeRule};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Default inset from Gemini Desktop App's right window border (`20pt`).
pub const DEFAULT_RIGHT_INSET: i64 = 20;
/// Default offset above Gemini Desktop App's bottom window border (`116pt`, right above input bar).
pub const DEFAULT_BOTTOM_OFFSET: i64 = 116;

const MAX_RECENT_WIN32_ROWS: usize = 3;
const MAX_RECENT_DRAWER_ROWS: usize = 12;
const RULES_PER_PAGE: usize = 4;
const ROOTS_PER_PAGE: usize = 3;

/// Poll background 12h update schedule every ~30 minutes (`5140 * 0.35s ≈ 1800s`).
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub const UPDATE_CHECK_TICK_STRIDE: u32 = 5140;

fn default_right_inset() -> i64 {
    DEFAULT_RIGHT_INSET
}

fn default_bottom_offset() -> i64 {
    DEFAULT_BOTTOM_OFFSET
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedUiState {
    #[serde(default = "default_right_inset")]
    pub right_inset: i64,
    #[serde(default = "default_bottom_offset")]
    pub bottom_offset: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_x: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_y: Option<i64>,
    #[serde(default)]
    pub hidden: bool,
}

impl Default for SavedUiState {
    fn default() -> Self {
        Self {
            right_inset: DEFAULT_RIGHT_INSET,
            bottom_offset: DEFAULT_BOTTOM_OFFSET,
            window_x: None,
            window_y: None,
            hidden: false,
        }
    }
}

impl SavedUiState {
    pub fn normalized(mut self) -> Self {
        self.right_inset = self.right_inset.max(8);
        self.bottom_offset = self.bottom_offset.max(8);
        self
    }
}

/// Active segmented drawer tab in the expanded Dynamic Prism Island console.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawerTab {
    #[default]
    Recent,
    Rules,
    Workspace,
}

pub fn ui_state_path() -> PathBuf {
    config_dir().join("ui.json")
}

pub fn companion_stop_path() -> PathBuf {
    config_dir().join("companion.stop")
}

pub fn companion_lock_path() -> PathBuf {
    config_dir().join("companion.lock")
}

#[cfg(target_os = "macos")]
pub fn companion_pid_path() -> PathBuf {
    config_dir().join("companion.pid")
}

pub fn load_saved_ui_state() -> SavedUiState {
    read_json_or_default::<SavedUiState>(&ui_state_path()).normalized()
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub fn save_anchor_offsets(right_inset: i64, bottom_offset: i64, fallback_xy: Option<(i64, i64)>) {
    let _ = update_json_locked(&ui_state_path(), true, |cur: &mut SavedUiState| {
        cur.right_inset = right_inset.max(8);
        cur.bottom_offset = bottom_offset.max(8);
        if let Some((wx, wy)) = fallback_xy {
            cur.window_x = Some(wx);
            cur.window_y = Some(wy);
        }
        Ok(())
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentRow {
    pub raw_argv: Vec<String>,
    pub display: String,
    pub full_display: String,
    pub cwd: String,
    pub short_cwd: String,
    pub count: u32,
    pub scope: Option<ScopeRule>,
    /// Present when this command already matched an active local allowlist rule (`e.g. cargo run *`),
    /// meaning Gemini Desktop App's client-side policy (`Sybill`) triggered the manual prompt.
    pub client_review_rule: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootRow {
    pub full_path: String,
    pub short_display: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvRow {
    pub key: String,
    pub masked_value: String,
    pub scope_prog: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CompanionSnapshot {
    pub recent: Vec<RecentRow>,
    pub rules: Vec<CommandRule>,
    pub roots: Vec<RootRow>,
    pub env_rows: Vec<EnvRow>,
    pub auto_update_enabled: bool,
    pub available_update: Option<String>,
    pub active_cmd: Option<String>,
    pub aqua_ready: bool,
}

impl CompanionSnapshot {
    pub fn capture(policy: &PolicyConfig) -> Self {
        let rules = policy.saved_rules();
        let roots = policy
            .display_roots()
            .into_iter()
            .map(|r| RootRow {
                short_display: shorten_home_path(&r),
                full_path: r,
            })
            .collect::<Vec<_>>();

        let env_path = env_bridge_path_for(policy);
        let mut env_rows = Vec::new();
        if let Ok(bridge) = EnvBridge::load(&env_path) {
            for (k, v) in &bridge.global_env {
                env_rows.push(EnvRow {
                    key: k.clone(),
                    masked_value: mask_secret(v),
                    scope_prog: None,
                });
            }
            for (prog, map) in &bridge.scoped_env {
                for (k, v) in map {
                    env_rows.push(EnvRow {
                        key: k.clone(),
                        masked_value: mask_secret(v),
                        scope_prog: Some(prog.clone()),
                    });
                }
            }
        }

        let now = now_unix_secs();
        let store = HistoryStore::load(&history_path_for(policy));
        let mut recent = Vec::new();
        for entry in &store.recent {
            let cwd_path = PathBuf::from(&entry.cwd);
            let live_fast_pass = if cwd_path.is_dir() {
                match policy.evaluate_command(&entry.argv, &cwd_path) {
                    Ok(PolicyDecision::FastPass(matched)) => Some(matched.display()),
                    _ => None,
                }
            } else {
                None
            };

            if entry.scope.is_some() && live_fast_pass.is_some() {
                continue;
            }

            let effective_scope = match &entry.scope {
                Some(s) => Some(s.clone()),
                None if live_fast_pass.is_none() && cwd_path.is_dir() => policy
                    .primary_promotion_rule(&entry.argv, &cwd_path)
                    .ok()
                    .flatten()
                    .map(|(r, _)| r),
                None => None,
            };

            // Non-promotable informational hints (`客户端复核` / `仅单次确认`) auto-expire after 20 minutes
            if effective_scope.is_none()
                && (entry.timestamp_secs == 0
                    || now.saturating_sub(entry.timestamp_secs) > INFO_RECENT_TTL_SECS)
            {
                continue;
            }

            let client_review_rule = if effective_scope.is_none() {
                entry.matched_allowlist.clone().or(live_fast_pass)
            } else {
                None
            };

            let raw_disp = match &effective_scope {
                Some(scope) => scope.display(&entry.cwd),
                None => entry
                    .argv
                    .iter()
                    .map(|tok| {
                        if tok.starts_with('/') || tok.contains('\\') {
                            shorten_home_path(tok)
                        } else {
                            tok.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            };

            recent.push(RecentRow {
                raw_argv: entry.argv.clone(),
                display: truncate_end(&raw_disp, 28),
                full_display: truncate_end(&raw_disp, 40),
                short_cwd: shorten_home_path(&entry.cwd),
                cwd: entry.cwd.clone(),
                count: entry.count,
                scope: effective_scope,
                client_review_rule,
            });
            if recent.len() >= MAX_RECENT_DRAWER_ROWS {
                break;
            }
        }

        let up_state = crate::update::load_update_state_for(policy);
        let auto_update_enabled = crate::update::effective_auto_update_enabled(&up_state);
        let available_update = up_state
            .available_upgrade(env!("CARGO_PKG_VERSION"))
            .map(str::to_string);

        let active_cmd = current_active_command_label();
        let aqua_ready = detect_aqua_ready();

        Self {
            recent,
            rules,
            roots,
            env_rows,
            auto_update_enabled,
            available_update,
            active_cmd,
            aqua_ready,
        }
    }

    pub fn promotable_count(&self) -> usize {
        self.recent.iter().filter(|r| r.scope.is_some()).count()
    }
}

fn detect_aqua_ready() -> bool {
    #[cfg(target_os = "macos")]
    {
        config_dir().join("runner.sock").exists() || crate::exec::is_macos_aqua_session()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Action/status state of each card in the `⚡ 待提权` drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub enum RecentItemStatus {
    /// Can be promoted to `allowlist.json` with 1 click (`Prefix` or `Exact`).
    Promotable { is_exact: bool },
    /// Already matched by `allowlist.json`, prompted by Gemini Desktop App's client-side policy.
    ClientReview,
    /// Inline shell / eval / privilege command (`bash -c ...`) restricted to per-run approval.
    DynamicOneTime,
}

/// Pre-formatted view model consumed directly by OS renderers (`macos` & `win32`).
#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub struct CompanionViewModel {
    pub mode: PanelMode,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub active_tab: DrawerTab,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub collapsed_badge: String,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub collapsed_pending_pill: Option<String>,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub collapsed_update_pill: Option<String>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub collapsed_hover_tooltip: String,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub active_cmd_label: Option<String>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub aqua_ready: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub version_text: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub header_title: String,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub auto_update_enabled: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub auto_update_tooltip: &'static str,
    pub update_banner: Option<UpdateBannerVm>,
    // Drawer tab counts & full unpaginated item lists (used by macOS Dynamic Prism Island)
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub recent_total: usize,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub rules_total: usize,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub workspace_total: usize,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub drawer_recent: Vec<RecentDrawerItemVm>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub drawer_rules: Vec<RuleDrawerItemVm>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub drawer_workspace: Vec<WorkspaceDrawerItemVm>,
    // Win32 compact paged sections
    #[cfg_attr(not(windows), allow(dead_code))]
    pub recent_heading: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub recent_empty: &'static str,
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub recent_rows: Vec<RecentRowVm>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub rules_heading: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub rules_has_pager: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub rules_empty: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub rules_rows: Vec<(usize, String)>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub roots_heading: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub roots_has_pager: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub roots_empty: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub roots_rows: Vec<(usize, String, String)>,
}

#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub struct UpdateBannerVm {
    pub message: String,
    pub button_title: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub is_updating: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub struct RecentRowVm {
    pub index: usize,
    pub label: String,
    #[allow(dead_code)]
    pub tooltip: String,
    pub can_promote: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct RecentDrawerItemVm {
    pub index: usize,
    pub command: String,
    pub subtitle: String,
    pub tooltip: String,
    pub status: RecentItemStatus,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct RuleDrawerItemVm {
    pub index: usize,
    pub command: String,
    pub subtitle: &'static str,
    pub is_exact: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum WorkspaceItemKind {
    RootFolder,
    EnvVariable,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct WorkspaceDrawerItemVm {
    pub kind: WorkspaceItemKind,
    pub title: String,
    pub subtitle: String,
    pub tooltip: String,
    pub remove_action: UiAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub enum UiAction {
    Expand,
    Collapse,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    SwitchTab(DrawerTab),
    ToggleAutoUpdate,
    TriggerUpdate,
    PromoteRecent(usize),
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    DismissRecent(usize),
    RemoveRule(usize),
    RemoveRoot(usize),
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    RemoveEnv(usize),
    AddRootDialog,
    #[cfg_attr(not(windows), allow(dead_code))]
    RulesPrev,
    #[cfg_attr(not(windows), allow(dead_code))]
    RulesNext,
    #[cfg_attr(not(windows), allow(dead_code))]
    RootsPrev,
    #[cfg_attr(not(windows), allow(dead_code))]
    RootsNext,
}

pub struct CompanionController {
    pub policy: PolicyConfig,
    pub mode: PanelMode,
    pub active_tab: DrawerTab,
    tab_explicitly_chosen: bool,
    pub snapshot: CompanionSnapshot,
    pub updating_target: Option<String>,
    pub rules_page: usize,
    pub roots_page: usize,
    last_allowlist_mtime: Option<SystemTime>,
    last_history_mtime: Option<SystemTime>,
    last_update_mtime: Option<SystemTime>,
    last_env_mtime: Option<SystemTime>,
    last_active_mtime: Option<SystemTime>,
}

impl CompanionController {
    pub fn new(policy: PolicyConfig) -> Self {
        let hist_path = history_path_for(&policy);
        let up_path = crate::update::update_state_path_for(&policy);
        let env_path = env_bridge_path_for(&policy);
        let act_path = active_exec_path();

        let allow_mtime = file_mtime(&policy.allowlist_path);
        let hist_mtime = file_mtime(&hist_path);
        let up_mtime = file_mtime(&up_path);
        let env_mtime = file_mtime(&env_path);
        let active_mtime = file_mtime(&act_path);
        let snapshot = CompanionSnapshot::capture(&policy);
        let initial_tab = default_smart_tab(&snapshot);

        Self {
            policy,
            mode: PanelMode::Collapsed,
            active_tab: initial_tab,
            tab_explicitly_chosen: false,
            snapshot,
            updating_target: None,
            rules_page: 0,
            roots_page: 0,
            last_allowlist_mtime: allow_mtime,
            last_history_mtime: hist_mtime,
            last_update_mtime: up_mtime,
            last_env_mtime: env_mtime,
            last_active_mtime: active_mtime,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn has_update(&self) -> bool {
        self.snapshot.available_update.is_some()
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn is_busy(&self) -> bool {
        self.snapshot.active_cmd.is_some() || self.updating_target.is_some()
    }

    pub fn reload_now(&mut self) {
        let hist_path = history_path_for(&self.policy);
        let up_path = crate::update::update_state_path_for(&self.policy);
        let env_path = env_bridge_path_for(&self.policy);
        let act_path = active_exec_path();

        self.last_allowlist_mtime = file_mtime(&self.policy.allowlist_path);
        self.last_history_mtime = file_mtime(&hist_path);
        self.last_update_mtime = file_mtime(&up_path);
        self.last_env_mtime = file_mtime(&env_path);
        self.last_active_mtime = file_mtime(&act_path);

        let up_st = crate::update::load_update_state_for(&self.policy);
        self.snapshot = CompanionSnapshot::capture(&self.policy);
        if self.snapshot.available_update.is_none() || up_st.last_error.is_some() {
            self.updating_target = None;
        }
        if !self.tab_explicitly_chosen {
            self.active_tab = default_smart_tab(&self.snapshot);
        }
        self.clamp_pages();
    }

    pub fn poll_external_changes(&mut self) -> bool {
        let hist_path = history_path_for(&self.policy);
        let up_path = crate::update::update_state_path_for(&self.policy);
        let env_path = env_bridge_path_for(&self.policy);
        let act_path = active_exec_path();

        let cur_allow = file_mtime(&self.policy.allowlist_path);
        let cur_hist = file_mtime(&hist_path);
        let cur_up = file_mtime(&up_path);
        let cur_env = file_mtime(&env_path);
        let cur_act = file_mtime(&act_path);

        if cur_allow != self.last_allowlist_mtime
            || cur_hist != self.last_history_mtime
            || cur_up != self.last_update_mtime
            || cur_env != self.last_env_mtime
            || cur_act != self.last_active_mtime
        {
            self.reload_now();
            return true;
        }
        false
    }

    #[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
    pub fn handle_action(&mut self, action: UiAction, picked_folder: Option<String>) -> bool {
        match action {
            UiAction::Expand => {
                let _ = self.poll_external_changes();
                if !self.tab_explicitly_chosen {
                    self.active_tab = default_smart_tab(&self.snapshot);
                }
                self.mode = PanelMode::Expanded;
                true
            }
            UiAction::Collapse => {
                self.mode = PanelMode::Collapsed;
                self.tab_explicitly_chosen = false;
                true
            }
            UiAction::SwitchTab(tab) => {
                self.tab_explicitly_chosen = true;
                if self.active_tab != tab {
                    self.active_tab = tab;
                    true
                } else {
                    false
                }
            }
            UiAction::ToggleAutoUpdate => {
                let up_path = crate::update::update_state_path_for(&self.policy);
                let next = !self.snapshot.auto_update_enabled;
                let _ = crate::update::set_auto_update_enabled_at(&up_path, next);
                self.reload_now();
                true
            }
            UiAction::TriggerUpdate => {
                if self.updating_target.is_none()
                    && let Some(ref upg_ver) = self.snapshot.available_update
                {
                    let target = upg_ver.clone();
                    let up_path = crate::update::update_state_path_for(&self.policy);
                    let _ = crate::update::mutate_update_state_at(&up_path, |st| {
                        st.last_error = None;
                    });
                    self.last_update_mtime = file_mtime(&up_path);
                    if crate::update::spawn_ui_update_now() {
                        self.updating_target = Some(target);
                        return true;
                    }
                }
                false
            }
            UiAction::PromoteRecent(idx) => {
                if let Some(row) = self.snapshot.recent.get(idx).cloned()
                    && let Some(scope) = &row.scope
                {
                    let _ = promote_rule_to_allowlist(&self.policy, scope, &row.cwd);
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::DismissRecent(idx) => {
                if let Some(row) = self.snapshot.recent.get(idx).cloned()
                    && dismiss_recent_entry(&self.policy, &row.raw_argv, &row.cwd).unwrap_or(false)
                {
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::RemoveRule(idx) => {
                if let Some(rule) = self.snapshot.rules.get(idx).cloned() {
                    let _ = self.policy.remove_allowlist_rule(rule.kind, &rule.tokens);
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::RemoveRoot(idx) => {
                if let Some(root) = self.snapshot.roots.get(idx).cloned() {
                    let _ = self.policy.remove_allowed_root(&root.full_path);
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::RemoveEnv(idx) => {
                if let Some(env_row) = self.snapshot.env_rows.get(idx).cloned() {
                    let env_path = env_bridge_path_for(&self.policy);
                    if let Ok(mut bridge) = EnvBridge::load(&env_path)
                        && bridge.unset_var(&env_row.key, env_row.scope_prog.as_deref())
                    {
                        let _ = bridge.save(&env_path);
                        self.reload_now();
                        return true;
                    }
                }
                false
            }
            UiAction::AddRootDialog => {
                if let Some(dir) = picked_folder
                    && !dir.trim().is_empty()
                {
                    let _ = self.policy.add_allowed_root(dir.trim());
                    self.active_tab = DrawerTab::Workspace;
                    self.tab_explicitly_chosen = true;
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::RulesPrev => {
                if self.rules_page > 0 {
                    self.rules_page -= 1;
                    true
                } else {
                    false
                }
            }
            UiAction::RulesNext => {
                let max_page = total_pages(self.snapshot.rules.len(), RULES_PER_PAGE);
                if self.rules_page + 1 < max_page {
                    self.rules_page += 1;
                    true
                } else {
                    false
                }
            }
            UiAction::RootsPrev => {
                if self.roots_page > 0 {
                    self.roots_page -= 1;
                    true
                } else {
                    false
                }
            }
            UiAction::RootsNext => {
                let max_page = total_pages(self.snapshot.roots.len(), ROOTS_PER_PAGE);
                if self.roots_page + 1 < max_page {
                    self.roots_page += 1;
                    true
                } else {
                    false
                }
            }
        }
    }

    #[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
    pub fn view_model(&self) -> CompanionViewModel {
        let pending_n = self.snapshot.promotable_count();
        let collapsed_badge = if pending_n > 0 {
            format!("◆ Unbox · ⚡{}", pending_n)
        } else {
            "◆ Unbox".to_string()
        };
        let collapsed_pending_pill = (pending_n > 0).then(|| format!("⚡ {}", pending_n));
        let collapsed_update_pill = self
            .snapshot
            .available_update
            .as_ref()
            .map(|v| format!("v{} ↑", v));
        let collapsed_hover_tooltip = if let Some(ref v) = self.snapshot.available_update {
            format!("发现新版本 v{} — 点击展开一键更新", v)
        } else if pending_n > 0 {
            format!(
                "有 {} 条待提权命令可一键加入免确认 · 点击展开控制台",
                pending_n
            )
        } else {
            format!(
                "Unbox 运行中（已生效 {} 条白名单）· 点击展开控制台 · 拖拽可调整位置",
                self.snapshot.rules.len()
            )
        };

        let auto_on = self.snapshot.auto_update_enabled;
        let auto_update_tooltip = if auto_on {
            "自动更新已开启：每 12 小时检测到新版本后将自动校验 SHA-256 并完成更新"
        } else {
            "自动更新已关闭：默认仅每 12 小时检查并提醒（点击开启自动更新）"
        };

        let update_banner = self.snapshot.available_update.as_ref().map(|upg_ver| {
            let is_updating = self.updating_target.as_deref() == Some(upg_ver.as_str());
            UpdateBannerVm {
                message: if is_updating {
                    format!("正在核验 SHA-256 并热更新 v{}…", upg_ver)
                } else {
                    format!("新版本 v{} 已就绪 · SHA-256 校验安装", upg_ver)
                },
                button_title: if is_updating {
                    "更新中…"
                } else {
                    "立即更新"
                },
                is_updating,
            }
        });

        let drawer_recent: Vec<RecentDrawerItemVm> = self
            .snapshot
            .recent
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let (status, subtitle, tooltip) = match (&row.scope, &row.client_review_rule) {
                    (Some(scope), _) => {
                        let is_exact = matches!(scope, ScopeRule::Exact(_));
                        let kind_hint = if is_exact {
                            "精确参数匹配"
                        } else {
                            "前缀免确认"
                        };
                        (
                            RecentItemStatus::Promotable { is_exact },
                            format!(
                                "已手动允许 {} 次 ({}) · {}",
                                row.count,
                                kind_hint,
                                truncate_end(&row.short_cwd, 18)
                            ),
                            format!(
                                "工作目录：{}\n点击右侧按钮即可加入免确认白名单（点 × 可忽略）",
                                row.cwd
                            ),
                        )
                    }
                    (None, Some(matched_rule)) => (
                        RecentItemStatus::ClientReview,
                        format!(
                            "已匹配「{}」· 客户端复核 ({}x)",
                            truncate_end(matched_rule, 14),
                            row.count
                        ),
                        format!(
                            "本地白名单「{}」已生效，因含敏感词触发客户端复核（后续直通或 20 分钟后自动消退，也可点 × 移除）",
                            matched_rule
                        ),
                    ),
                    (None, None) => (
                        RecentItemStatus::DynamicOneTime,
                        format!(
                            "内联动态代码 ({}x) · {}",
                            row.count,
                            truncate_end(&row.short_cwd, 20)
                        ),
                        "裸解释器或 -c/-e 内联代码仅支持单次确认（20 分钟后自动消退，也可点 × 移除；保存为项目内 .sh/.py 文件即可入白名单）".to_string(),
                    ),
                };

                RecentDrawerItemVm {
                    index: i,
                    command: row.full_display.clone(),
                    subtitle,
                    tooltip,
                    status,
                }
            })
            .collect();

        let drawer_rules: Vec<RuleDrawerItemVm> = self
            .snapshot
            .rules
            .iter()
            .enumerate()
            .map(|(idx, rule)| RuleDrawerItemVm {
                index: idx,
                command: truncate_end(&rule.display(), 42),
                subtitle: match rule.kind {
                    RuleKind::Prefix => "前缀白名单 · 匹配参数免确认直通",
                    RuleKind::Exact => "精确白名单 · 仅完整匹配时免确认",
                },
                is_exact: rule.kind == RuleKind::Exact,
            })
            .collect();

        let mut drawer_workspace =
            Vec::with_capacity(self.snapshot.roots.len() + self.snapshot.env_rows.len());
        for (idx, root) in self.snapshot.roots.iter().enumerate() {
            drawer_workspace.push(WorkspaceDrawerItemVm {
                kind: WorkspaceItemKind::RootFolder,
                title: truncate_end(&root.short_display, 40),
                subtitle: "已授权工作区目录 · 宿主工具链读写就绪".to_string(),
                tooltip: root.full_path.clone(),
                remove_action: UiAction::RemoveRoot(idx),
            });
        }
        for (idx, env_row) in self.snapshot.env_rows.iter().enumerate() {
            let subtitle = match &env_row.scope_prog {
                Some(prog) => format!("作用域环境变量 · 仅对 '{}' 注入 (0600)", prog),
                None => "全局宿主环境变量 · 0600 权限安全注入".to_string(),
            };
            drawer_workspace.push(WorkspaceDrawerItemVm {
                kind: WorkspaceItemKind::EnvVariable,
                title: truncate_end(&format!("{} = {}", env_row.key, env_row.masked_value), 40),
                subtitle,
                tooltip: format!("环境变量 {}（值已掩码保护）", env_row.key),
                remove_action: UiAction::RemoveEnv(idx),
            });
        }

        let recent_rows = self
            .snapshot
            .recent
            .iter()
            .take(MAX_RECENT_WIN32_ROWS)
            .enumerate()
            .map(|(i, row)| RecentRowVm {
                index: i,
                label: format!("{}  ({}x)", row.display, row.count),
                tooltip: row.short_cwd.clone(),
                can_promote: row.scope.is_some(),
            })
            .collect();

        let r_pages = total_pages(self.snapshot.rules.len(), RULES_PER_PAGE);
        let r_start = (self.rules_page * RULES_PER_PAGE).min(self.snapshot.rules.len());
        let r_end = (r_start + RULES_PER_PAGE).min(self.snapshot.rules.len());
        let rules_heading = if r_pages > 1 {
            format!(
                "已生效命令白名单 ({}) · {}/{}",
                self.snapshot.rules.len(),
                self.rules_page + 1,
                r_pages
            )
        } else {
            format!("已生效命令白名单 ({})", self.snapshot.rules.len())
        };
        let rules_rows = self.snapshot.rules[r_start..r_end]
            .iter()
            .enumerate()
            .map(|(idx, item)| (r_start + idx, truncate_end(&item.display(), 34)))
            .collect();

        let w_pages = total_pages(self.snapshot.roots.len(), ROOTS_PER_PAGE);
        let w_start = (self.roots_page * ROOTS_PER_PAGE).min(self.snapshot.roots.len());
        let w_end = (w_start + ROOTS_PER_PAGE).min(self.snapshot.roots.len());
        let roots_heading = if w_pages > 1 {
            format!(
                "授权工作区目录 ({}) · {}/{}",
                self.snapshot.roots.len(),
                self.roots_page + 1,
                w_pages
            )
        } else {
            format!("授权工作区目录 ({})", self.snapshot.roots.len())
        };
        let roots_rows = self.snapshot.roots[w_start..w_end]
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                (
                    w_start + idx,
                    truncate_end(&item.short_display, 34),
                    item.full_path.clone(),
                )
            })
            .collect();

        let workspace_total = drawer_workspace.len();

        CompanionViewModel {
            mode: self.mode,
            active_tab: self.active_tab,
            collapsed_badge,
            collapsed_pending_pill,
            collapsed_update_pill,
            collapsed_hover_tooltip,
            active_cmd_label: self.snapshot.active_cmd.clone(),
            aqua_ready: self.snapshot.aqua_ready,
            version_text: concat!("v", env!("CARGO_PKG_VERSION")),
            header_title: format!("◆ Unbox v{}", env!("CARGO_PKG_VERSION")),
            auto_update_enabled: auto_on,
            auto_update_tooltip,
            update_banner,
            recent_total: self.snapshot.recent.len(),
            rules_total: self.snapshot.rules.len(),
            workspace_total,
            drawer_recent,
            drawer_rules,
            drawer_workspace,
            recent_heading: "最近手动执行 (点 + 加入免确认)",
            recent_empty: "暂无待提权记录 (官方卡片允许后自动记录)",
            recent_rows,
            rules_heading,
            rules_has_pager: r_pages > 1,
            rules_empty: "暂无白名单规则 (再次允许同一命令时可一键加入)",
            rules_rows,
            roots_heading,
            roots_has_pager: w_pages > 1,
            roots_empty: "暂无授权目录 (点右上 + 目录添加)",
            roots_rows,
        }
    }

    fn clamp_pages(&mut self) {
        let max_r = total_pages(self.snapshot.rules.len(), RULES_PER_PAGE);
        if self.rules_page >= max_r {
            self.rules_page = max_r.saturating_sub(1);
        }
        let max_w = total_pages(self.snapshot.roots.len(), ROOTS_PER_PAGE);
        if self.roots_page >= max_w {
            self.roots_page = max_w.saturating_sub(1);
        }
    }
}

fn default_smart_tab(snapshot: &CompanionSnapshot) -> DrawerTab {
    if snapshot.promotable_count() > 0 || !snapshot.recent.is_empty() {
        DrawerTab::Recent
    } else if !snapshot.rules.is_empty() {
        DrawerTab::Rules
    } else if !snapshot.roots.is_empty() || !snapshot.env_rows.is_empty() {
        DrawerTab::Workspace
    } else {
        DrawerTab::Recent
    }
}

fn total_pages(len: usize, per_page: usize) -> usize {
    if len == 0 { 1 } else { len.div_ceil(per_page) }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::record_manual_execution;
    use crate::paths::canonicalize_clean;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn companion_controller_and_view_model_promote_revoke_and_toggle_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = canonicalize_clean(&repo).unwrap();
        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: dir.path().join("allowlist.json"),
        };

        let mut ctrl = CompanionController::new(policy.clone());
        assert_eq!(ctrl.mode, PanelMode::Collapsed);

        let _ = record_manual_execution(&policy, &s(&["cargo", "clippy"]), &repo);
        let _ = record_manual_execution(&policy, &s(&["cargo", "clippy", "--all-targets"]), &repo);

        assert!(ctrl.poll_external_changes());
        assert_eq!(ctrl.snapshot.recent.len(), 1);
        assert_eq!(ctrl.snapshot.recent[0].count, 2);

        assert_eq!(
            ctrl.view_model().collapsed_pending_pill.as_deref(),
            Some("⚡ 1")
        );
        assert!(ctrl.handle_action(UiAction::Expand, None));
        let vm = ctrl.view_model();
        assert_eq!(vm.mode, PanelMode::Expanded);
        assert_eq!(vm.active_tab, DrawerTab::Recent);
        assert_eq!(vm.recent_rows.len(), 1);
        assert!(vm.recent_rows[0].can_promote);

        assert!(ctrl.handle_action(UiAction::PromoteRecent(0), None));
        assert!(ctrl.snapshot.recent.is_empty());
        assert!(ctrl.view_model().collapsed_pending_pill.is_none());
        assert_eq!(ctrl.snapshot.rules.len(), 1);
        assert_eq!(ctrl.snapshot.roots.len(), 1);
        assert_eq!(ctrl.active_tab, DrawerTab::Rules);

        // Client-reviewed command surfaces as ClientReview without lighting up collapsed_pending_pill,
        // and can be dismissed via `UiAction::DismissRecent(0)`!
        let _ =
            record_manual_execution(&policy, &s(&["cargo", "clippy", "--install-check"]), &repo);
        assert!(ctrl.poll_external_changes());
        let vm_rev = ctrl.view_model();
        assert!(vm_rev.collapsed_pending_pill.is_none());
        assert_eq!(vm_rev.drawer_recent.len(), 1);
        assert_eq!(
            vm_rev.drawer_recent[0].status,
            RecentItemStatus::ClientReview
        );
        assert!(ctrl.handle_action(UiAction::DismissRecent(0), None));
        assert!(ctrl.view_model().drawer_recent.is_empty());

        // EnvBridge entries appear in Workspace drawer and can be revoked
        let env_path = env_bridge_path_for(&policy);
        let mut bridge = EnvBridge::default();
        bridge
            .set_var("GH_TOKEN", "gho_1234567890abcdef", Some("gh"))
            .unwrap();
        bridge.save(&env_path).unwrap();
        assert!(ctrl.poll_external_changes());
        assert_eq!(ctrl.view_model().workspace_total, 2);
        assert!(ctrl.handle_action(UiAction::SwitchTab(DrawerTab::Workspace), None));
        assert_eq!(ctrl.active_tab, DrawerTab::Workspace);
        assert!(ctrl.handle_action(UiAction::RemoveEnv(0), None));
        assert_eq!(ctrl.view_model().workspace_total, 1);

        assert!(ctrl.handle_action(UiAction::RemoveRule(0), None));
        assert_eq!(ctrl.snapshot.rules.len(), 0);
        assert!(ctrl.handle_action(UiAction::Collapse, None));
        assert_eq!(ctrl.mode, PanelMode::Collapsed);

        let up_path = crate::update::update_state_path_for(&policy);
        crate::update::mutate_update_state_at(&up_path, |st| {
            st.latest_version = Some("99.0.0".to_string());
        })
        .unwrap();
        assert!(ctrl.poll_external_changes());
        assert_eq!(ctrl.snapshot.available_update.as_deref(), Some("99.0.0"));
        assert_eq!(
            ctrl.view_model().collapsed_update_pill.as_deref(),
            Some("v99.0.0 ↑")
        );
        assert!(ctrl.view_model().update_banner.is_some());

        assert!(ctrl.handle_action(UiAction::ToggleAutoUpdate, None));
        assert!(ctrl.snapshot.auto_update_enabled);
    }
}
