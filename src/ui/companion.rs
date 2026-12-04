//! Layer 3: Cross-platform Companion Capsule state (`ui.json`), domain snapshot,
//! pagination controller, and pre-formatted `CompanionViewModel`.
//!
//! All localized UI strings, pagination counters, tooltips, and row formatting live here
//! in one place so `ui/macos/companion.rs` and `ui/win32/companion.rs` only render controls.

use super::geometry::PanelMode;
use crate::fs_store::{read_json_or_default, update_json_locked};
use crate::history::{HistoryStore, history_path_for, promote_rule_to_allowlist};
use crate::paths::{config_dir, shorten_home_path, truncate_end};
use crate::policy::{CommandRule, PolicyConfig, PolicyDecision, ScopeRule};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Default inset from Gemini Desktop App's right window border (`20pt`).
pub const DEFAULT_RIGHT_INSET: i64 = 20;
/// Default offset above Gemini Desktop App's bottom window border (`116pt`, right above input bar).
pub const DEFAULT_BOTTOM_OFFSET: i64 = 116;

const MAX_RECENT_ROWS: usize = 3;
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
    pub display: String,
    pub cwd: String,
    pub short_cwd: String,
    pub count: u32,
    pub scope: Option<ScopeRule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootRow {
    pub full_path: String,
    pub short_display: String,
}

#[derive(Debug, Clone, Default)]
pub struct CompanionSnapshot {
    pub recent: Vec<RecentRow>,
    pub rules: Vec<CommandRule>,
    pub roots: Vec<RootRow>,
    pub auto_update_enabled: bool,
    pub available_update: Option<String>,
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

        let store = HistoryStore::load(&history_path_for(policy));
        let mut recent = Vec::new();
        for entry in &store.recent {
            let cwd_path = PathBuf::from(&entry.cwd);
            if cwd_path.is_dir()
                && matches!(
                    policy.evaluate_command(&entry.argv, &cwd_path),
                    Ok(PolicyDecision::FastPass(_))
                )
            {
                continue;
            }
            let raw_disp = match &entry.scope {
                Some(scope) => scope.display(&entry.cwd),
                None => entry.argv.join(" "),
            };
            recent.push(RecentRow {
                display: truncate_end(&raw_disp, 28),
                short_cwd: shorten_home_path(&entry.cwd),
                cwd: entry.cwd.clone(),
                count: entry.count,
                scope: entry.scope.clone(),
            });
            if recent.len() >= MAX_RECENT_ROWS {
                break;
            }
        }

        let up_state = crate::update::load_update_state_for(policy);
        let auto_update_enabled = crate::update::effective_auto_update_enabled(&up_state);
        let available_update = up_state
            .available_upgrade(env!("CARGO_PKG_VERSION"))
            .map(str::to_string);

        Self {
            recent,
            rules,
            roots,
            auto_update_enabled,
            available_update,
        }
    }
}

/// Pre-formatted view model consumed directly by OS renderers (`macos` & `win32`).
#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub struct CompanionViewModel {
    pub mode: PanelMode,
    pub collapsed_badge: String,
    pub collapsed_update_tooltip: Option<String>,
    pub header_title: String,
    pub auto_update_enabled: bool,
    pub auto_update_tooltip: &'static str,
    pub update_banner: Option<UpdateBannerVm>,
    pub recent_heading: &'static str,
    pub recent_empty: &'static str,
    pub recent_rows: Vec<RecentRowVm>,
    pub rules_heading: String,
    pub rules_has_pager: bool,
    pub rules_empty: &'static str,
    pub rules_rows: Vec<(usize, String)>,
    pub roots_heading: String,
    pub roots_has_pager: bool,
    pub roots_empty: &'static str,
    pub roots_rows: Vec<(usize, String, String)>,
}

#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub struct UpdateBannerVm {
    pub message: String,
    pub button_title: &'static str,
}

#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub struct RecentRowVm {
    pub index: usize,
    pub label: String,
    pub tooltip: String,
    pub can_promote: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub enum UiAction {
    Expand,
    Collapse,
    ToggleAutoUpdate,
    TriggerUpdate,
    PromoteRecent(usize),
    RemoveRule(usize),
    RemoveRoot(usize),
    AddRootDialog,
    RulesPrev,
    RulesNext,
    RootsPrev,
    RootsNext,
}

