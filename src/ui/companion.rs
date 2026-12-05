//! Layer 3: Cross-platform Companion Capsule state (`ui.json`), domain snapshot,
//! segmented drawer / pagination controller, and pre-formatted `CompanionViewModel`.
//!
//! All localized UI strings (`UiLang::Zh` / `UiLang::En`), drawer counters, pagination slices,
//! tooltips, and row formatting live here in one place so `ui/macos/companion.rs` and
//! `ui/win32/companion.rs` only render controls.

use super::geometry::PanelMode;
use crate::env_bridge::{EnvBridge, env_bridge_path_for, mask_secret};
use crate::exec::{active_exec_path, current_active_command_label};
use crate::fs_store::{now_unix_secs, read_json_or_default, update_json_locked};
use crate::history::{
    HistoryStore, INFO_RECENT_TTL_SECS, active_pending_root_in, approve_pending_root,
    clear_root_state_after_authorize, dismiss_pending_root, dismiss_recent_entry, history_path_for,
    is_path_dismissed, promote_rule_to_allowlist,
};
use crate::i18n::{UiLang, parse_lang_tag, system_ui_lang};
use crate::paths::{config_dir, shorten_home_path, truncate_end};
use crate::policy::{
    CommandRule, PolicyConfig, PolicyDecision, RuleKind, ScopeRule, is_path_inside_roots,
};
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Optional UI language override (`"zh"` or `"en"`; `None` follows host OS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
}

impl Default for SavedUiState {
    fn default() -> Self {
        Self {
            right_inset: DEFAULT_RIGHT_INSET,
            bottom_offset: DEFAULT_BOTTOM_OFFSET,
            window_x: None,
            window_y: None,
            hidden: false,
            lang: None,
        }
    }
}

