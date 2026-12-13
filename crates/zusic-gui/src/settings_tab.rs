//! Settings tab for output directory, concurrency, proxies, TLS, and per-source overrides.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use egui::{vec2, CornerRadius, RichText, Sense, Stroke};
use zusic_app::{PreviewCacheStats, ZusicAppService};
use zusic_core::{
    AccentColor, AppConfig, CookieInput, ProxyConfig, QualityPreference, SourceOverrideConfig,
    ThemeMode,
};

use crate::icons::{paint_icon, Icon};
use crate::theme::{
    accent_color_zh, accent_swatch_color, active_theme, glass_card_frame, glass_toolbar_frame,
    quality_preference_zh, section_card_frame, source_display_name_zh, theme_mode_zh,
};

pub const GLOBAL_OVERRIDE_KEY: &str = "Global";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationKind {
    None,
    Muted,
    Success,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTabAction {
    None,
    OpenCookieHelp,
    OpenEnvDialog,
    ConfigSaved,
}

pub fn cookies_to_text(cookies: &CookieInput) -> String {
    match cookies {
        CookieInput::Raw(s) => s.trim().to_string(),
        CookieInput::Map(m) => m
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; "),
    }
}

pub fn parse_cookie_input_text(text: &str) -> Result<CookieInput, String> {
    let cleaned = text.trim();
    if cleaned.is_empty() {
        return Ok(CookieInput::Map(BTreeMap::new()));
    }
    if cleaned.starts_with('{') {
        let val: serde_json::Value =
            serde_json::from_str(cleaned).map_err(|e| format!("Cookie JSON 格式无效：{e}"))?;
        let obj = val
            .as_object()
            .ok_or_else(|| "Cookie JSON 必须为 JSON 对象。".to_string())?;
        let mut map = BTreeMap::new();
        for (k, v) in obj {
            let s = match v {
                serde_json::Value::Null => String::new(),
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            map.insert(k.clone(), s);
        }
        return Ok(CookieInput::Map(map));
    }
    Ok(CookieInput::Raw(cleaned.to_string()))
}

pub fn parse_headers_json(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(BTreeMap::new());
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| e.to_string())?;
    let obj = val.as_object().ok_or_else(|| {
        "自定义请求头必须是 JSON 对象（例如 {\"Referer\": \"...\"}）。".to_string()
    })?;
    let mut map = BTreeMap::new();
    for (k, v) in obj {
        let s = match v {
            serde_json::Value::Null => String::new(),
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        map.insert(k.clone(), s);
    }
    Ok(map)
}

fn parse_optional_positive_usize(raw: &str, label: &str) -> Result<Option<usize>, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let val: usize = text
        .parse()
        .map_err(|_| format!("{label} 必须是正整数。"))?;
    if val == 0 {
        return Err(format!("{label} 必须是正整数。"));
    }
    Ok(Some(val))
}

pub struct SettingsTab {
    pub working_config: AppConfig,
    pub available_sources: Vec<String>,
    pub current_override_key: String,

    // General & Output
    pub work_dir: String,
    pub quality_preference: QualityPreference,
    pub preview_quality: QualityPreference,
    pub theme_mode: ThemeMode,
    pub accent_color: AccentColor,
    pub organize_by_source_and_query: bool,
    pub search_size_per_source: usize,
    pub default_threads: usize,
    pub max_retries: usize,
    pub source_search_timeout_s: f64,
    pub strict_limit_search_size_per_page: bool,
    pub auto_supplement_tags: bool,
    pub overwrite_tags: bool,
    pub auto_check_env_on_startup: bool,
    pub auto_install_missing_deps: bool,

    // Network, Proxy & TLS
    pub http_proxy: String,
    pub https_proxy: String,
    pub verify_tls: bool,
    pub random_update_ua: bool,
    pub maintain_session: bool,

    // Desktop resident player, media controls & preview cache (v0.7.0)
    pub close_to_tray: bool,
    pub enable_global_hotkeys: bool,
    pub enable_smtc: bool,
    pub preview_cache_max_mb: u64,
    pub auto_switch_source_on_fail: bool,
    pub auto_skip_on_play_error: bool,
    pub preview_cache_stats: PreviewCacheStats,

    // Request Overrides editor
    pub ov_enabled: bool,
    pub ov_search_size: String,
    pub ov_threads: String,
    pub ov_http_proxy: String,
    pub ov_https_proxy: String,
    pub ov_shared_cookies: String,
    pub ov_search_cookies: String,
    pub ov_parse_cookies: String,
    pub ov_download_cookies: String,
    pub ov_headers_json: String,

    // Inline validation banner
    pub validation_message: String,
    pub validation_kind: ValidationKind,

    // Non-blocking native folder picker state
    folder_picker_rx: Option<std::sync::mpsc::Receiver<Option<PathBuf>>>,
}

impl SettingsTab {
    pub fn new(service: &ZusicAppService) -> Self {
        let cfg = service.config();
        let sources = service.available_source_ids();
        let mut tab = Self {
            working_config: cfg.clone(),
            available_sources: sources,
            current_override_key: GLOBAL_OVERRIDE_KEY.to_string(),
            work_dir: String::new(),
            quality_preference: QualityPreference::default(),
            preview_quality: QualityPreference::Standard,
            theme_mode: ThemeMode::default(),
            accent_color: AccentColor::default(),
            organize_by_source_and_query: true,
            search_size_per_source: 5,
            default_threads: 5,
            max_retries: 3,
            source_search_timeout_s: 15.0,
            strict_limit_search_size_per_page: true,
            auto_supplement_tags: true,
            overwrite_tags: false,
            auto_check_env_on_startup: true,
            auto_install_missing_deps: true,
            http_proxy: String::new(),
            https_proxy: String::new(),
            verify_tls: true,
            random_update_ua: false,
            maintain_session: false,
            close_to_tray: true,
            enable_global_hotkeys: true,
            enable_smtc: true,
            preview_cache_max_mb: 512,
            auto_switch_source_on_fail: true,
            auto_skip_on_play_error: true,
            preview_cache_stats: service.preview_cache_stats(),
            ov_enabled: true,
            ov_search_size: String::new(),
            ov_threads: String::new(),
            ov_http_proxy: String::new(),
            ov_https_proxy: String::new(),
            ov_shared_cookies: String::new(),
            ov_search_cookies: String::new(),
            ov_parse_cookies: String::new(),
            ov_download_cookies: String::new(),
            ov_headers_json: "{}".to_string(),
            validation_message: String::new(),
            validation_kind: ValidationKind::None,
            folder_picker_rx: None,
        };
        tab.load_from_config(&cfg);
        tab
    }

    pub fn is_folder_picker_open(&self) -> bool {
        self.folder_picker_rx.is_some()
    }

    pub fn poll_folder_picker(&mut self) -> bool {
        let Some(ref rx) = self.folder_picker_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(Some(chosen)) => {
                self.work_dir = chosen.to_string_lossy().into_owned();
                self.folder_picker_rx = None;
                true
            }
            Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.folder_picker_rx = None;
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
        }
    }

    #[cfg(test)]
    pub fn attach_folder_picker_receiver_for_test(
        &mut self,
        rx: std::sync::mpsc::Receiver<Option<PathBuf>>,
    ) {
        self.folder_picker_rx = Some(rx);
    }

    pub fn override_choices(&self) -> Vec<String> {
        let mut choices = Vec::with_capacity(1 + self.available_sources.len());
        choices.push(GLOBAL_OVERRIDE_KEY.to_string());
        choices.extend(self.available_sources.iter().cloned());
        choices
    }

    pub fn refresh_sources(&mut self, service: &ZusicAppService) {
        self.available_sources = service.available_source_ids();
    }

    pub fn refresh_preview_cache_stats(&mut self, service: &ZusicAppService) {
        self.preview_cache_stats = service.preview_cache_stats();
    }

    pub fn load_from_config(&mut self, cfg: &AppConfig) {
        self.working_config = cfg.clone();
        self.work_dir = cfg.work_dir.clone();
        self.quality_preference = cfg.quality_preference;
        self.preview_quality = cfg.preview_quality;
        self.theme_mode = cfg.theme_mode;
        self.accent_color = cfg.accent_color;
        self.organize_by_source_and_query = cfg.organize_by_source_and_query;
        self.search_size_per_source = cfg.search_size_per_source.max(1);
        self.default_threads = cfg.default_threads.max(1);
        self.max_retries = cfg.max_retries.max(1);
        self.source_search_timeout_s = if cfg.source_search_timeout_s.is_finite() {
            cfg.source_search_timeout_s.clamp(2.0, 120.0)
        } else {
            15.0
        };
        self.strict_limit_search_size_per_page = cfg.strict_limit_search_size_per_page;
        self.auto_supplement_tags = cfg.auto_supplement_tags;
        self.overwrite_tags = cfg.overwrite_tags;
        self.auto_check_env_on_startup = cfg.auto_check_env_on_startup;
        self.auto_install_missing_deps = cfg.auto_install_missing_deps;

        self.http_proxy = cfg.proxy.http.clone();
        self.https_proxy = cfg.proxy.https.clone();
        self.verify_tls = cfg.verify_tls;
        self.random_update_ua = cfg.random_update_ua;
        self.maintain_session = cfg.maintain_session;

        self.close_to_tray = cfg.close_to_tray;
        self.enable_global_hotkeys = cfg.enable_global_hotkeys;
        self.enable_smtc = cfg.enable_smtc;
        self.preview_cache_max_mb = cfg.preview_cache_max_mb.min(16_384);
        self.auto_switch_source_on_fail = cfg.auto_switch_source_on_fail;
        self.auto_skip_on_play_error = cfg.auto_skip_on_play_error;

        let target = self.current_override_key.clone();
        if target != GLOBAL_OVERRIDE_KEY && !self.available_sources.contains(&target) {
            self.current_override_key = GLOBAL_OVERRIDE_KEY.to_string();
        }
        let load_key = self.current_override_key.clone();
        self.load_override_editor(&load_key);
        self.validation_message.clear();
        self.validation_kind = ValidationKind::None;
    }

    pub fn sync_enabled_sources(&mut self, cfg: &AppConfig) {
        self.working_config.enabled_sources = cfg.enabled_sources.clone();
        let enabled_set: HashSet<&str> = cfg.enabled_sources.iter().map(String::as_str).collect();
        for (sid, ov) in &mut self.working_config.source_overrides {
            ov.enabled = enabled_set.contains(sid.as_str());
        }
        if self.current_override_key != GLOBAL_OVERRIDE_KEY {
            let sid = self.current_override_key.as_str();
            let ov_enabled = self
                .working_config
                .source_overrides
                .get(sid)
                .map(|ov| ov.enabled && enabled_set.contains(sid))
                .unwrap_or_else(|| enabled_set.contains(sid));
            self.ov_enabled = ov_enabled;
        }
    }

    pub fn select_override_target(&mut self, target_key: &str) -> bool {
        let resolved = if target_key == GLOBAL_OVERRIDE_KEY
            || self.available_sources.iter().any(|s| s == target_key)
        {
            target_key.to_string()
        } else {
            GLOBAL_OVERRIDE_KEY.to_string()
        };

        if resolved == self.current_override_key {
            self.load_override_editor(&resolved);
            return true;
        }

        if !self.apply_current_override() {
            return false;
        }
        self.current_override_key = resolved.clone();
        self.load_override_editor(&resolved);
        true
    }

    fn load_override_editor(&mut self, target_key: &str) {
        if target_key == GLOBAL_OVERRIDE_KEY {
            self.ov_enabled = true;
            self.ov_search_size.clear();
            self.ov_threads.clear();
            self.ov_http_proxy = self.http_proxy.clone();
            self.ov_https_proxy = self.https_proxy.clone();

            let global_cookie_txt = cookies_to_text(&self.working_config.global_cookies);
            self.ov_shared_cookies = global_cookie_txt.clone();
            self.ov_search_cookies = global_cookie_txt.clone();
            self.ov_parse_cookies = global_cookie_txt.clone();
            self.ov_download_cookies = global_cookie_txt;
            self.ov_headers_json =
                serde_json::to_string_pretty(&self.working_config.global_headers)
                    .unwrap_or_else(|_| "{}".to_string());
        } else {
            let enabled_set: HashSet<&str> = self
                .working_config
                .enabled_sources
                .iter()
                .map(String::as_str)
                .collect();
            let in_enabled = enabled_set.contains(target_key);
            let ov = self
                .working_config
                .source_overrides
                .get(target_key)
                .cloned()
                .unwrap_or_else(|| SourceOverrideConfig {
                    enabled: in_enabled,
                    ..Default::default()
                });
            let is_enabled = ov.enabled && in_enabled;
            self.ov_enabled = is_enabled;
            self.ov_search_size = ov
                .search_size_per_source
                .map(|v| v.to_string())
                .unwrap_or_default();
            self.ov_threads = ov.thread_count.map(|v| v.to_string()).unwrap_or_default();
            self.ov_http_proxy = ov.proxies.get("http").cloned().unwrap_or_default();
            self.ov_https_proxy = ov.proxies.get("https").cloned().unwrap_or_default();

            let s_txt = cookies_to_text(&ov.search_cookies);
            let p_txt = cookies_to_text(&ov.parse_cookies);
            let d_txt = cookies_to_text(&ov.download_cookies);
            self.ov_shared_cookies = if s_txt == p_txt && p_txt == d_txt {
                s_txt.clone()
            } else {
                String::new()
            };
            self.ov_search_cookies = s_txt;
            self.ov_parse_cookies = p_txt;
            self.ov_download_cookies = d_txt;
            self.ov_headers_json =
                serde_json::to_string_pretty(&ov.headers).unwrap_or_else(|_| "{}".to_string());
        }
    }

    pub fn sync_shared_cookies(&mut self) {
        let val = self.ov_shared_cookies.clone();
        self.ov_search_cookies = val.clone();
        self.ov_parse_cookies = val.clone();
        self.ov_download_cookies = val;
    }

    pub fn apply_current_override(&mut self) -> bool {
        let target_key = self.current_override_key.clone();
        let headers_dict = match parse_headers_json(&self.ov_headers_json) {
            Ok(h) => h,
            Err(err) => {
                self.validation_message = format!("自定义请求头 JSON 无效（{target_key}）：{err}");
                self.validation_kind = ValidationKind::Error;
                return false;
            }
        };

        if target_key == GLOBAL_OVERRIDE_KEY {
            let prev_global = cookies_to_text(&self.working_config.global_cookies);
            let shared_trimmed = self.ov_shared_cookies.trim();
            let search_trimmed = self.ov_search_cookies.trim();
            let raw_global = if shared_trimmed != prev_global && search_trimmed == prev_global {
                shared_trimmed.to_string()
            } else {
                search_trimmed.to_string()
            };
            let cookie_val = match parse_cookie_input_text(&raw_global) {
                Ok(c) => c,
                Err(err) => {
                    self.validation_message = format!("覆盖配置项无效（{target_key}）：{err}");
                    self.validation_kind = ValidationKind::Error;
                    return false;
                }
            };
            self.ov_shared_cookies = raw_global.clone();
            self.ov_search_cookies = raw_global;
            self.working_config.global_headers = headers_dict;
            self.working_config.global_cookies = cookie_val;
            self.working_config.proxy.http = self.http_proxy.trim().to_string();
            self.working_config.proxy.https = self.https_proxy.trim().to_string();
        } else {
            let search_size =
                match parse_optional_positive_usize(&self.ov_search_size, "每源搜索条数") {
                    Ok(v) => v,
                    Err(err) => {
                        self.validation_message = format!("覆盖配置项无效（{target_key}）：{err}");
                        self.validation_kind = ValidationKind::Error;
                        return false;
                    }
                };
            let thread_count = match parse_optional_positive_usize(&self.ov_threads, "并发线程数")
            {
                Ok(v) => v,
                Err(err) => {
                    self.validation_message = format!("覆盖配置项无效（{target_key}）：{err}");
                    self.validation_kind = ValidationKind::Error;
                    return false;
                }
            };

            let search_cookies = match parse_cookie_input_text(&self.ov_search_cookies) {
                Ok(c) => c,
                Err(err) => {
                    self.validation_message =
                        format!("Invalid override value ({target_key}): {err}");
                    self.validation_kind = ValidationKind::Error;
                    return false;
                }
            };
            let parse_cookies = match parse_cookie_input_text(&self.ov_parse_cookies) {
                Ok(c) => c,
                Err(err) => {
                    self.validation_message =
                        format!("Invalid override value ({target_key}): {err}");
                    self.validation_kind = ValidationKind::Error;
                    return false;
                }
            };
            let download_cookies = match parse_cookie_input_text(&self.ov_download_cookies) {
                Ok(c) => c,
                Err(err) => {
                    self.validation_message =
                        format!("Invalid override value ({target_key}): {err}");
                    self.validation_kind = ValidationKind::Error;
                    return false;
                }
            };

            let mut proxies = BTreeMap::new();
            let http_p = self.ov_http_proxy.trim();
            if !http_p.is_empty() {
                proxies.insert("http".to_string(), http_p.to_string());
            }
            let https_p = self.ov_https_proxy.trim();
            if !https_p.is_empty() {
                proxies.insert("https".to_string(), https_p.to_string());
            }

            let is_enabled = self.ov_enabled;
            let ov = SourceOverrideConfig {
                enabled: is_enabled,
                search_size_per_source: search_size,
                thread_count,
                search_cookies,
                parse_cookies,
                download_cookies,
                headers: headers_dict,
                proxies,
            };
            self.working_config
                .source_overrides
                .insert(target_key.clone(), ov);

            if is_enabled {
                if !self
                    .working_config
                    .enabled_sources
                    .iter()
                    .any(|s| s == &target_key)
                {
                    self.working_config.enabled_sources.push(target_key.clone());
                }
            } else {
                self.working_config
                    .enabled_sources
                    .retain(|s| s != &target_key);
            }
        }

        self.validation_message =
            format!("已应用“{target_key}”的覆盖配置，点击「保存设置」即可持久化生效。");
        self.validation_kind = ValidationKind::Muted;
        true
    }

    pub fn save_settings(&mut self, service: &ZusicAppService) -> Result<AppConfig, String> {
        if !self.apply_current_override() {
            return Err(self.validation_message.clone());
        }

        let work_dir = self.work_dir.trim().to_string();
        if work_dir.is_empty() {
            self.validation_message = "输出目录不能为空。".to_string();
            self.validation_kind = ValidationKind::Error;
            return Err(self.validation_message.clone());
        }

        let mut new_cfg = self.working_config.clone();
        new_cfg.work_dir = work_dir;
        new_cfg.quality_preference = self.quality_preference;
        new_cfg.preview_quality = self.preview_quality;
        new_cfg.theme_mode = self.theme_mode;
        new_cfg.accent_color = self.accent_color;
        new_cfg.organize_by_source_and_query = self.organize_by_source_and_query;
        new_cfg.search_size_per_source = self.search_size_per_source.max(1);
        new_cfg.strict_limit_search_size_per_page = self.strict_limit_search_size_per_page;
        new_cfg.default_threads = self.default_threads.max(1);
        new_cfg.max_retries = self.max_retries.max(1);
        new_cfg.source_search_timeout_s = if self.source_search_timeout_s.is_finite() {
            self.source_search_timeout_s.clamp(2.0, 120.0)
        } else {
            15.0
        };
        new_cfg.auto_supplement_tags = self.auto_supplement_tags;
        new_cfg.overwrite_tags = self.overwrite_tags;
        new_cfg.auto_check_env_on_startup = self.auto_check_env_on_startup;
        new_cfg.auto_install_missing_deps = self.auto_install_missing_deps;
        new_cfg.proxy = ProxyConfig {
            http: self.http_proxy.trim().to_string(),
            https: self.https_proxy.trim().to_string(),
            auto_set_proxies: new_cfg.proxy.auto_set_proxies,
        };
        new_cfg.verify_tls = self.verify_tls;
        new_cfg.random_update_ua = self.random_update_ua;
        new_cfg.maintain_session = self.maintain_session;
        new_cfg.close_to_tray = self.close_to_tray;
        new_cfg.enable_global_hotkeys = self.enable_global_hotkeys;
        new_cfg.enable_smtc = self.enable_smtc;
        new_cfg.preview_cache_max_mb = self.preview_cache_max_mb.min(16_384);
        new_cfg.auto_switch_source_on_fail = self.auto_switch_source_on_fail;
        new_cfg.auto_skip_on_play_error = self.auto_skip_on_play_error;

        // Sync enabled_sources with SourceOverrideConfig.enabled flags
        let mut enabled_list = new_cfg.enabled_sources.clone();
        for (sid, ov) in &new_cfg.source_overrides {
            if !ov.enabled {
                enabled_list.retain(|s| s != sid);
            } else if !enabled_list.iter().any(|s| s == sid) {
                enabled_list.push(sid.clone());
            }
        }
        new_cfg.enabled_sources = enabled_list;

        let saved_cfg = service.update_config(new_cfg, true).map_err(|e| {
            let msg = format!("Failed to save settings: {e}");
            self.validation_message = msg.clone();
            self.validation_kind = ValidationKind::Error;
            msg
        })?;

        self.working_config = saved_cfg.clone();
        self.validation_message = "设置已保存并实时生效。".to_string();
        self.validation_kind = ValidationKind::Success;
        Ok(saved_cfg)
    }

    pub fn reset_defaults(&mut self, service: &ZusicAppService) -> Result<AppConfig, String> {
        let defaults = AppConfig::default();
        self.load_from_config(&defaults);
        let saved_cfg = service.update_config(defaults, true).map_err(|e| {
            let msg = format!("恢复默认设置失败: {e}");
            self.validation_message = msg.clone();
            self.validation_kind = ValidationKind::Error;
            msg
        })?;
        self.working_config = saved_cfg.clone();
        self.validation_message = "已恢复默认设置并保存。".to_string();
        self.validation_kind = ValidationKind::Success;
        Ok(saved_cfg)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, service: &ZusicAppService) -> SettingsTabAction {
        self.poll_folder_picker();
        let mut action = SettingsTabAction::None;
        let is_global = self.current_override_key == GLOBAL_OVERRIDE_KEY;

        egui::ScrollArea::vertical()
            .id_salt("settings_tab_scroll")
            .show(ui, |ui| {
                // Visual Appearance & Theme Swatches Card (Pure Light / Deep Obsidian + 5 Accents)
                let t = active_theme();
                section_card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("外观与主题")
                                .size(14.5)
                                .strong()
                                .color(t.text_primary),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("极简纯净白 / 深邃暗黑双底色 · 5 种强调色实时生效")
                                .size(12.0)
                                .color(t.text_muted),
                        );
                    });
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.label(RichText::new("底色模式").size(12.5).color(t.text_secondary));
                        for mode in ThemeMode::ALL {
                            let selected = self.theme_mode == mode;
                            let btn = egui::Button::new(
                                RichText::new(theme_mode_zh(mode))
                                    .size(12.5)
                                    .color(if selected {
                                        t.accent_text
                                    } else {
                                        t.text_primary
                                    }),
                            )
                            .fill(if selected { t.accent } else { t.bg })
                            .stroke(if selected {
                                Stroke::NONE
                            } else {
                                Stroke::new(1.0_f32, t.divider)
                            })
                            .corner_radius(CornerRadius::same(16));
                            if ui
                                .add(btn)
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                                && self.theme_mode != mode
                            {
                                self.theme_mode = mode;
                                if let Ok(cfg) = service.set_theme_mode(mode, true) {
                                    self.working_config.theme_mode = cfg.theme_mode;
                                    action = SettingsTabAction::ConfigSaved;
                                }
                            }
                        }

                        ui.add_space(18.0);
                        ui.label(
                            RichText::new("主题强调色")
                                .size(12.5)
                                .color(t.text_secondary),
                        );
                        for accent in AccentColor::ALL {
                            let swatch = accent_swatch_color(accent, self.theme_mode);
                            let selected = self.accent_color == accent;
                            let (rect, resp) =
                                ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
                            if ui.is_rect_visible(rect) {
                                let p = ui.painter();
                                p.circle_filled(rect.center(), 10.5, swatch);
                                if selected {
                                    p.circle_stroke(
                                        rect.center(),
                                        12.5,
                                        Stroke::new(1.8_f32, swatch),
                                    );
                                    paint_icon(
                                        p,
                                        egui::Rect::from_center_size(
                                            rect.center(),
                                            vec2(11.0, 11.0),
                                        ),
                                        Icon::Check,
                                        egui::Color32::WHITE,
                                    );
                                }
                            }
                            if resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(accent_color_zh(accent))
                                .clicked()
                                && self.accent_color != accent
                            {
                                self.accent_color = accent;
                                if let Ok(cfg) = service.set_accent_color(accent, true) {
                                    self.working_config.accent_color = cfg.accent_color;
                                    action = SettingsTabAction::ConfigSaved;
                                }
                            }
                        }
                    });
                });

                ui.add_space(10.0);

                // Top 2-column grid
                ui.columns(2, |cols| {
                    // Left: General & Output
                    glass_card_frame().show(&mut cols[0], |ui| {
                        ui.strong("常规与输出");
                        ui.separator();

                        ui.horizontal(|ui| {
                            ui.label("输出目录：");
                            let edit_w = (ui.available_width() - 80.0).max(120.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.work_dir)
                                    .desired_width(edit_w),
                            );
                            let picking = self.is_folder_picker_open();
                            let browse_label = if picking { "选择中..." } else { "浏览..." };
                            if ui
                                .add_enabled(!picking, egui::Button::new(browse_label))
                                .clicked()
                            {
                                let initial_dir = {
                                    let trimmed = self.work_dir.trim();
                                    if trimmed.is_empty() {
                                        None
                                    } else {
                                        let p = PathBuf::from(trimmed);
                                        p.exists().then_some(p)
                                    }
                                };
                                let (tx, rx) = std::sync::mpsc::channel();
                                let ctx_clone = ui.ctx().clone();
                                self.folder_picker_rx = Some(rx);
                                std::thread::spawn(move || {
                                    let mut dlg =
                                        rfd::FileDialog::new().set_title("选择音乐下载输出目录");
                                    if let Some(dir) = initial_dir {
                                        dlg = dlg.set_directory(dir);
                                    }
                                    let chosen = dlg.pick_folder();
                                    let _ = tx.send(chosen);
                                    ctx_clone.request_repaint();
                                });
                            }
                        });

                        ui.checkbox(
                            &mut self.organize_by_source_and_query,
                            "按音源与关键词自动归类子目录",
                        );

                        ui.horizontal(|ui| {
                            ui.label("试听音质：");
                            egui::ComboBox::from_id_salt("settings_preview_quality")
                                .selected_text(quality_preference_zh(self.preview_quality))
                                .show_ui(ui, |ui| {
                                    for pref in QualityPreference::ALL {
                                        ui.selectable_value(
                                            &mut self.preview_quality,
                                            pref,
                                            quality_preference_zh(pref),
                                        );
                                    }
                                });
                            ui.add_space(16.0);
                            ui.label("默认下载音质：");
                            egui::ComboBox::from_id_salt("settings_quality_preference")
                                .selected_text(quality_preference_zh(self.quality_preference))
                                .show_ui(ui, |ui| {
                                    for pref in QualityPreference::ALL {
                                        ui.selectable_value(
                                            &mut self.quality_preference,
                                            pref,
                                            quality_preference_zh(pref),
                                        );
                                    }
                                });
                        });

                        ui.horizontal(|ui| {
                            ui.label("每源搜索数量：");
                            ui.add(
                                egui::DragValue::new(&mut self.search_size_per_source)
                                    .range(1..=50),
                            );
                            ui.add_space(12.0);
                            ui.label("并发线程数：");
                            ui.add(egui::DragValue::new(&mut self.default_threads).range(1..=20));
                        });

                        ui.horizontal(|ui| {
                            ui.label("最大重试次数：");
                            ui.add(egui::DragValue::new(&mut self.max_retries).range(1..=10));
                            ui.add_space(12.0);
                            ui.label("单源搜索超时(秒)：");
                            ui.add(
                                egui::DragValue::new(&mut self.source_search_timeout_s)
                                    .range(2.0..=120.0)
                                    .speed(0.5)
                                    .suffix(" 秒"),
                            );
                        });

                        ui.checkbox(
                            &mut self.strict_limit_search_size_per_page,
                            "严格限制单页结果数",
                        );

                        ui.horizontal(|ui| {
                            ui.checkbox(
                                &mut self.auto_supplement_tags,
                                "自动保存歌词并写入音乐标签/封面",
                            );
                            ui.checkbox(&mut self.overwrite_tags, "覆盖已有标签");
                        });
                    });

                    // Right: Network, Proxy & TLS
                    glass_card_frame().show(&mut cols[1], |ui| {
                        ui.strong("网络、代理与运行环境");
                        ui.separator();

                        ui.horizontal(|ui| {
                            ui.label("HTTP 代理： ");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.http_proxy)
                                    .hint_text("http://127.0.0.1:7890")
                                    .desired_width(f32::INFINITY),
                            );
                            if r.changed() && is_global {
                                self.ov_http_proxy = self.http_proxy.clone();
                            }
                        });

                        ui.horizontal(|ui| {
                            ui.label("HTTPS 代理：");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.https_proxy)
                                    .hint_text("http://127.0.0.1:7890")
                                    .desired_width(f32::INFINITY),
                            );
                            if r.changed() && is_global {
                                self.ov_https_proxy = self.https_proxy.clone();
                            }
                        });

                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.verify_tls, "校验 TLS 证书");
                            ui.checkbox(&mut self.random_update_ua, "随机 UA");
                            ui.checkbox(&mut self.maintain_session, "保持会话");
                        });

                        ui.add_space(4.0);
                        ui.strong("运行环境与依赖");
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(
                                &mut self.auto_check_env_on_startup,
                                "启动时自动检测依赖环境",
                            );
                            ui.checkbox(
                                &mut self.auto_install_missing_deps,
                                "缺失 FFmpeg 时自动下载安装",
                            );
                        });
                        if ui.button("立即检测环境 / 安装 FFmpeg...").clicked() {
                            action = SettingsTabAction::OpenEnvDialog;
                        }
                    });
                });

                ui.add_space(8.0);

                // Desktop Resident Player, Media Controls & Preview Cache (v0.7.0)
                section_card_frame().show(ui, |ui| {
                    let t = active_theme();
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("桌面常驻、媒体联动与试听缓存")
                                .size(14.5)
                                .strong()
                                .color(t.text_primary),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("系统托盘 · Windows 媒体控制 (SMTC) · 全局快捷键 · 自动换源")
                                .size(12.0)
                                .color(t.text_muted),
                        );
                    });
                    ui.add_space(8.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        ui.checkbox(
                            &mut self.close_to_tray,
                            "关闭主窗口时最小化到系统托盘（后台继续播放）",
                        );
                        ui.checkbox(
                            &mut self.enable_smtc,
                            "启用系统媒体控制 (SMTC / 锁屏封面 / 耳机媒体键)",
                        );
                        ui.checkbox(&mut self.enable_global_hotkeys, "启用全局快捷键");
                    });
                    ui.label(
                        RichText::new(
                            "全局快捷键：Ctrl+Alt+Space 播放/暂停 · Ctrl+Alt+←/→ 上下首 · Ctrl+Alt+L 桌面歌词 · Ctrl+Alt+S 收藏当前曲目",
                        )
                        .size(11.5)
                        .color(t.text_muted),
                    );

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        ui.checkbox(
                            &mut self.auto_switch_source_on_fail,
                            "试听失败时自动静默切换其他可用音源",
                        );
                        ui.checkbox(
                            &mut self.auto_skip_on_play_error,
                            "单曲播放失败时自动跳过至下一首（连续失败自动熔断）",
                        );
                    });

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.label("本地试听缓存上限：");
                        ui.add(
                            egui::DragValue::new(&mut self.preview_cache_max_mb)
                                .range(0..=4096)
                                .speed(16.0)
                                .suffix(" MB"),
                        )
                        .on_hover_text("设置为 0 可禁用本地试听缓存；默认 512 MB（LRU 自动淘汰）");

                        let used_mb = self.preview_cache_stats.total_bytes as f64 / (1024.0 * 1024.0);
                        ui.label(
                            RichText::new(format!(
                                "当前已用：{used_mb:.1} MB（{} 首）",
                                self.preview_cache_stats.entry_count
                            ))
                            .size(12.0)
                            .color(t.text_secondary),
                        );

                        if ui.button("刷新占用").clicked() {
                            self.refresh_preview_cache_stats(service);
                        }
                        if ui.button("清空试听缓存").clicked() {
                            match service.clear_preview_cache() {
                                Ok(removed_bytes) => {
                                    self.refresh_preview_cache_stats(service);
                                    let freed_mb = removed_bytes as f64 / (1024.0 * 1024.0);
                                    self.validation_message =
                                        format!("已清空本地试听缓存（释放 {freed_mb:.1} MB）。");
                                    self.validation_kind = ValidationKind::Success;
                                }
                                Err(err) => {
                                    self.validation_message = format!("清空试听缓存失败：{err}");
                                    self.validation_kind = ValidationKind::Error;
                                }
                            }
                        }
                    });
                });

                ui.add_space(8.0);

                // Bottom: Request Overrides
                glass_card_frame().show(ui, |ui| {
                    ui.strong("请求覆盖（全局及分音源 Cookie / 请求头）");
                    ui.separator();

                    let choices = self.override_choices();
                    let mut pending_target: Option<String> = None;
                    let current_label = if self.current_override_key == GLOBAL_OVERRIDE_KEY {
                        "全局默认"
                    } else {
                        source_display_name_zh(
                            &self.current_override_key,
                            &self.current_override_key,
                        )
                    };

                    ui.horizontal(|ui| {
                        ui.label("作用域：");
                        egui::ComboBox::from_id_salt("settings_override_scope")
                            .selected_text(current_label)
                            .width(180.0)
                            .show_ui(ui, |ui| {
                                for choice in &choices {
                                    let selected = choice == &self.current_override_key;
                                    let choice_label = if choice == GLOBAL_OVERRIDE_KEY {
                                        "全局默认"
                                    } else {
                                        source_display_name_zh(choice, choice)
                                    };
                                    if ui.selectable_label(selected, choice_label).clicked() {
                                        pending_target = Some(choice.clone());
                                    }
                                }
                            });

                        ui.add_enabled(
                            !is_global,
                            egui::Checkbox::new(&mut self.ov_enabled, "启用"),
                        );

                        ui.label("搜索数量：");
                        ui.add_enabled(
                            !is_global,
                            egui::TextEdit::singleline(&mut self.ov_search_size)
                                .desired_width(50.0),
                        );

                        ui.label("线程数：");
                        ui.add_enabled(
                            !is_global,
                            egui::TextEdit::singleline(&mut self.ov_threads).desired_width(50.0),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Cookie 格式帮助...").clicked() {
                                action = SettingsTabAction::OpenCookieHelp;
                            }
                        });
                    });

                    if let Some(target) = pending_target {
                        self.select_override_target(&target);
                    }

                    ui.add_space(4.0);
                    let is_global_now = self.current_override_key == GLOBAL_OVERRIDE_KEY;

                    ui.columns(2, |cols| {
                        cols[0].horizontal(|ui| {
                            ui.label("覆盖 HTTP 代理： ");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.ov_http_proxy)
                                    .desired_width(f32::INFINITY),
                            );
                            if r.changed() && is_global_now {
                                self.http_proxy = self.ov_http_proxy.clone();
                            }
                        });
                        cols[1].horizontal(|ui| {
                            ui.label("覆盖 HTTPS 代理：");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.ov_https_proxy)
                                    .desired_width(f32::INFINITY),
                            );
                            if r.changed() && is_global_now {
                                self.https_proxy = self.ov_https_proxy.clone();
                            }
                        });
                    });

                    ui.horizontal(|ui| {
                        ui.label("通用 Cookie：");
                        let w = (ui.available_width() - 220.0).max(160.0);
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut self.ov_shared_cookies)
                                .desired_width(w),
                        );
                        if r.changed() && is_global_now {
                            self.ov_search_cookies = self.ov_shared_cookies.clone();
                        }
                        if ui.button("同步到 搜索 / 解析 / 下载").clicked() {
                            self.sync_shared_cookies();
                        }
                    });

                    ui.columns(2, |cols| {
                        cols[0].horizontal(|ui| {
                            ui.label("搜索 Cookie：");
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.ov_search_cookies)
                                    .desired_width(f32::INFINITY),
                            );
                            if r.changed() && is_global_now {
                                self.ov_shared_cookies = self.ov_search_cookies.clone();
                            }
                        });
                        cols[1].horizontal(|ui| {
                            ui.label("解析 Cookie：");
                            ui.add_enabled(
                                !is_global_now,
                                egui::TextEdit::singleline(&mut self.ov_parse_cookies)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    });

                    ui.horizontal(|ui| {
                        ui.label("下载 Cookie：");
                        ui.add_enabled(
                            !is_global_now,
                            egui::TextEdit::singleline(&mut self.ov_download_cookies)
                                .desired_width(f32::INFINITY),
                        );
                    });

                    ui.add_space(4.0);
                    ui.label("自定义请求头 (JSON)：");
                    ui.add(
                        egui::TextEdit::multiline(&mut self.ov_headers_json)
                            .font(egui::TextStyle::Monospace)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY),
                    );
                });

                ui.add_space(8.0);

                // Footer: inline validation banner + action buttons
                glass_toolbar_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("恢复默认").clicked()
                                && self.reset_defaults(service).is_ok()
                            {
                                action = SettingsTabAction::ConfigSaved;
                            }
                            let t = active_theme();
                            let save_btn = egui::Button::new(
                                egui::RichText::new("保存设置").color(t.accent_text),
                            )
                            .fill(t.accent);
                            if ui.add(save_btn).clicked() && self.save_settings(service).is_ok() {
                                action = SettingsTabAction::ConfigSaved;
                            }
                            if ui.button("应用当前覆盖").clicked() {
                                self.apply_current_override();
                            }

                            if !self.validation_message.is_empty() {
                                let color = match self.validation_kind {
                                    ValidationKind::None | ValidationKind::Muted => {
                                        t.text_secondary
                                    }
                                    ValidationKind::Success => t.success,
                                    ValidationKind::Error => t.danger,
                                };
                                ui.with_layout(
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&self.validation_message)
                                                    .color(color),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                            }
                        });
                    });
                });
            });

        action
    }
}