pub struct CompanionController {
    pub policy: PolicyConfig,
    pub mode: PanelMode,
    pub snapshot: CompanionSnapshot,
    pub updating_target: Option<String>,
    pub rules_page: usize,
    pub roots_page: usize,
    last_allowlist_mtime: Option<SystemTime>,
    last_history_mtime: Option<SystemTime>,
    last_update_mtime: Option<SystemTime>,
}

impl CompanionController {
    pub fn new(policy: PolicyConfig) -> Self {
        let hist_path = history_path_for(&policy);
        let up_path = crate::update::update_state_path_for(&policy);
        let allow_mtime = file_mtime(&policy.allowlist_path);
        let hist_mtime = file_mtime(&hist_path);
        let up_mtime = file_mtime(&up_path);
        let snapshot = CompanionSnapshot::capture(&policy);
        Self {
            policy,
            mode: PanelMode::Collapsed,
            snapshot,
            updating_target: None,
            rules_page: 0,
            roots_page: 0,
            last_allowlist_mtime: allow_mtime,
            last_history_mtime: hist_mtime,
            last_update_mtime: up_mtime,
        }
    }

    pub fn has_update(&self) -> bool {
        self.snapshot.available_update.is_some()
    }

    pub fn reload_now(&mut self) {
        let hist_path = history_path_for(&self.policy);
        let up_path = crate::update::update_state_path_for(&self.policy);
        self.last_allowlist_mtime = file_mtime(&self.policy.allowlist_path);
        self.last_history_mtime = file_mtime(&hist_path);
        self.last_update_mtime = file_mtime(&up_path);
        let up_st = crate::update::load_update_state_for(&self.policy);
        self.snapshot = CompanionSnapshot::capture(&self.policy);
        if self.snapshot.available_update.is_none() || up_st.last_error.is_some() {
            self.updating_target = None;
        }
        self.clamp_pages();
    }

    pub fn poll_external_changes(&mut self) -> bool {
        let hist_path = history_path_for(&self.policy);
        let up_path = crate::update::update_state_path_for(&self.policy);
        let cur_allow = file_mtime(&self.policy.allowlist_path);
        let cur_hist = file_mtime(&hist_path);
        let cur_up = file_mtime(&up_path);
        if cur_allow != self.last_allowlist_mtime
            || cur_hist != self.last_history_mtime
            || cur_up != self.last_update_mtime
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
                self.reload_now();
                self.mode = PanelMode::Expanded;
                true
            }
            UiAction::Collapse => {
                self.mode = PanelMode::Collapsed;
                true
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
            UiAction::AddRootDialog => {
                if let Some(dir) = picked_folder
                    && !dir.trim().is_empty()
                {
                    let _ = self.policy.add_allowed_root(dir.trim());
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
        let collapsed_badge = format!("◆ Unbox · {}", self.snapshot.rules.len());
        let collapsed_update_tooltip = self
            .snapshot
            .available_update
            .as_ref()
            .map(|v| format!("发现新版本 v{} — 点击展开一键更新", v));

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
                    format!("正在校验 SHA-256 更新 v{}…", upg_ver)
                } else {
                    format!("新版本 v{} 已就绪，可一键更新", upg_ver)
                },
                button_title: if is_updating {
                    "更新中…"
                } else {
                    "立即更新"
                },
            }
        });

        let recent_rows = self
            .snapshot
            .recent
            .iter()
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

        CompanionViewModel {
            mode: self.mode,
            collapsed_badge,
            collapsed_update_tooltip,
            header_title: format!("◆ Unbox v{}", env!("CARGO_PKG_VERSION")),
            auto_update_enabled: auto_on,
            auto_update_tooltip,
            update_banner,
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

        assert!(ctrl.handle_action(UiAction::Expand, None));
        let vm = ctrl.view_model();
        assert_eq!(vm.mode, PanelMode::Expanded);
        assert_eq!(vm.recent_rows.len(), 1);
        assert!(vm.recent_rows[0].can_promote);

        assert!(ctrl.handle_action(UiAction::PromoteRecent(0), None));
        assert!(ctrl.snapshot.recent.is_empty());
        assert_eq!(ctrl.snapshot.rules.len(), 1);
        assert_eq!(ctrl.snapshot.roots.len(), 1);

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
        assert!(ctrl.view_model().update_banner.is_some());

        assert!(ctrl.handle_action(UiAction::ToggleAutoUpdate, None));
        assert!(ctrl.snapshot.auto_update_enabled);
    }
}