impl SavedUiState {
    pub fn normalized(mut self) -> Self {
        self.right_inset = self.right_inset.max(8);
        self.bottom_offset = self.bottom_offset.max(8);
        self.lang = self
            .lang
            .as_deref()
            .and_then(parse_lang_tag)
            .map(|l| l.code().to_string());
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
        *cur = cur.clone().normalized();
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
pub struct PendingRootRow {
    pub full_path: String,
    pub short_display: String,
    pub folder_name: String,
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
    pub pending_root: Option<PendingRootRow>,
    pub recent: Vec<RecentRow>,
    pub builtin_readonly_enabled: bool,
    pub disabled_builtins_count: usize,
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
        let (builtin_readonly_enabled, disabled_builtins) = policy.builtin_readonly_status();
        let disabled_builtins_count = disabled_builtins.len();
        let rules = policy.saved_rules();
        let effective_roots = policy.effective_roots();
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
        let pending_root = active_pending_root_in(&store, &effective_roots, now).map(|pr| {
            let short_display = shorten_home_path(&pr.root_path);
            let raw_name = Path::new(&pr.root_path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| short_display.clone());
            PendingRootRow {
                full_path: pr.root_path,
                short_display,
                folder_name: truncate_end(&raw_name, 16),
            }
        });
        let pending_root_slice: Vec<PathBuf> = pending_root
            .as_ref()
            .map(|r| PathBuf::from(&r.full_path))
            .into_iter()
            .collect();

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

            // Deduplicate `FolderOnly` entries already surfaced by `pending_root` or muted via `×`
            if effective_scope == Some(ScopeRule::FolderOnly)
                && ((!pending_root_slice.is_empty()
                    && is_path_inside_roots(&cwd_path, &pending_root_slice))
                    || is_path_dismissed(&cwd_path, &store.dismissed_roots, now))
            {
                continue;
            }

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
                display: truncate_end(&raw_disp, 32),
                full_display: truncate_end(&raw_disp, 64),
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
            pending_root,
            recent,
            builtin_readonly_enabled,
            disabled_builtins_count,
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
        config_dir().join("runner.sock").exists() || crate::exec::can_host_macos_gui()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Action/status state of each card in the `⚡ 待提权` / `⚡ Pending` drawer.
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

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct CollapsedRootPromptVm {
    pub folder_label: String,
    pub trust_btn: &'static str,
    pub trusted_done_btn: &'static str,
    pub dismiss_tooltip: &'static str,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct PendingRootCardVm {
    pub title: String,
    pub subtitle: &'static str,
    pub tooltip: String,
    pub trust_btn: &'static str,
    pub trusted_done_btn: &'static str,
    pub dismiss_tooltip: &'static str,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct BuiltinReadonlyCardVm {
    pub title: &'static str,
    pub subtitle: String,
    pub tooltip: &'static str,
    pub enabled: bool,
}

/// Pre-formatted view model consumed directly by OS renderers (`macos` & `win32`).
#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub struct CompanionViewModel {
    #[cfg_attr(not(test), allow(dead_code))]
    pub lang: UiLang,
    pub mode: PanelMode,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub active_tab: DrawerTab,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub collapsed_badge: String,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub collapsed_root_prompt: Option<CollapsedRootPromptVm>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub collapsed_pending_pill: Option<String>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub collapsed_update_pill: Option<String>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub collapsed_hover_tooltip: String,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub active_cmd_label: Option<String>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub aqua_ready: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub aqua_status_badge: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub version_text: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub win32_header_title: String,
    #[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
    pub auto_update_label: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub auto_update_enabled: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub auto_update_tooltip: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub collapse_tooltip: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub win32_collapse_btn: &'static str,
    pub update_banner: Option<UpdateBannerVm>,
    // Drawer tab titles, counts & full unpaginated item lists (macOS Dynamic Prism Island)
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub tab_recent_title: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub tab_rules_title: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub tab_workspace_title: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub recent_total: usize,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub rules_total: usize,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub workspace_total: usize,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub empty_recent_headline: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub empty_recent_subline: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub empty_rules_headline: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub empty_rules_subline: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub empty_workspace_headline: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub empty_workspace_subline: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub promote_exact_btn: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub promote_prefix_btn: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub promoted_done_btn: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub client_review_tag: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub dynamic_onetime_tag: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub dismiss_recent_tooltip: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub revoke_rule_tooltip: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub remove_item_tooltip: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub footer_hint: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub add_folder_btn: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub pending_root_card: Option<PendingRootCardVm>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub builtin_card: BuiltinReadonlyCardVm,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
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
    #[cfg_attr(not(windows), allow(dead_code))]
    pub win32_promote_btn: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub win32_onetime_label: &'static str,
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub recent_rows: Vec<RecentRowVm>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub rules_heading: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub win32_builtin_btn: &'static str,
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
    pub win32_add_folder_btn: &'static str,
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
    pub action: UiAction,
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
    ToggleBuiltinReadonly,
    TriggerUpdate,
    ApprovePendingRoot,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    DismissPendingRoot,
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
            UiAction::ToggleBuiltinReadonly => {
                let next = !self.snapshot.builtin_readonly_enabled;
                let _ = self.policy.set_builtin_readonly(next);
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
            UiAction::ApprovePendingRoot => {
                if approve_pending_root(&self.policy).ok().flatten().is_some() {
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::DismissPendingRoot => {
                if dismiss_pending_root(&self.policy).unwrap_or(false) {
                    self.reload_now();
                    return true;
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
                    if let Ok((_, canon)) = self.policy.add_allowed_root(dir.trim()) {
                        clear_root_state_after_authorize(&self.policy, Path::new(&canon));
                    }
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

    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub fn view_model(&self) -> CompanionViewModel {
        self.view_model_for_lang(system_ui_lang())
    }

    #[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
    pub fn view_model_for_lang(&self, lang: UiLang) -> CompanionViewModel {
        let pending_n = self.snapshot.promotable_count();
        let rules_n = self.snapshot.rules.len();
        let builtin_on = self.snapshot.builtin_readonly_enabled;
        let disabled_builtin_n = self.snapshot.disabled_builtins_count;
        let has_pending_root = self.snapshot.pending_root.is_some();

        let collapsed_badge = if has_pending_root {
            "◆ Unbox · 📁+".to_string()
        } else if pending_n > 0 {
            format!("◆ Unbox · ⚡{}", pending_n)
        } else {
            "◆ Unbox".to_string()
        };

        let trust_btn = lang.pick("+ 信任", "+ Trust");
        let trusted_done_btn = lang.pick("✓ 已信任", "✓ Trusted");
        let dismiss_root_tip = lang.pick(
            "暂不信任此目录（24 小时内不再主动弹出）",
            "Dismiss for now (muted for 24h)",
        );

        let collapsed_root_prompt =
            self.snapshot
                .pending_root
                .as_ref()
                .map(|pr| CollapsedRootPromptVm {
                    folder_label: pr.folder_name.clone(),
                    trust_btn,
                    trusted_done_btn,
                    dismiss_tooltip: dismiss_root_tip,
                });

        let pending_root_card = self.snapshot.pending_root.as_ref().map(|pr| {
            let tooltip = match lang {
                UiLang::Zh => format!(
                    "项目根目录：{}\n点击「+ 信任」加入授权工作区，已有白名单命令立即免确认生效",
                    pr.full_path
                ),
                UiLang::En => format!(
                    "Project root: {}\nClick '+ Trust' to authorize this folder and activate your allowlist",
                    pr.full_path
                ),
            };
            PendingRootCardVm {
                title: truncate_end(&pr.short_display, 44),
                subtitle: lang.pick(
                    "检测到新工作目录 · 授权后白名单即刻生效",
                    "New project folder · Trust to activate allowlist",
                ),
                tooltip,
                trust_btn,
                trusted_done_btn,
                dismiss_tooltip: dismiss_root_tip,
            }
        });

        let builtin_subtitle = if builtin_on {
            if disabled_builtin_n > 0 {
                match lang {
                    UiLang::Zh => {
                        format!("授权目录内默认放行 · 已单独屏蔽 {} 项", disabled_builtin_n)
                    }
                    UiLang::En => {
                        format!("Active in trusted folders · {} muted", disabled_builtin_n)
                    }
                }
            } else {
                lang.pick(
                    "授权目录内默认放行 · 危险参数与密钥文件自动拦截",
                    "Trusted folders · Guards flags & .env secrets",
                )
                .to_string()
            }
        } else {
            lang.pick(
                "已关闭 · 只读命令需手动确认或单独加白名单",
                "Disabled · Read-only commands require approval",
            )
            .to_string()
        };

        let builtin_card = BuiltinReadonlyCardVm {
            title: lang.pick(
                "内置只读安全层 (ls · tree · rg · git…)",
                "Built-in Read-Only (ls · tree · rg · git…)",
            ),
            subtitle: builtin_subtitle,
            tooltip: lang.pick(
                "涵盖 ls、tree、pwd、cat、head、tail、wc、rg、fd 及 git status/diff/log/show 等跨平台只读命令。\n仅在已信任工作区内生效，自动拦截危险参数（tree -o、rg --pre、fd -x）与 .env/.dev.vars 密钥文件。",
                "Covers cross-platform read-only commands (ls, tree, pwd, cat, head, tail, wc, rg, fd, git status/diff/log/show).\nActive only in trusted folders; blocks write/exec flags and .env/.dev.vars secret files.",
            ),
            enabled: builtin_on,
        };

        let collapsed_pending_pill = (pending_n > 0).then(|| format!("⚡ {}", pending_n));
        let collapsed_update_pill = self
            .snapshot
            .available_update
            .as_ref()
            .map(|v| format!("v{} ↑", v));
        let collapsed_hover_tooltip = if let Some(ref pr) = self.snapshot.pending_root {
            match lang {
                UiLang::Zh => format!(
                    "检测到新工作目录：{}\n点「+ 信任」一键授权，点 × 暂不提示，或点左侧展开控制台",
                    pr.short_display
                ),
                UiLang::En => format!(
                    "New working directory: {}\nClick '+ Trust' to authorize, × to mute 24h, or click left to expand",
                    pr.short_display
                ),
            }
        } else if let Some(ref v) = self.snapshot.available_update {
            match lang {
                UiLang::Zh => format!("发现新版本 v{} · 点击展开一键更新", v),
                UiLang::En => format!("Update v{} available · Click to expand & install", v),
            }
        } else if pending_n > 0 {
            match lang {
                UiLang::Zh => format!(
                    "有 {} 条待提权命令可一键加入免确认 · 点击展开控制台",
                    pending_n
                ),
                UiLang::En => {
                    if pending_n == 1 {
                        "1 command ready to allowlist · Click to expand".to_string()
                    } else {
                        format!(
                            "{} commands ready to allowlist · Click to expand",
                            pending_n
                        )
                    }
                }
            }
        } else {
            match lang {
                UiLang::Zh => format!(
                    "Unbox 运行中（已生效 {} 条白名单）· 点击展开控制台 · 拖拽可调整位置",
                    rules_n
                ),
                UiLang::En => {
                    if rules_n == 1 {
                        "Unbox active (1 allowlist rule) · Click to expand · Drag to move"
                            .to_string()
                    } else {
                        format!(
                            "Unbox active ({} allowlist rules) · Click to expand · Drag to move",
                            rules_n
                        )
                    }
                }
            }
        };

        let auto_on = self.snapshot.auto_update_enabled;
        let auto_update_tooltip = if auto_on {
            lang.pick(
                "自动更新已开启 · 每 12 小时检测到新版本后将自动校验 SHA-256 并完成更新",
                "Auto-Update ON · Checks every 12h and installs SHA-256 verified updates automatically",
            )
        } else {
            lang.pick(
                "自动更新已关闭 · 默认仅每 12 小时检查并提醒（点击开启）",
                "Auto-Update OFF · Checks every 12h and notifies you of new releases (click to enable)",
            )
        };

        let update_banner = self.snapshot.available_update.as_ref().map(|upg_ver| {
            let is_updating = self.updating_target.as_deref() == Some(upg_ver.as_str());
            UpdateBannerVm {
                message: if is_updating {
                    match lang {
                        UiLang::Zh => format!("正在核验 SHA-256 并热更新 v{}…", upg_ver),
                        UiLang::En => format!("Verifying SHA-256 & updating to v{}…", upg_ver),
                    }
                } else {
                    match lang {
                        UiLang::Zh => format!("新版本 v{} 已就绪 · SHA-256 校验安装", upg_ver),
                        UiLang::En => format!("Update v{} ready · SHA-256 verified", upg_ver),
                    }
                },
                button_title: if is_updating {
                    lang.pick("更新中…", "Updating…")
                } else {
                    lang.pick("立即更新", "Update")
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
                        let (subtitle, tooltip) = match lang {
                            UiLang::Zh => {
                                let kind_hint = if is_exact {
                                    "精确参数匹配"
                                } else {
                                    "前缀免确认"
                                };
                                (
                                    format!(
                                        "已手动允许 {} 次 ({}) · {}",
                                        row.count,
                                        kind_hint,
                                        truncate_end(&row.short_cwd, 36)
                                    ),
                                    format!(
                                        "工作目录：{}\n点击右侧按钮即可加入免确认白名单（点 × 可忽略）",
                                        row.cwd
                                    ),
                                )
                            }
                            UiLang::En => {
                                let (kind_hint, btn_name) = if is_exact {
                                    ("exact match", "+ Exact")
                                } else {
                                    ("prefix rule", "+ Allow")
                                };
                                (
                                    format!(
                                        "Approved {}x ({}) · {}",
                                        row.count,
                                        kind_hint,
                                        truncate_end(&row.short_cwd, 36)
                                    ),
                                    format!(
                                        "Working directory: {}\nClick '{}' to add to allowlist, or × to dismiss",
                                        row.cwd, btn_name
                                    ),
                                )
                            }
                        };
                        (RecentItemStatus::Promotable { is_exact }, subtitle, tooltip)
                    }
                    (None, Some(matched_rule)) => {
                        let (subtitle, tooltip) = match lang {
                            UiLang::Zh => (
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
                            UiLang::En => (
                                format!(
                                    "Matched '{}' · Client check ({}x)",
                                    truncate_end(matched_rule, 14),
                                    row.count
                                ),
                                format!(
                                    "Local allowlist rule '{}' is active; prompted by client policy check (auto-clears on next unprompted run or after 20m, or click × to dismiss)",
                                    matched_rule
                                ),
                            ),
                        };
                        (RecentItemStatus::ClientReview, subtitle, tooltip)
                    }
                    (None, None) => {
                        let (subtitle, tooltip) = match lang {
                            UiLang::Zh => (
                                format!(
                                    "单次审批命令 ({}x) · {}",
                                    row.count,
                                    truncate_end(&row.short_cwd, 36)
                                ),
                                "裸解释器、-c/-e 内联代码及环境包装器仅支持单次确认（20 分钟后自动消退，也可点 × 移除；保存为项目脚本即可入白名单）".to_string(),
                            ),
                            UiLang::En => (
                                format!(
                                    "Per-run approval only ({}x) · {}",
                                    row.count,
                                    truncate_end(&row.short_cwd, 36)
                                ),
                                "Shells, inline -c/-e code, and wrappers require per-run approval (auto-clears after 20m, or click × to dismiss; save as a repo script to allowlist)".to_string(),
                            ),
                        };
                        (RecentItemStatus::DynamicOneTime, subtitle, tooltip)
                    }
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
                command: truncate_end(&rule.display(), 64),
                subtitle: match rule.kind {
                    RuleKind::Prefix | RuleKind::Builtin => lang.pick(
                        "前缀白名单 · 匹配参数免确认直通",
                        "Prefix rule · Runs without prompts for any args",
                    ),
                    RuleKind::Exact => lang.pick(
                        "精确白名单 · 仅完整匹配时免确认",
                        "Exact rule · Runs without prompts on exact match",
                    ),
                },
                is_exact: rule.kind == RuleKind::Exact,
            })
            .collect();

        let mut drawer_workspace =
            Vec::with_capacity(self.snapshot.roots.len() + self.snapshot.env_rows.len());
        for (idx, root) in self.snapshot.roots.iter().enumerate() {
            drawer_workspace.push(WorkspaceDrawerItemVm {
                kind: WorkspaceItemKind::RootFolder,
                title: truncate_end(&root.short_display, 64),
                subtitle: lang
                    .pick(
                        "已授权工作区目录 · 宿主工具链读写就绪",
                        "Authorized workspace · Host toolchain ready",
                    )
                    .to_string(),
                tooltip: root.full_path.clone(),
                remove_action: UiAction::RemoveRoot(idx),
            });
        }
        for (idx, env_row) in self.snapshot.env_rows.iter().enumerate() {
            let subtitle = match &env_row.scope_prog {
                Some(prog) => match lang {
                    UiLang::Zh => format!("作用域环境变量 · 仅对 '{}' 注入 (0600)", prog),
                    UiLang::En => format!("Scoped env var · Injected only for '{}' (0600)", prog),
                },
                None => lang
                    .pick(
                        "全局宿主环境变量 · 0600 权限安全注入",
                        "Global host env var · Securely injected (0600)",
                    )
                    .to_string(),
            };
            let tooltip = match lang {
                UiLang::Zh => format!("环境变量 {}（值已掩码保护）", env_row.key),
                UiLang::En => format!("Environment variable {} (value masked)", env_row.key),
            };
            drawer_workspace.push(WorkspaceDrawerItemVm {
                kind: WorkspaceItemKind::EnvVariable,
                title: truncate_end(&format!("{} = {}", env_row.key, env_row.masked_value), 64),
                subtitle,
                tooltip,
                remove_action: UiAction::RemoveEnv(idx),
            });
        }

        let mut recent_rows = Vec::with_capacity(MAX_RECENT_WIN32_ROWS);
        if let Some(ref pr) = self.snapshot.pending_root {
            recent_rows.push(RecentRowVm {
                index: 0,
                label: format!("📁 {}", truncate_end(&pr.short_display, 30)),
                tooltip: pr.full_path.clone(),
                can_promote: true,
                action: UiAction::ApprovePendingRoot,
            });
        }
        for (cmd_idx, row) in self.snapshot.recent.iter().enumerate() {
            if recent_rows.len() >= MAX_RECENT_WIN32_ROWS {
                break;
            }
            let pos_idx = recent_rows.len();
            recent_rows.push(RecentRowVm {
                index: pos_idx,
                label: format!("{}  ({}x)", row.display, row.count),
                tooltip: row.short_cwd.clone(),
                can_promote: row.scope.is_some(),
                action: UiAction::PromoteRecent(cmd_idx),
            });
        }

        let r_pages = total_pages(rules_n, RULES_PER_PAGE);
        let r_start = (self.rules_page * RULES_PER_PAGE).min(rules_n);
        let r_end = (r_start + RULES_PER_PAGE).min(rules_n);
        let rules_heading = if r_pages > 1 {
            match lang {
                UiLang::Zh => format!(
                    "命令白名单 ({}) · {}/{}",
                    rules_n,
                    self.rules_page + 1,
                    r_pages
                ),
                UiLang::En => format!(
                    "Allowlist Rules ({}) · {}/{}",
                    rules_n,
                    self.rules_page + 1,
                    r_pages
                ),
            }
        } else {
            match lang {
                UiLang::Zh => format!("命令白名单 ({})", rules_n),
                UiLang::En => format!("Allowlist Rules ({})", rules_n),
            }
        };
        let win32_builtin_btn = if builtin_on {
            lang.pick("内置只读: 开", "Read-Only: ON")
        } else {
            lang.pick("内置只读: 关", "Read-Only: OFF")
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
            match lang {
                UiLang::Zh => format!(
                    "授权工作区目录 ({}) · {}/{}",
                    self.snapshot.roots.len(),
                    self.roots_page + 1,
                    w_pages
                ),
                UiLang::En => format!(
                    "Authorized Folders ({}) · {}/{}",
                    self.snapshot.roots.len(),
                    self.roots_page + 1,
                    w_pages
                ),
            }
        } else {
            match lang {
                UiLang::Zh => format!("授权工作区目录 ({})", self.snapshot.roots.len()),
                UiLang::En => format!("Authorized Folders ({})", self.snapshot.roots.len()),
            }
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

        let recent_total = self.snapshot.recent.len() + usize::from(has_pending_root);
        let rules_total = rules_n + usize::from(builtin_on);
        let workspace_total = drawer_workspace.len();
        let header_title = format!("◆ Unbox v{}", env!("CARGO_PKG_VERSION"));
        let win32_header_title = match lang {
            UiLang::Zh => format!("{} (拖动)", header_title),
            UiLang::En => format!("{} (Drag)", header_title),
        };
        let aqua_status_badge = if self.snapshot.aqua_ready {
            lang.pick("● Aqua 在线", "● Aqua Live")
        } else {
            lang.pick("● 独立会话", "● Isolated")
        };

        CompanionViewModel {
            lang,
            mode: self.mode,
            active_tab: self.active_tab,
            collapsed_badge,
            collapsed_root_prompt,
            collapsed_pending_pill,
            collapsed_update_pill,
            collapsed_hover_tooltip,
            active_cmd_label: self.snapshot.active_cmd.clone(),
            aqua_ready: self.snapshot.aqua_ready,
            aqua_status_badge,
            version_text: concat!("v", env!("CARGO_PKG_VERSION")),
            win32_header_title,
            auto_update_label: lang.pick("自动更新", "Auto-Update"),
            auto_update_enabled: auto_on,
            auto_update_tooltip,
            collapse_tooltip: lang.pick("收起为灵动胶囊", "Collapse to capsule"),
            win32_collapse_btn: lang.pick("收起 -", "Hide -"),
            update_banner,
            tab_recent_title: lang.pick("⚡ 待提权", "⚡ Pending"),
            tab_rules_title: lang.pick("🛡 白名单", "🛡 Allowlist"),
            tab_workspace_title: lang.pick("📁 目录环境", "📁 Workspace"),
            recent_total,
            rules_total,
            workspace_total,
            empty_recent_headline: lang.pick("暂无待提权的命令", "No Pending Commands"),
            empty_recent_subline: lang.pick(
                "首次通过官方确认卡片允许后会自动记录在此，支持一键免确认",
                "Commands approved once appear here for 1-click allowlisting",
            ),
            empty_rules_headline: lang.pick("尚未配置免确认白名单", "No Allowlist Rules Yet"),
            empty_rules_subline: lang.pick(
                "在「待提权」抽屉点击 + 免确认，或通过 CLI allow 添加规则",
                "Promote commands in Pending, or run 'gemini-unbox allow'",
            ),
            empty_workspace_headline: lang
                .pick("尚未添加授权工作区目录", "No Authorized Folders Yet"),
            empty_workspace_subline: lang.pick(
                "点击右下角「+ 授权目录」选择项目目录，即刻解锁宿主机工具链",
                "Click + Add Folder below to authorize a project directory",
            ),
            promote_exact_btn: lang.pick("+ 精确放行", "+ Exact"),
            promote_prefix_btn: lang.pick("+ 免确认", "+ Allow"),
            promoted_done_btn: lang.pick("✓ 已加入", "✓ Added"),
            client_review_tag: lang.pick("客户端复核", "Client Check"),
            dynamic_onetime_tag: lang.pick("仅单次确认", "One-time"),
            dismiss_recent_tooltip: lang.pick("忽略并移除此记录", "Dismiss this entry"),
            revoke_rule_tooltip: lang.pick("撤销此白名单规则", "Revoke this allowlist rule"),
            remove_item_tooltip: lang.pick("移除此项", "Remove this item"),
            footer_hint: lang.pick(
                "拖拽顶部自由停靠 · 窗口遮挡自动避让",
                "Drag header to dock · Auto-hides when occluded",
            ),
            add_folder_btn: lang.pick("+ 授权目录", "+ Add Folder"),
            pending_root_card,
            builtin_card,
            drawer_recent,
            drawer_rules,
            drawer_workspace,
            recent_heading: lang.pick(
                "最近手动执行 (点 + 加入免确认)",
                "Recent Approved Runs (Click + to Allowlist)",
            ),
            recent_empty: lang.pick(
                "暂无待提权记录 (官方卡片允许后自动记录)",
                "No pending runs (recorded after native Allow)",
            ),
            win32_promote_btn: lang.pick("+ 允许", "+ Allow"),
            win32_onetime_label: lang.pick("单次命令", "One-time"),
            recent_rows,
            rules_heading,
            win32_builtin_btn,
            rules_has_pager: r_pages > 1,
            rules_empty: lang.pick(
                "暂无自定义规则 (内置只读安全层可在上方一键开关)",
                "No custom rules yet (toggle Built-in Read-Only above)",
            ),
            rules_rows,
            roots_heading,
            roots_has_pager: w_pages > 1,
            roots_empty: lang.pick(
                "暂无授权目录 (点右上 + 目录添加)",
                "No authorized folders (click + Folder to add)",
            ),
            win32_add_folder_btn: lang.pick("+ 目录", "+ Folder"),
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
    if snapshot.pending_root.is_some()
        || snapshot.promotable_count() > 0
        || !snapshot.recent.is_empty()
    {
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
    use crate::history::{note_untrusted_workspace, record_manual_execution};
    use crate::paths::canonicalize_clean;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn companion_controller_and_view_model_promote_revoke_and_localize_cleanly() {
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
        assert!(ctrl.snapshot.builtin_readonly_enabled);

        let _ = record_manual_execution(&policy, &s(&["cargo", "clippy"]), &repo);
        let _ = record_manual_execution(&policy, &s(&["cargo", "clippy", "--all-targets"]), &repo);

        assert!(ctrl.poll_external_changes());
        assert!(ctrl.snapshot.pending_root.is_some());
        assert_eq!(ctrl.snapshot.recent.len(), 1);
        assert_eq!(ctrl.snapshot.recent[0].count, 2);

        // Verify both Chinese and English view models render complete localized copy + root prompt
        let vm_zh = ctrl.view_model_for_lang(UiLang::Zh);
        assert_eq!(vm_zh.lang, UiLang::Zh);
        assert!(vm_zh.collapsed_root_prompt.is_some());
        assert!(vm_zh.pending_root_card.is_some());
        assert!(vm_zh.builtin_card.enabled);
        assert_eq!(vm_zh.collapsed_pending_pill.as_deref(), Some("⚡ 1"));
        assert_eq!(vm_zh.auto_update_label, "自动更新");
        assert_eq!(vm_zh.tab_recent_title, "⚡ 待提权");
        assert_eq!(vm_zh.promote_prefix_btn, "+ 免确认");
        assert!(vm_zh.drawer_recent[0].subtitle.contains("已手动允许 2 次"));

        let vm_en = ctrl.view_model_for_lang(UiLang::En);
        assert_eq!(vm_en.lang, UiLang::En);
        assert_eq!(
            vm_en.collapsed_root_prompt.as_ref().unwrap().trust_btn,
            "+ Trust"
        );
        assert_eq!(vm_en.collapsed_pending_pill.as_deref(), Some("⚡ 1"));
        assert_eq!(vm_en.auto_update_label, "Auto-Update");
        assert_eq!(vm_en.tab_recent_title, "⚡ Pending");
        assert_eq!(vm_en.tab_rules_title, "🛡 Allowlist");
        assert_eq!(vm_en.tab_workspace_title, "📁 Workspace");
        assert_eq!(vm_en.promote_prefix_btn, "+ Allow");
        assert!(vm_en.drawer_recent[0].subtitle.contains("Approved 2x"));
        assert!(vm_en.drawer_recent[0].tooltip.contains("Click '+ Allow'"));
        assert!(
            vm_en
                .collapsed_hover_tooltip
                .contains("New working directory")
        );

        assert!(ctrl.handle_action(UiAction::Expand, None));
        let vm = ctrl.view_model();
        assert_eq!(vm.mode, PanelMode::Expanded);
        assert_eq!(vm.active_tab, DrawerTab::Recent);
        assert_eq!(vm.recent_rows.len(), 2);
        assert_eq!(vm.recent_rows[0].action, UiAction::ApprovePendingRoot);
        assert!(vm.recent_rows[1].can_promote);

        assert!(ctrl.handle_action(UiAction::PromoteRecent(0), None));
        assert!(ctrl.snapshot.pending_root.is_none());
        assert!(ctrl.snapshot.recent.is_empty());
        assert!(ctrl.view_model().collapsed_pending_pill.is_none());
        assert_eq!(ctrl.snapshot.rules.len(), 1);
        assert_eq!(ctrl.snapshot.roots.len(), 1);
        assert_eq!(ctrl.active_tab, DrawerTab::Rules);
        assert_eq!(ctrl.view_model().rules_total, 2); // 1 custom rule + active built-in layer
        assert!(
            ctrl.view_model_for_lang(UiLang::En)
                .collapsed_hover_tooltip
                .contains("(1 allowlist rule)")
        );
        assert_eq!(
            ctrl.view_model_for_lang(UiLang::En).drawer_rules[0].subtitle,
            "Prefix rule · Runs without prompts for any args"
        );

        // Toggle Built-in Read-Only OFF and back ON via UiAction::ToggleBuiltinReadonly
        assert!(ctrl.handle_action(UiAction::ToggleBuiltinReadonly, None));
        assert!(!ctrl.snapshot.builtin_readonly_enabled);
        assert_eq!(ctrl.view_model().rules_total, 1);
        assert!(ctrl.handle_action(UiAction::ToggleBuiltinReadonly, None));
        assert!(ctrl.snapshot.builtin_readonly_enabled);
        assert_eq!(ctrl.view_model().rules_total, 2);

        // Verify 1-click DismissPendingRoot (`×`) and ApprovePendingRoot (`+ 信任`) on new repos
        let repo_new1 = dir.path().join("token-helper");
        let repo_new2 = dir.path().join("bay-next");
        fs::create_dir_all(repo_new1.join("packages/api")).unwrap();
        fs::create_dir_all(repo_new1.join(".git")).unwrap();
        fs::create_dir_all(&repo_new2).unwrap();
        let sub_new1 = canonicalize_clean(&repo_new1.join("packages/api")).unwrap();
        let repo_new2 = canonicalize_clean(&repo_new2).unwrap();

        assert!(note_untrusted_workspace(&policy, &sub_new1).is_some());
        assert!(ctrl.poll_external_changes());
        assert_eq!(
            ctrl.snapshot
                .pending_root
                .as_ref()
                .map(|r| r.folder_name.as_str()),
            Some("token-helper")
        );
        assert!(ctrl.handle_action(UiAction::DismissPendingRoot, None));
        assert!(ctrl.snapshot.pending_root.is_none());

        assert!(note_untrusted_workspace(&policy, &repo_new2).is_some());
        assert!(ctrl.poll_external_changes());
        assert_eq!(
            ctrl.snapshot
                .pending_root
                .as_ref()
                .map(|r| r.folder_name.as_str()),
            Some("bay-next")
        );
        assert!(ctrl.handle_action(UiAction::ApprovePendingRoot, None));
        assert!(ctrl.snapshot.pending_root.is_none());
        assert_eq!(ctrl.snapshot.roots.len(), 2);

        // Client-reviewed command surfaces as ClientReview without lighting up collapsed_pending_pill,
        // and can be dismissed via `UiAction::DismissRecent(0)`!
        let _ =
            record_manual_execution(&policy, &s(&["cargo", "clippy", "--install-check"]), &repo);
        assert!(ctrl.poll_external_changes());
        let vm_rev_en = ctrl.view_model_for_lang(UiLang::En);
        assert!(vm_rev_en.collapsed_pending_pill.is_none());
        assert_eq!(vm_rev_en.drawer_recent.len(), 1);
        assert_eq!(
            vm_rev_en.drawer_recent[0].status,
            RecentItemStatus::ClientReview
        );
        assert!(vm_rev_en.drawer_recent[0].subtitle.contains("Client check"));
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
        assert_eq!(ctrl.view_model().workspace_total, 3);
        assert!(
            ctrl.view_model_for_lang(UiLang::En).drawer_workspace[2]
                .subtitle
                .contains("Scoped env var")
        );
        assert!(ctrl.handle_action(UiAction::SwitchTab(DrawerTab::Workspace), None));
        assert_eq!(ctrl.active_tab, DrawerTab::Workspace);
        assert!(ctrl.handle_action(UiAction::RemoveEnv(0), None));
        assert_eq!(ctrl.view_model().workspace_total, 2);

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
        assert_eq!(
            ctrl.view_model_for_lang(UiLang::En)
                .update_banner
                .unwrap()
                .button_title,
            "Update"
        );

        assert!(ctrl.handle_action(UiAction::ToggleAutoUpdate, None));
        assert!(ctrl.snapshot.auto_update_enabled);
    }
}
