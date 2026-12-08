//! 持久化应用偏好与偏好设置窗口。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use anyhow::Context as _;
use rgpui::components::Select;
use rgpui::components::{HotkeyListInput, HotkeyListInputState, HotkeyValue};
use rgpui::input_ui::{Input, InputEvent, InputState, TextArea};
use rgpui::prelude::FluentBuilder;
use rgpui::title_bar::TitleBar;
use rgpui::*;
use serde::{Deserialize, Serialize};

use super::{InimarkConfigDirs, read_recent_files};
use crate::app_menu::inimark_window_options;
use crate::atomic_file::write_text;
use crate::components::{
    ShortcutCategory, ShortcutCommand, ShortcutDefinition, install_keybindings,
    normalize_shortcut_config, normalize_shortcut_keys, resolved_shortcut_keys,
    shortcut_conflict_for, shortcut_definitions,
};
use crate::i18n::{I18nManager, language_id_from_preferences};
use crate::theme::{
    ActiveThemeState, EditorFieldKind, EditorSectionId, ThemeCatalogEntry, ThemeDimensions,
    ThemeTypography, ThemeVariableMap, EDITOR_SECTIONS, fields_for_section, parse_css_color,
};
use crate::update as updater;

const FALLBACK_THEME_ID: &str = "inimark-light";
const FALLBACK_DARK_THEME_ID: &str = "inimark";
const FALLBACK_LANGUAGE_ID: &str = "en-US";

/// 界面外观模式：固定浅/深，或跟随系统。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppearanceMode {
    Light,
    Dark,
    System,
}

impl AppearanceMode {
    /// 转为配置文件字符串。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    /// 从配置文件字符串解析；未知值回落 System。
    pub(crate) fn from_str(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    /// 当前模式是否应使用深色主题槽。
    pub(crate) fn resolves_dark(self, system_is_dark: bool) -> bool {
        match self {
            Self::Light => false,
            Self::Dark => true,
            Self::System => system_is_dark,
        }
    }
}

/// 按外观模式从明暗槽解析当前生效主题 id。
pub(crate) fn resolved_theme_id<'a>(
    mode: AppearanceMode,
    light_id: &'a str,
    dark_id: &'a str,
    system_is_dark: bool,
) -> &'a str {
    crate::theme::resolve_theme_id(mode.resolves_dark(system_is_dark), light_id, dark_id)
}

/// 旧单主题 id 是否应按深色槽迁移（深色内置 `inimark`）。
fn legacy_theme_id_is_dark(theme_id: &str) -> bool {
    theme_id == FALLBACK_DARK_THEME_ID || theme_id == crate::theme::THEME_ID_DARK
}

/// 配置文件格式版本。
///
/// 缺失该字段的旧配置按版本 1 处理；高于当前版本说明配置由更新的版本写入。
/// 此时先备份原文件再按默认配置重建，避免旧版本无法保存偏好设置；
/// 原配置仍留在备份中，用户可自行取回新版本写入的字段。
// v2：导出目录默认关闭，旧配置中的 `export.include_toc` 一并重置为关闭。
const PREFERENCES_FILE_VERSION: u32 = 2;

/// 配置恢复原因：解析损坏或版本不兼容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigRecoveryReason {
    /// TOML 无法解析。
    Damaged,
    /// 配置版本高于当前构建支持的版本。
    FutureVersion,
}

/// 配置损坏时的恢复信息。
#[derive(Debug)]
pub(crate) struct PreferencesRecovery {
    /// 损坏配置的原路径。
    pub damaged_path: PathBuf,
    /// 原文件的备份路径。
    pub backup_path: PathBuf,
    /// 触发恢复的原因，决定提示文案。
    pub reason: ConfigRecoveryReason,
}

/// 待展示的配置恢复提示。
///
/// 启动时发现配置文件损坏、已备份并重建默认配置后登记在此，由首个窗口消费并弹窗告知。
#[derive(Default)]
pub struct PendingConfigRecovery {
    recovery: Option<PreferencesRecovery>,
}

impl Global for PendingConfigRecovery {}

impl PendingConfigRecovery {
    /// 登记一次配置恢复。
    pub fn set(cx: &mut App, recovery: PreferencesRecovery) {
        cx.set_global(Self {
            recovery: Some(recovery),
        });
    }

    /// 取出并清空待展示的恢复提示。
    ///
    /// 未登记过恢复提示时全局不存在，直接返回 `None`。
    pub fn take(cx: &mut App) -> Option<PreferencesRecovery> {
        if !cx.has_global::<Self>() {
            return None;
        }
        let mut recovery = None;
        cx.update_global::<Self, _>(|global, _cx| recovery = global.recovery.take());
        recovery
    }
}

/// 显示在状态栏的用户可配置按钮。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StatusBarButton {
    pub id: String,
    pub label: String,
    pub action_id: String,
}

/// 状态栏可见性与组件开关。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusBarPreferences {
    pub enabled: bool,
    pub show_word_count: bool,
    pub show_cursor_position: bool,
    pub show_sidebar_toggle: bool,
    pub show_mode_switch: bool,
    pub custom_buttons: Vec<StatusBarButton>,
}

impl Default for StatusBarPreferences {
    /// 返回默认全开的状态栏偏好。
    fn default() -> Self {
        Self {
            enabled: true,
            show_word_count: true,
            show_cursor_position: true,
            show_sidebar_toggle: true,
            show_mode_switch: true,
            custom_buttons: Vec::new(),
        }
    }
}

/// 存于 `config.toml` 的启动文档选项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartupOpenPreference {
    NewFile,
    LastOpenedFile,
}

impl StartupOpenPreference {
    /// 转为配置文件中的字符串。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NewFile => "new_file",
            Self::LastOpenedFile => "last_opened_file",
        }
    }

    /// 从配置文件字符串解析启动选项。
    fn from_str(value: &str) -> Self {
        match value {
            "last_opened_file" => Self::LastOpenedFile,
            _ => Self::NewFile,
        }
    }
}

/// 笔记重命名 / 移动后，是否改写其它文件里的 `[[wikilinks]]`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkUpdateMode {
    Ask,
    Always,
    Never,
}

impl LinkUpdateMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    fn from_str(value: &str) -> Self {
        match value {
            "always" => Self::Always,
            "never" => Self::Never,
            _ => Self::Ask,
        }
    }
}

pub(crate) const AUTO_SAVE_DELAY_MS_DEFAULT: u64 = 900;
pub(crate) const AUTO_SAVE_DELAY_MS_MIN: u64 = 500;
pub(crate) const AUTO_SAVE_DELAY_MS_MAX: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoSaveDelayUnit {
    Seconds,
    Minutes,
    Hours,
}

impl AutoSaveDelayUnit {
    fn factor_ms(self) -> u64 {
        match self {
            Self::Seconds => 1_000,
            Self::Minutes => 60_000,
            Self::Hours => 3_600_000,
        }
    }
}

/// 把任意毫秒夹到合法自动保存延迟范围。
pub(crate) fn normalize_auto_save_delay_ms(ms: u64) -> u64 {
    ms.clamp(AUTO_SAVE_DELAY_MS_MIN, AUTO_SAVE_DELAY_MS_MAX)
}

/// 毫秒 → 偏好 UI 的数值 + 单位（优先更大单位的整数表示）。
pub(crate) fn auto_save_delay_to_parts(ms: u64) -> (u64, AutoSaveDelayUnit) {
    let ms = normalize_auto_save_delay_ms(ms);
    if ms % AutoSaveDelayUnit::Hours.factor_ms() == 0 {
        (ms / AutoSaveDelayUnit::Hours.factor_ms(), AutoSaveDelayUnit::Hours)
    } else if ms % AutoSaveDelayUnit::Minutes.factor_ms() == 0 {
        (
            ms / AutoSaveDelayUnit::Minutes.factor_ms(),
            AutoSaveDelayUnit::Minutes,
        )
    } else {
        let secs = (ms + 999) / 1_000;
        (secs.max(1), AutoSaveDelayUnit::Seconds)
    }
}

/// 数值 + 单位 → 毫秒（非法则回落默认）。
pub(crate) fn auto_save_delay_from_parts(value: u64, unit: AutoSaveDelayUnit) -> u64 {
    let Some(ms) = value.checked_mul(unit.factor_ms()) else {
        return AUTO_SAVE_DELAY_MS_DEFAULT;
    };
    if ms < AUTO_SAVE_DELAY_MS_MIN || ms > AUTO_SAVE_DELAY_MS_MAX {
        return AUTO_SAVE_DELAY_MS_DEFAULT;
    }
    ms
}

/// 粘贴剪贴板图片时应先存到何处。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImagePasteBehavior {
    None,
    CopyToDocumentFolder,
    CopyToAssetsFolder,
    CopyToNamedAssetsFolder,
    EmbedAsDataUri,
}

impl ImagePasteBehavior {
    /// 转为配置文件中的字符串。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CopyToDocumentFolder => "copy_to_document_folder",
            Self::CopyToAssetsFolder => "copy_to_assets_folder",
            Self::CopyToNamedAssetsFolder => "copy_to_named_assets_folder",
            Self::EmbedAsDataUri => "embed_as_data_uri",
        }
    }

    /// 从配置文件字符串解析图片粘贴行为。
    fn from_str(value: &str) -> Self {
        match value {
            "copy_to_document_folder" => Self::CopyToDocumentFolder,
            "copy_to_assets_folder" => Self::CopyToAssetsFolder,
            "copy_to_named_assets_folder" => Self::CopyToNamedAssetsFolder,
            "embed_as_data_uri" => Self::EmbedAsDataUri,
            _ => Self::None,
        }
    }
}

/// HTML 导出时使用的配色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExportThemeMode {
    /// 跟随编辑器当前主题。
    FollowEditor,
    /// 固定浅色。
    Light,
    /// 固定深色。
    Dark,
}

impl ExportThemeMode {
    /// 转为配置文件中的字符串。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::FollowEditor => "follow_editor",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// 从配置文件字符串解析导出配色。
    fn from_str(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::FollowEditor,
        }
    }
}

/// 保存在应用配置目录下的用户偏好。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppPreferences {
    pub(crate) startup_open: StartupOpenPreference,
    pub(crate) default_language_id: String,
    /// 外观模式（Light / Dark / System）。
    pub(crate) appearance_mode: AppearanceMode,
    /// 浅色模式下使用的主题 id。
    pub(crate) light_theme_id: String,
    /// 深色模式下使用的主题 id。
    pub(crate) dark_theme_id: String,
    /// 兼容旧读者的单主题 id（写盘时同步为当前解析结果或浅色槽）。
    pub(crate) default_theme_id: String,
    pub(crate) table_headers_visible: bool,
    pub(crate) image_paste_behavior: ImagePasteBehavior,
    pub(crate) link_update_on_move: LinkUpdateMode,
    pub(crate) auto_save: bool,
    pub(crate) auto_save_delay_ms: u64,
    pub(crate) export_include_toc: bool,
    pub(crate) export_theme: ExportThemeMode,
    pub(crate) keybindings: BTreeMap<String, Vec<String>>,
    pub(crate) status_bar: StatusBarPreferences,
    /// 检查更新时自定义的镜像前缀（每行一个；直连失败后才按此顺序回退）。
    pub(crate) custom_mirrors: Vec<String>,
    /// 是否启用镜像回退；检查与下载始终先走官方直连。
    pub(crate) use_mirrors: bool,
}

impl Default for AppPreferences {
    /// 返回默认应用偏好。
    fn default() -> Self {
        Self {
            startup_open: StartupOpenPreference::NewFile,
            default_language_id: FALLBACK_LANGUAGE_ID.into(),
            appearance_mode: AppearanceMode::System,
            light_theme_id: FALLBACK_THEME_ID.into(),
            dark_theme_id: FALLBACK_DARK_THEME_ID.into(),
            default_theme_id: FALLBACK_THEME_ID.into(),
            table_headers_visible: true,
            image_paste_behavior: ImagePasteBehavior::None,
            link_update_on_move: LinkUpdateMode::Ask,
            auto_save: true,
            auto_save_delay_ms: AUTO_SAVE_DELAY_MS_DEFAULT,
            export_include_toc: false,
            export_theme: ExportThemeMode::FollowEditor,
            keybindings: BTreeMap::new(),
            status_bar: StatusBarPreferences::default(),
            custom_mirrors: updater::recommended_mirrors(),
            // 实测镜像作为直连失败后的回退；不信任第三方中转时可在偏好页关闭。
            use_mirrors: true,
        }
    }
}

impl AppPreferences {
    /// 按系统明暗解析当前应生效的主题 id。
    pub(crate) fn active_theme_id(&self, system_is_dark: bool) -> &str {
        resolved_theme_id(
            self.appearance_mode,
            &self.light_theme_id,
            &self.dark_theme_id,
            system_is_dark,
        )
    }

    /// 把主题写入当前外观对应的槽，并同步兼容字段。
    pub(crate) fn assign_theme_to_active_slot(
        &mut self,
        theme_id: impl Into<String>,
        system_is_dark: bool,
    ) {
        let theme_id = theme_id.into();
        if self.appearance_mode.resolves_dark(system_is_dark) {
            self.dark_theme_id = theme_id.clone();
        } else {
            self.light_theme_id = theme_id.clone();
        }
        self.sync_compat_default_theme_id(system_is_dark);
        let _ = theme_id;
    }

    /// 同步 `default_theme_id`：优先当前解析结果，System 未知系统时用浅色槽。
    pub(crate) fn sync_compat_default_theme_id(&mut self, system_is_dark: bool) {
        self.default_theme_id = self.active_theme_id(system_is_dark).to_string();
    }

    /// 无盘/无系统信息时，兼容字段取浅色槽（Dark 模式取深色槽）。
    fn sync_compat_default_theme_id_for_disk(&mut self) {
        self.default_theme_id = match self.appearance_mode {
            AppearanceMode::Dark => self.dark_theme_id.clone(),
            AppearanceMode::Light | AppearanceMode::System => self.light_theme_id.clone(),
        };
    }
}

/// 状态栏运行时设置快照。
struct StatusBarSettings {
    status_bar_enabled: bool,
    status_bar_show_word_count: bool,
    status_bar_show_cursor_position: bool,
    status_bar_show_sidebar_toggle: bool,
    status_bar_show_mode_switch: bool,
    custom_buttons: Vec<StatusBarButton>,
}

/// 与 [`AppPreferences`] 同步的运行时编辑器设置，供渲染路径免磁盘读取。
pub struct EditorSettings {
    table_headers_visible: bool,
    status_bar_settings: StatusBarSettings,
    custom_mirrors: Vec<String>,
    use_mirrors: bool,
}

impl Global for EditorSettings {}

impl EditorSettings {
    /// 初始化全局编辑器设置。
    pub fn init(cx: &mut App, table_headers_visible: bool) {
        let fallback = AppPreferences::default();
        let (status_bar, custom_mirrors, use_mirrors) = read_app_preferences()
            .map(|p| (p.status_bar, p.custom_mirrors, p.use_mirrors))
            .unwrap_or((
                StatusBarPreferences::default(),
                fallback.custom_mirrors,
                fallback.use_mirrors,
            ));
        Self::set_global(
            cx,
            table_headers_visible,
            &status_bar,
            &custom_mirrors,
            use_mirrors,
        );
    }

    /// 写入全局编辑器设置。
    fn set_global(
        cx: &mut App,
        table_headers_visible: bool,
        status_bar: &StatusBarPreferences,
        custom_mirrors: &[String],
        use_mirrors: bool,
    ) {
        cx.set_global(Self {
            table_headers_visible,
            status_bar_settings: StatusBarSettings {
                status_bar_enabled: status_bar.enabled,
                status_bar_show_word_count: status_bar.show_word_count,
                status_bar_show_cursor_position: status_bar.show_cursor_position,
                status_bar_show_sidebar_toggle: status_bar.show_sidebar_toggle,
                status_bar_show_mode_switch: status_bar.show_mode_switch,
                custom_buttons: status_bar.custom_buttons.clone(),
            },
            custom_mirrors: custom_mirrors.to_vec(),
            use_mirrors,
        });
    }

    /// 表格首行是否按表头样式渲染，未安装全局时默认开启。
    pub fn table_headers_visible(cx: &App) -> bool {
        cx.try_global::<Self>()
            .map(|settings| settings.table_headers_visible)
            .unwrap_or(true)
    }

    /// 设置表头显示并持久化到偏好文件。
    pub fn set_table_headers_visible(cx: &mut App, table_headers_visible: bool) {
        let status_bar = cx
            .try_global::<Self>()
            .map(|s| StatusBarPreferences {
                enabled: s.status_bar_settings.status_bar_enabled,
                show_word_count: s.status_bar_settings.status_bar_show_word_count,
                show_cursor_position: s.status_bar_settings.status_bar_show_cursor_position,
                show_sidebar_toggle: s.status_bar_settings.status_bar_show_sidebar_toggle,
                show_mode_switch: s.status_bar_settings.status_bar_show_mode_switch,
                custom_buttons: s.status_bar_settings.custom_buttons.clone(),
            })
            .unwrap_or_default();
        let custom_mirrors = Self::custom_mirrors(cx);
        let use_mirrors = Self::use_mirrors(cx);
        Self::set_global(
            cx,
            table_headers_visible,
            &status_bar,
            &custom_mirrors,
            use_mirrors,
        );
        if let Ok(mut preferences) = read_app_preferences() {
            preferences.table_headers_visible = table_headers_visible;
            let _ = save_app_preferences(&preferences);
        }
    }

    /// 当前自定义的更新镜像前缀；未安装全局时返回推荐镜像。
    pub fn custom_mirrors(cx: &App) -> Vec<String> {
        cx.try_global::<Self>()
            .map(|settings| settings.custom_mirrors.clone())
            .unwrap_or_else(updater::recommended_mirrors)
    }

    /// 是否启用镜像回退；未安装全局时沿用默认开启设置。
    pub fn use_mirrors(cx: &App) -> bool {
        cx.try_global::<Self>()
            .map(|settings| settings.use_mirrors)
            .unwrap_or(true)
    }

    /// 设置自定义更新镜像前缀并持久化。
    /// 偏好窗口当前直接写 global 并统一保存，此入口供未来独立调用（如命令行）保留。
    #[allow(dead_code)]
    pub fn set_custom_mirrors(cx: &mut App, mirrors: Vec<String>) {
        let table_headers_visible = Self::table_headers_visible(cx);
        let status_bar = Self::status_bar_preferences(cx);
        let mirrors = mirrors
            .into_iter()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect::<Vec<_>>();
        Self::set_global(
            cx,
            table_headers_visible,
            &status_bar,
            &mirrors,
            Self::use_mirrors(cx),
        );
        if let Ok(mut preferences) = read_app_preferences() {
            preferences.custom_mirrors = mirrors;
            let _ = save_app_preferences(&preferences);
        }
    }

    /// 读取当前状态栏偏好快照。
    pub fn status_bar_preferences(cx: &App) -> StatusBarPreferences {
        cx.try_global::<Self>()
            .map(|s| StatusBarPreferences {
                enabled: s.status_bar_settings.status_bar_enabled,
                show_word_count: s.status_bar_settings.status_bar_show_word_count,
                show_cursor_position: s.status_bar_settings.status_bar_show_cursor_position,
                show_sidebar_toggle: s.status_bar_settings.status_bar_show_sidebar_toggle,
                show_mode_switch: s.status_bar_settings.status_bar_show_mode_switch,
                custom_buttons: s.status_bar_settings.custom_buttons.clone(),
            })
            .unwrap_or_default()
    }
}

#[derive(Serialize)]
struct PreferencesFile {
    version: u32,
    startup: StartupPreferencesFile,
    language: LanguagePreferencesFile,
    theme: ThemePreferencesFile,
    editor: EditorPreferencesFile,
    export: ExportPreferencesFile,
    status_bar: StatusBarPreferencesFile,
    keybindings: BTreeMap<String, Vec<String>>,
    update: UpdatePreferencesFile,
}

#[derive(Serialize, Default)]
struct UpdatePreferencesFile {
    /// 空列表必须显式写入，否则读回时会被当成「老配置」而填入默认镜像。
    custom_mirrors: Vec<String>,
    /// 老配置文件读不到该字段时按新默认值（开启回退）处理。
    use_mirrors: bool,
}

#[derive(Serialize)]
struct StartupPreferencesFile {
    open: String,
}

#[derive(Serialize)]
struct EditorPreferencesFile {
    table_headers_visible: bool,
    image_paste_behavior: String,
    link_update_on_move: String,
    auto_save: bool,
    auto_save_delay_ms: u64,
}

/// 多行文本框内容 → 去尾部斜杠、去空行与重复项的镜像前缀列表。
fn mirrors_from_text(text: &str) -> Vec<String> {
    let mut mirrors = Vec::new();
    for line in text.lines() {
        let mirror = line.trim().trim_end_matches('/');
        if !mirror.is_empty() && !mirrors.iter().any(|item: &String| item == mirror) {
            mirrors.push(mirror.to_string());
        }
    }
    mirrors
}

#[derive(Serialize)]
struct ExportPreferencesFile {
    include_toc: bool,
    theme: String,
}

#[derive(Serialize)]
struct LanguagePreferencesFile {
    default_language_id: String,
}

#[derive(Serialize)]
struct ThemePreferencesFile {
    appearance_mode: String,
    light_theme_id: String,
    dark_theme_id: String,
    /// 兼容旧版本只读 `default_theme_id` 的单槽字段。
    default_theme_id: String,
}

#[derive(Serialize)]
struct StatusBarPreferencesFile {
    enabled: bool,
    show_word_count: bool,
    show_cursor_position: bool,
    show_sidebar_toggle: bool,
    show_mode_switch: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    custom_buttons: Vec<StatusBarButton>,
}

impl From<&StatusBarPreferences> for StatusBarPreferencesFile {
    /// 由运行时偏好构造文件存储形态。
    fn from(value: &StatusBarPreferences) -> Self {
        Self {
            enabled: value.enabled,
            show_word_count: value.show_word_count,
            show_cursor_position: value.show_cursor_position,
            show_sidebar_toggle: value.show_sidebar_toggle,
            show_mode_switch: value.show_mode_switch,
            custom_buttons: value.custom_buttons.clone(),
        }
    }
}

impl From<&AppPreferences> for PreferencesFile {
    /// 由应用偏好构造文件存储形态。
    fn from(value: &AppPreferences) -> Self {
        Self {
            version: PREFERENCES_FILE_VERSION,
            startup: StartupPreferencesFile {
                open: value.startup_open.as_str().into(),
            },
            language: LanguagePreferencesFile {
                default_language_id: value.default_language_id.clone(),
            },
            theme: ThemePreferencesFile {
                appearance_mode: value.appearance_mode.as_str().into(),
                light_theme_id: value.light_theme_id.clone(),
                dark_theme_id: value.dark_theme_id.clone(),
                default_theme_id: match value.appearance_mode {
                    AppearanceMode::Dark => value.dark_theme_id.clone(),
                    AppearanceMode::Light | AppearanceMode::System => value.light_theme_id.clone(),
                },
            },
            editor: EditorPreferencesFile {
                table_headers_visible: value.table_headers_visible,
                image_paste_behavior: value.image_paste_behavior.as_str().into(),
                link_update_on_move: value.link_update_on_move.as_str().into(),
                auto_save: value.auto_save,
                auto_save_delay_ms: value.auto_save_delay_ms,
            },
            export: ExportPreferencesFile {
                include_toc: value.export_include_toc,
                theme: value.export_theme.as_str().into(),
            },
            status_bar: StatusBarPreferencesFile::from(&value.status_bar),
            keybindings: normalize_shortcut_config(&value.keybindings),
            update: UpdatePreferencesFile {
                custom_mirrors: value.custom_mirrors.clone(),
                use_mirrors: value.use_mirrors,
            },
        }
    }
}

/// 偏好文件签名：`None` 表示文件不存在；`(修改时间, 长度, 内容校验和)` 用于感知外部改动。
///
/// 内容校验和取整个文件的 FNV-1a 哈希——偏好文件通常只有几 KB，读取开销可忽略，
/// 但能可靠检测同秒同长度但内容不同的外部修改。
type PreferencesSignature = Option<(SystemTime, u64, u64)>;

#[derive(Clone)]
struct CachedPreferences {
    signature: PreferencesSignature,
    value: AppPreferences,
}

/// 进程内偏好缓存，按配置文件路径隔离：多窗口共享同一份，测试临时目录互不干扰。
static PREFERENCES_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedPreferences>>> = OnceLock::new();
/// 缓存命中次数（测试观测点，用于验证重复读取不再解析磁盘）。
static PREFERENCES_CACHE_HITS: AtomicUsize = AtomicUsize::new(0);

fn preferences_cache() -> &'static Mutex<HashMap<PathBuf, CachedPreferences>> {
    PREFERENCES_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 对整个文件内容计算 FNV-1a 哈希，用于感知同秒同长度但内容不同的外部修改。
/// 文件不存在或读取失败时返回 0（与空文件一致，不影响 metadata 层面的短路）。
fn content_checksum(path: &Path) -> u64 {
    let Ok(bytes) = std::fs::read(path) else {
        return 0;
    };
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in &bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn preferences_signature(path: &Path) -> PreferencesSignature {
    let metadata = std::fs::metadata(path).ok()?;
    let mtime = metadata.modified().ok()?;
    let len = metadata.len();
    let checksum = content_checksum(path);
    Some((mtime, len, checksum))
}

fn cache_preferences(path: &Path, signature: PreferencesSignature, value: &AppPreferences) {
    if let Ok(mut cache) = preferences_cache().lock() {
        cache.insert(
            path.to_path_buf(),
            CachedPreferences {
                signature,
                value: value.clone(),
            },
        );
    }
}

/// 写盘后让缓存失效：避免同秒内 mtime 粒度相同导致读到旧值。
fn invalidate_preferences_cache(path: &Path) {
    if let Ok(mut cache) = preferences_cache().lock() {
        cache.remove(path);
    }
}

/// 读取应用偏好。
pub(crate) fn read_app_preferences() -> anyhow::Result<AppPreferences> {
    read_app_preferences_with_dirs(&InimarkConfigDirs::from_system()?)
}

/// 用指定目录集读取应用偏好。
///
/// 纯读取：配置文件损坏时返回错误而不改写文件，由调用方决定如何处理。
/// 签名未变时复用内存缓存，省掉每次读盘 + TOML 解析；写盘与外部改动都会失效。
pub(crate) fn read_app_preferences_with_dirs(
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<AppPreferences> {
    let path = dirs.app_config_file();
    let signature = preferences_signature(&path);
    if let Ok(cache) = preferences_cache().lock()
        && let Some(cached) = cache.get(&path)
        && cached.signature == signature
    {
        PREFERENCES_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(cached.value.clone());
    }

    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let value = AppPreferences::default();
            cache_preferences(&path, signature, &value);
            return Ok(value);
        }
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read '{}'", path.display()));
        }
    };
    let value = toml::from_str::<toml::Value>(&text)
        .with_context(|| format!("failed to parse '{}'", path.display()))?;
    ensure_supported_version(&path, &value)?;
    let preferences = app_preferences_from_toml_value(&value, FALLBACK_LANGUAGE_ID);
    cache_preferences(&path, signature, &preferences);
    Ok(preferences)
}

/// 校验配置文件版本高于当前程序时立即报错，避免回写默认值抹掉新版本字段。
fn ensure_supported_version(path: &std::path::Path, value: &toml::Value) -> anyhow::Result<()> {
    let version = preferences_file_version(value);
    if version > PREFERENCES_FILE_VERSION {
        anyhow::bail!(
            "configuration '{}' has version {} but this build only supports up to {}",
            path.display(),
            version,
            PREFERENCES_FILE_VERSION
        );
    }
    Ok(())
}

/// 从配置值读取格式版本，缺失时按版本 1 处理。
fn preferences_file_version(value: &toml::Value) -> u32 {
    value
        .get("version")
        .and_then(|version| version.as_integer())
        .and_then(|version| u32::try_from(version).ok())
        .unwrap_or(1)
}

/// 把损坏的配置文件备份为 `.bak`，返回备份路径。
///
/// 直接丢弃损坏配置会让用户的键位、主题与语言设置被随后写回的默认值覆盖，
/// 且原文件不可恢复；备份让用户能自行找回内容。
fn backup_damaged_preferences(path: &std::path::Path) -> anyhow::Result<PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let backup_path = path.with_file_name(format!("{file_name}.bak"));
    crate::atomic_file::copy_file(path, &backup_path)
        .with_context(|| format!("failed to back up '{}'", path.display()))?;
    Ok(backup_path)
}

/// 加载偏好，不存在时按系统语言创建。
///
/// 返回 `(偏好, 配置恢复信息)`：配置损坏并已备份重建时恢复信息为 `Some`。
pub(crate) fn load_or_create_app_preferences()
-> anyhow::Result<(AppPreferences, Option<PreferencesRecovery>)> {
    let dirs = InimarkConfigDirs::from_system()?;
    load_or_create_app_preferences_with_dirs_and_locales(&dirs, sys_locale::get_locales())
}

/// 从 TOML 值解析应用偏好。
fn app_preferences_from_toml_value(
    value: &toml::Value,
    fallback_language_id: &str,
) -> AppPreferences {
    let startup_open = value
        .get("startup")
        .and_then(|startup| startup.get("open"))
        .and_then(|open| open.as_str())
        .map(StartupOpenPreference::from_str)
        .unwrap_or(StartupOpenPreference::NewFile);
    let default_language_id = value
        .get("language")
        .and_then(|language| language.get("default_language_id"))
        .and_then(|id| id.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(fallback_language_id)
        .to_string();
    let theme_table = value.get("theme");
    let legacy_default_theme_id = theme_table
        .and_then(|theme| theme.get("default_theme_id"))
        .and_then(|id| id.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(FALLBACK_THEME_ID);
    let has_pair_fields = theme_table
        .map(|theme| {
            theme.get("light_theme_id").is_some() || theme.get("dark_theme_id").is_some()
        })
        .unwrap_or(false);
    let appearance_mode = theme_table
        .and_then(|theme| theme.get("appearance_mode"))
        .and_then(|mode| mode.as_str())
        .map(AppearanceMode::from_str)
        .unwrap_or(AppearanceMode::System);
    let (light_theme_id, dark_theme_id) = if has_pair_fields {
        let light = theme_table
            .and_then(|theme| theme.get("light_theme_id"))
            .and_then(|id| id.as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or(FALLBACK_THEME_ID)
            .to_string();
        let dark = theme_table
            .and_then(|theme| theme.get("dark_theme_id"))
            .and_then(|id| id.as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or(FALLBACK_DARK_THEME_ID)
            .to_string();
        (light, dark)
    } else if legacy_theme_id_is_dark(legacy_default_theme_id) {
        (
            FALLBACK_THEME_ID.to_string(),
            legacy_default_theme_id.to_string(),
        )
    } else {
        (
            legacy_default_theme_id.to_string(),
            FALLBACK_DARK_THEME_ID.to_string(),
        )
    };
    let default_theme_id = match appearance_mode {
        AppearanceMode::Dark => dark_theme_id.clone(),
        AppearanceMode::Light | AppearanceMode::System => light_theme_id.clone(),
    };
    let keybindings = value
        .get("keybindings")
        .and_then(|keybindings| keybindings.as_table())
        .map(|table| {
            table
                .iter()
                .filter_map(|(key, value)| {
                    let keys = value
                        .as_array()?
                        .iter()
                        .filter_map(|value| value.as_str().map(str::to_string))
                        .collect::<Vec<_>>();
                    Some((key.clone(), keys))
                })
                .collect::<BTreeMap<_, _>>()
        })
        .map(|keybindings| normalize_shortcut_config(&keybindings))
        .unwrap_or_default();

    let table_headers_visible = value
        .get("editor")
        .and_then(|editor| editor.get("table_headers_visible"))
        .and_then(|value| value.as_bool())
        .unwrap_or(true);
    let image_paste_behavior = value
        .get("editor")
        .and_then(|editor| editor.get("image_paste_behavior"))
        .and_then(|value| value.as_str())
        .map(ImagePasteBehavior::from_str)
        .unwrap_or(ImagePasteBehavior::None);
    let link_update_on_move = value
        .get("editor")
        .and_then(|editor| editor.get("link_update_on_move"))
        .and_then(|value| value.as_str())
        .map(LinkUpdateMode::from_str)
        .unwrap_or(LinkUpdateMode::Ask);
    let auto_save = value
        .get("editor")
        .and_then(|editor| editor.get("auto_save"))
        .and_then(|value| value.as_bool())
        .unwrap_or(true);
    let auto_save_delay_ms = value
        .get("editor")
        .and_then(|editor| editor.get("auto_save_delay_ms"))
        .and_then(|value| value.as_integer())
        .and_then(|n| u64::try_from(n).ok())
        .map(normalize_auto_save_delay_ms)
        .unwrap_or(AUTO_SAVE_DELAY_MS_DEFAULT);
    let mut export_include_toc = value
        .get("export")
        .and_then(|export| export.get("include_toc"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    // v1 配置的 `include_toc = true` 只是当年默认值，未必是用户主动开启；
    // 默认改为关闭时同步迁移旧配置，避免升级后导出仍凭空多出目录。
    if preferences_file_version(value) < 2 {
        export_include_toc = false;
    }
    let export_theme = value
        .get("export")
        .and_then(|export| export.get("theme"))
        .and_then(|value| value.as_str())
        .map(ExportThemeMode::from_str)
        .unwrap_or(ExportThemeMode::FollowEditor);

    let status_bar = value
        .get("status_bar")
        .map(|sb| {
            let enabled = sb.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let show_word_count = sb
                .get("show_word_count")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let show_cursor_position = sb
                .get("show_cursor_position")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let show_sidebar_toggle = sb
                .get("show_sidebar_toggle")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let show_mode_switch = sb
                .get("show_mode_switch")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let custom_buttons = sb
                .get("custom_buttons")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let id = item.get("id")?.as_str()?.to_string();
                            let label = item.get("label")?.as_str()?.to_string();
                            Some(StatusBarButton {
                                id,
                                label,
                                action_id: item
                                    .get("action_id")
                                    .and_then(|a| a.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            StatusBarPreferences {
                enabled,
                show_word_count,
                show_cursor_position,
                show_sidebar_toggle,
                show_mode_switch,
                custom_buttons,
            }
        })
        .unwrap_or_default();

    let custom_mirrors = value
        .get("update")
        .and_then(|update| update.get("custom_mirrors"))
        .and_then(|value| value.as_array())
        .map(|array| {
            array
                .iter()
                .filter_map(|item| item.as_str().map(str::trim))
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        // 旧配置没有镜像字段时按新默认值填入实测前缀，避免升级后失去回退能力。
        .unwrap_or_else(updater::recommended_mirrors);

    let use_mirrors = value
        .get("update")
        .and_then(|update| update.get("use_mirrors"))
        .and_then(|value| value.as_bool())
        .unwrap_or(true);

    AppPreferences {
        startup_open,
        default_language_id,
        appearance_mode,
        light_theme_id,
        dark_theme_id,
        default_theme_id,
        table_headers_visible,
        image_paste_behavior,
        link_update_on_move,
        auto_save,
        auto_save_delay_ms,
        export_include_toc,
        export_theme,
        keybindings,
        status_bar,
        custom_mirrors,
        use_mirrors,
    }
}

/// 读取「移动时更新链接」策略；读盘失败时回落 ask。
pub(crate) fn link_update_on_move() -> LinkUpdateMode {
    read_app_preferences()
        .map(|preferences| preferences.link_update_on_move)
        .unwrap_or(LinkUpdateMode::Ask)
}

/// 持久化「移动时更新链接」策略（ask 对话框勾选 always 时调用）。
pub(crate) fn set_link_update_on_move(mode: LinkUpdateMode) -> anyhow::Result<()> {
    update_app_preferences(|preferences| {
        preferences.link_update_on_move = mode;
    })?;
    Ok(())
}

/// 读取自动保存开关；读盘失败时回落默认开启。
pub(crate) fn auto_save_enabled() -> bool {
    read_app_preferences()
        .map(|preferences| preferences.auto_save)
        .unwrap_or(true)
}

/// 读取自动保存延迟（毫秒）；读盘失败时回落默认 900ms。
pub(crate) fn auto_save_delay_ms() -> u64 {
    read_app_preferences()
        .map(|preferences| normalize_auto_save_delay_ms(preferences.auto_save_delay_ms))
        .unwrap_or(AUTO_SAVE_DELAY_MS_DEFAULT)
}

/// 按系统语言列表推断默认语言。
fn detected_language_id_from_locales<I, S>(locales: I) -> &'static str
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    language_id_from_preferences(locales)
}

/// 用指定目录与语言列表加载或创建偏好。
///
/// 配置文件损坏或版本高于当前程序时，先备份原文件再重建默认配置，
/// 并返回恢复信息供上层告知用户；这样旧版本打开新配置也不会卡在「保存偏好设置失败」。
fn load_or_create_app_preferences_with_dirs_and_locales<I, S>(
    dirs: &InimarkConfigDirs,
    locales: I,
) -> anyhow::Result<(AppPreferences, Option<PreferencesRecovery>)>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let detected_language_id = detected_language_id_from_locales(locales);
    let path = dirs.app_config_file();
    let defaults = AppPreferences {
        default_language_id: detected_language_id.into(),
        ..AppPreferences::default()
    };
    // 启动路径原本无条件写一次配置（原子写含 sync_all），但绝大多数启动只是
    // 原样读取。只在「文件不存在 / 损坏重建 / 规范化后内容真的变化」时落盘。
    let mut needs_write = true;
    let (preferences, recovery) = match std::fs::read_to_string(&path) {
        Ok(text) => match toml::from_str::<toml::Value>(&text) {
            Ok(value) => match ensure_supported_version(&path, &value) {
                Ok(()) => {
                    let preferences = app_preferences_from_toml_value(&value, detected_language_id);
                    // 比较 TOML 值而非文本：注释、键顺序、行尾差异不该触发写盘，
                    // 但缺字段需要补默认值、旧格式需要规范化时仍然要写。
                    let canonical = toml::Value::try_from(PreferencesFile::from(&preferences))
                        .context("failed to serialize canonical preferences")?;
                    needs_write = canonical != value;
                    (preferences, None)
                }
                Err(_) => {
                    // 版本高于本构建：保留备份后按默认配置重建，避免保存偏好时反复报错。
                    let backup_path = backup_damaged_preferences(&path)?;
                    (
                        defaults,
                        Some(PreferencesRecovery {
                            damaged_path: path.clone(),
                            backup_path,
                            reason: ConfigRecoveryReason::FutureVersion,
                        }),
                    )
                }
            },
            Err(_) => {
                let backup_path = backup_damaged_preferences(&path)?;
                (
                    defaults,
                    Some(PreferencesRecovery {
                        damaged_path: path.clone(),
                        backup_path,
                        reason: ConfigRecoveryReason::Damaged,
                    }),
                )
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (defaults, None),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read '{}'", path.display()));
        }
    };
    if needs_write {
        save_app_preferences_with_dirs(&preferences, dirs)?;
    }
    Ok((preferences, recovery))
}

/// 保存应用偏好。
pub(crate) fn save_app_preferences(preferences: &AppPreferences) -> anyhow::Result<()> {
    save_app_preferences_with_dirs(preferences, &InimarkConfigDirs::from_system()?)
}

/// 用指定目录集保存应用偏好。
pub(crate) fn save_app_preferences_with_dirs(
    preferences: &AppPreferences,
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<()> {
    let path = dirs.app_config_file();
    let text = toml::to_string_pretty(&PreferencesFile::from(preferences))?;
    write_text(&path, &text).with_context(|| format!("failed to write '{}'", path.display()))?;
    // 本进程写入后立即失效，下一次读取会重新校验签名并拿到新值。
    invalidate_preferences_cache(&path);
    Ok(())
}

/// 返回首个仍存在的最近 Markdown 文件。
pub(crate) fn first_existing_recent_markdown_file() -> Option<PathBuf> {
    let recent_files = read_recent_files().ok()?;
    recent_files.into_iter().find(|path| path.is_file())
}

/// 应用配置的语言并持久化。
pub(crate) fn apply_configured_language(cx: &mut App, language_id: &str) -> anyhow::Result<bool> {
    let mut applied = false;
    let changed = cx.update_global::<I18nManager, _>(|i18n_manager, _cx| {
        let changed = i18n_manager.set_language_by_id(language_id);
        applied = changed || i18n_manager.active_language_id() == language_id;
        changed
    });
    if !applied {
        return Ok(false);
    }
    update_app_preferences(|preferences| {
        preferences.default_language_id = language_id.into();
    })?;
    Ok(changed)
}

/// 应用配置的主题并持久化（写入当前外观对应的明/暗槽）。
pub(crate) fn apply_configured_theme(cx: &mut App, theme_id: &str) -> anyhow::Result<bool> {
    let changed = crate::theme::set_theme_by_id(cx, theme_id);
    let applied = changed || crate::theme::active_theme_id(cx) == theme_id;
    if !applied {
        return Ok(false);
    }
    let system_dark = crate::theme::system_is_dark(cx);
    update_app_preferences(|preferences| {
        preferences.assign_theme_to_active_slot(theme_id, system_dark);
    })?;
    Ok(changed)
}

/// 导入主题包并应用其中首个主题。
pub(crate) fn import_theme_config_and_select(
    cx: &mut App,
    path: impl AsRef<std::path::Path>,
) -> anyhow::Result<Vec<String>> {
    let names = crate::theme::load_theme_config(cx, path)?;
    let Some(first) = names.first().cloned() else {
        anyhow::bail!("theme pack contains no themes");
    };
    apply_configured_theme(cx, &first)?;
    Ok(names)
}

/// 导入语言包并设为当前语言。
pub(crate) fn import_language_config_and_select(
    cx: &mut App,
    path: impl AsRef<std::path::Path>,
) -> anyhow::Result<String> {
    let imported_id = cx.update_global::<I18nManager, _>(|i18n_manager, _cx| {
        i18n_manager.load_language_config(path)
    })?;
    update_app_preferences(|preferences| {
        preferences.default_language_id = imported_id.clone();
    })?;
    Ok(imported_id)
}

/// 保存偏好设置窗口的修改。
#[allow(clippy::too_many_arguments)]
pub(crate) fn save_preferences_from_window(
    startup_open: StartupOpenPreference,
    appearance_mode: AppearanceMode,
    light_theme_id: &str,
    dark_theme_id: &str,
    image_paste_behavior: ImagePasteBehavior,
    link_update_on_move: LinkUpdateMode,
    auto_save: bool,
    auto_save_delay_ms: u64,
    export_include_toc: bool,
    export_theme: ExportThemeMode,
    keybindings: BTreeMap<String, Vec<String>>,
    status_bar: &StatusBarPreferences,
    custom_mirrors: &[String],
    use_mirrors: bool,
) -> anyhow::Result<AppPreferences> {
    let dirs = InimarkConfigDirs::from_system()?;
    save_preferences_from_window_with_dirs(
        startup_open,
        appearance_mode,
        light_theme_id,
        dark_theme_id,
        image_paste_behavior,
        link_update_on_move,
        auto_save,
        auto_save_delay_ms,
        export_include_toc,
        export_theme,
        keybindings,
        status_bar,
        custom_mirrors,
        use_mirrors,
        &dirs,
    )
}

/// 用指定目录集保存偏好设置窗口的修改。
#[allow(clippy::too_many_arguments)]
fn save_preferences_from_window_with_dirs(
    startup_open: StartupOpenPreference,
    appearance_mode: AppearanceMode,
    light_theme_id: &str,
    dark_theme_id: &str,
    image_paste_behavior: ImagePasteBehavior,
    link_update_on_move: LinkUpdateMode,
    auto_save: bool,
    auto_save_delay_ms: u64,
    export_include_toc: bool,
    export_theme: ExportThemeMode,
    keybindings: BTreeMap<String, Vec<String>>,
    status_bar: &StatusBarPreferences,
    custom_mirrors: &[String],
    use_mirrors: bool,
    dirs: &InimarkConfigDirs,
) -> anyhow::Result<AppPreferences> {
    let (mut preferences, _recovery) =
        load_or_create_app_preferences_with_dirs_and_locales(dirs, sys_locale::get_locales())?;
    preferences.startup_open = startup_open;
    preferences.appearance_mode = appearance_mode;
    preferences.light_theme_id = light_theme_id.into();
    preferences.dark_theme_id = dark_theme_id.into();
    preferences.sync_compat_default_theme_id_for_disk();
    preferences.image_paste_behavior = image_paste_behavior;
    preferences.link_update_on_move = link_update_on_move;
    preferences.auto_save = auto_save;
    preferences.auto_save_delay_ms = normalize_auto_save_delay_ms(auto_save_delay_ms);
    preferences.export_include_toc = export_include_toc;
    preferences.export_theme = export_theme;
    preferences.keybindings = normalize_shortcut_config(&keybindings);
    // 偏好窗口不管理自定义状态栏按钮，保留磁盘上的既有配置，避免保存其他设置时把它们清空。
    let mut status_bar = status_bar.clone();
    status_bar.custom_buttons = preferences.status_bar.custom_buttons.clone();
    preferences.status_bar = status_bar;
    preferences.custom_mirrors = custom_mirrors.to_vec();
    preferences.use_mirrors = use_mirrors;
    save_app_preferences_with_dirs(&preferences, dirs)?;
    Ok(preferences)
}

/// 更新并持久化应用偏好。
fn update_app_preferences(
    update: impl FnOnce(&mut AppPreferences),
) -> anyhow::Result<AppPreferences> {
    let (mut preferences, _recovery) = load_or_create_app_preferences()?;
    update(&mut preferences);
    save_app_preferences(&preferences)?;
    Ok(preferences)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreferencesNav {
    Editor,
    Appearance,
    Theme,
    Shortcuts,
    Libraries,
    Publish,
    Image,
    Export,
    Graph,
    Ai,
    About,
}

/// Web 对齐后的设置导航顺序（不含本轮隐藏的 Dev）。
const PREFERENCES_NAV_ORDER: &[PreferencesNav] = &[
    PreferencesNav::Editor,
    PreferencesNav::Appearance,
    PreferencesNav::Theme,
    PreferencesNav::Shortcuts,
    PreferencesNav::Libraries,
    PreferencesNav::Publish,
    PreferencesNav::Image,
    PreferencesNav::Export,
    PreferencesNav::Graph,
    PreferencesNav::Ai,
    PreferencesNav::About,
];

/// 主题页编辑态：草稿变量、取消恢复点、当前分区与字段输入。
struct ThemeEditState {
    theme_id: String,
    theme_name: String,
    draft: ThemeVariableMap,
    restore_theme_id: String,
    /// fork 已落盘但用户尚未 Save：取消时删除该自定义主题。
    forked_unsaved: bool,
    section: EditorSectionId,
    field_inputs: BTreeMap<String, Entity<InputState>>,
    preview_generation: u64,
}

/// 独立的偏好设置窗口视图。
pub(crate) struct PreferencesWindow {
    nav: PreferencesNav,
    startup_open: StartupOpenPreference,
    appearance_mode: AppearanceMode,
    light_theme_id: String,
    dark_theme_id: String,
    image_paste_behavior: ImagePasteBehavior,
    link_update_on_move: LinkUpdateMode,
    auto_save: bool,
    auto_save_delay_ms: u64,
    auto_save_delay_unit: AutoSaveDelayUnit,
    auto_save_delay_input: Entity<InputState>,
    export_include_toc: bool,
    export_theme: ExportThemeMode,
    keybindings: BTreeMap<String, Vec<String>>,
    saved_startup_open: StartupOpenPreference,
    saved_appearance_mode: AppearanceMode,
    saved_light_theme_id: String,
    saved_dark_theme_id: String,
    saved_image_paste_behavior: ImagePasteBehavior,
    saved_link_update_on_move: LinkUpdateMode,
    saved_auto_save: bool,
    saved_auto_save_delay_ms: u64,
    saved_export_include_toc: bool,
    saved_export_theme: ExportThemeMode,
    saved_keybindings: BTreeMap<String, Vec<String>>,
    theme_options: Vec<ThemeCatalogEntry>,
    focus_handle: FocusHandle,
    /// 各命令的多值录制输入状态（框架 `HotkeyListInput` 的绑定实体，录制态由组件自持）。
    hotkey_inputs: BTreeMap<ShortcutCommand, Entity<HotkeyListInputState>>,
    shortcut_error: Option<String>,
    status_bar_enabled: bool,
    status_bar_show_word_count: bool,
    status_bar_show_cursor_position: bool,
    status_bar_show_sidebar_toggle: bool,
    status_bar_show_mode_switch: bool,
    saved_status_bar_enabled: bool,
    saved_status_bar_show_word_count: bool,
    saved_status_bar_show_cursor_position: bool,
    saved_status_bar_show_sidebar_toggle: bool,
    saved_status_bar_show_mode_switch: bool,
    /// 自定义更新镜像（多行文本，每行一个前缀）及其保存基线。
    custom_mirrors_text: String,
    saved_custom_mirrors_text: String,
    /// 是否启用镜像回退（直连优先，直连失败后才用），草稿与保存基线。
    use_mirrors: bool,
    saved_use_mirrors: bool,
    /// 「检查镜像」后台探测的进度与结果。
    mirror_probe_checking: bool,
    mirror_probe_results: Vec<updater::MirrorProbe>,
    /// 设置窗口持有的镜像多行输入状态。
    mirrors_input: Entity<InputState>,
    /// 设置搜索框输入状态。
    search_input: Entity<InputState>,
    /// 当前搜索关键词（小写匹配前保持原样）。
    search_query: String,
    /// Theme 页内嵌编辑态；`None` 为列表态。
    theme_edit: Option<ThemeEditState>,
}

fn theme_id_is_builtin(id: &str) -> bool {
    id == FALLBACK_THEME_ID || id == FALLBACK_DARK_THEME_ID
}

fn editor_section_label(section: EditorSectionId) -> &'static str {
    match section {
        EditorSectionId::Body => "Body",
        EditorSectionId::Chrome => "Chrome",
        EditorSectionId::Controls => "Controls",
        EditorSectionId::CodeBlock => "Code Block",
        EditorSectionId::CodeInline => "Inline Code",
        EditorSectionId::Blockquote => "Blockquote",
        EditorSectionId::Metadata => "Metadata",
        EditorSectionId::Table => "Table",
        EditorSectionId::Tag => "Tag",
        EditorSectionId::Scrollbar => "Scrollbar",
    }
}

/// 快捷键字符串转框架值（解析失败的条目丢弃，与旧规范化语义一致）。
fn hotkey_values_from_keys(keys: &[String]) -> Vec<HotkeyValue> {
    keys.iter()
        .filter_map(|key| {
            Keystroke::parse(key)
                .ok()
                .and_then(|stroke| HotkeyValue::from_keystroke(&stroke))
        })
        .collect()
}

/// 框架值转快捷键字符串（经 `Keystroke::unparse` 规范形，可直接喂给规范化与冲突检查）。
fn hotkey_keys_from_values(values: &[HotkeyValue]) -> Vec<String> {
    values
        .iter()
        .map(|value| {
            Keystroke {
                modifiers: value.modifiers,
                key: value.key.clone(),
                key_char: None,
            }
            .unparse()
        })
        .collect()
}

impl PreferencesWindow {
    /// 从偏好与主题选项创建窗口状态。
    fn new(
        preferences: AppPreferences,
        theme_options: Vec<ThemeCatalogEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let light_theme_id = if theme_options
            .iter()
            .any(|entry| entry.id == preferences.light_theme_id)
        {
            preferences.light_theme_id.clone()
        } else {
            FALLBACK_THEME_ID.into()
        };
        let dark_theme_id = if theme_options
            .iter()
            .any(|entry| entry.id == preferences.dark_theme_id)
        {
            preferences.dark_theme_id.clone()
        } else {
            FALLBACK_DARK_THEME_ID.into()
        };
        let appearance_mode = preferences.appearance_mode;
        let startup_open = preferences.startup_open;
        let image_paste_behavior = preferences.image_paste_behavior;
        let link_update_on_move = preferences.link_update_on_move;
        let auto_save = preferences.auto_save;
        let auto_save_delay_ms = normalize_auto_save_delay_ms(preferences.auto_save_delay_ms);
        let (delay_value, auto_save_delay_unit) = auto_save_delay_to_parts(auto_save_delay_ms);
        let export_include_toc = preferences.export_include_toc;
        let export_theme = preferences.export_theme;
        let keybindings = preferences.keybindings;
        let mut hotkey_inputs = BTreeMap::new();
        for definition in shortcut_definitions() {
            let values =
                hotkey_values_from_keys(&resolved_shortcut_keys(&keybindings, definition.command));
            hotkey_inputs.insert(
                definition.command,
                cx.new(|cx| HotkeyListInputState::with_hotkeys(cx, values)),
            );
        }
        // 输入状态与偏好窗口同生命周期，页面切换时保留尚未保存的编辑内容。
        let mirrors_input = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .submit_on_enter(false)
                .default_value(preferences.custom_mirrors.join("\n"))
        });
        // 镜像文本在失焦时落盘，需要 Window。
        cx.subscribe_in(&mirrors_input, window, Self::on_mirrors_input_change)
            .detach();
        let auto_save_delay_input = cx.new(|cx| {
            InputState::new(window, cx)
                .submit_on_enter(false)
                .default_value(delay_value.to_string())
        });
        // 失焦回写规范值需要 Window，用 subscribe_in。
        cx.subscribe_in(
            &auto_save_delay_input,
            window,
            Self::on_auto_save_delay_input_change,
        )
        .detach();
        let search_placeholder = cx
            .global::<I18nManager>()
            .snapshot()
            .t("pref_search_placeholder", &[]);
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .submit_on_enter(true)
                .placeholder(search_placeholder)
        });
        cx.subscribe_in(&search_input, window, Self::on_search_input_change)
            .detach();
        Self {
            nav: PreferencesNav::Editor,
            startup_open,
            appearance_mode,
            light_theme_id: light_theme_id.clone(),
            dark_theme_id: dark_theme_id.clone(),
            image_paste_behavior,
            link_update_on_move,
            auto_save,
            auto_save_delay_ms,
            auto_save_delay_unit,
            auto_save_delay_input,
            export_include_toc,
            export_theme,
            keybindings: keybindings.clone(),
            saved_startup_open: startup_open,
            saved_appearance_mode: appearance_mode,
            saved_light_theme_id: light_theme_id,
            saved_dark_theme_id: dark_theme_id,
            saved_image_paste_behavior: image_paste_behavior,
            saved_link_update_on_move: link_update_on_move,
            saved_auto_save: auto_save,
            saved_auto_save_delay_ms: auto_save_delay_ms,
            saved_export_include_toc: export_include_toc,
            saved_export_theme: export_theme,
            saved_keybindings: keybindings,
            theme_options,
            focus_handle: cx.focus_handle(),
            hotkey_inputs,
            shortcut_error: None,
            status_bar_enabled: preferences.status_bar.enabled,
            status_bar_show_word_count: preferences.status_bar.show_word_count,
            status_bar_show_cursor_position: preferences.status_bar.show_cursor_position,
            status_bar_show_sidebar_toggle: preferences.status_bar.show_sidebar_toggle,
            status_bar_show_mode_switch: preferences.status_bar.show_mode_switch,
            saved_status_bar_enabled: preferences.status_bar.enabled,
            saved_status_bar_show_word_count: preferences.status_bar.show_word_count,
            saved_status_bar_show_cursor_position: preferences.status_bar.show_cursor_position,
            saved_status_bar_show_sidebar_toggle: preferences.status_bar.show_sidebar_toggle,
            saved_status_bar_show_mode_switch: preferences.status_bar.show_mode_switch,
            custom_mirrors_text: preferences.custom_mirrors.join("\n"),
            saved_custom_mirrors_text: preferences.custom_mirrors.join("\n"),
            use_mirrors: preferences.use_mirrors,
            saved_use_mirrors: preferences.use_mirrors,
            mirror_probe_checking: false,
            mirror_probe_results: Vec::new(),
            mirrors_input,
            search_input,
            search_query: String::new(),
            theme_edit: None,
        }
    }

    /// 当前外观模式下选中的主题 id（用于既有下拉框）。
    fn selected_theme_id(&self, cx: &App) -> &str {
        resolved_theme_id(
            self.appearance_mode,
            &self.light_theme_id,
            &self.dark_theme_id,
            crate::theme::system_is_dark(cx),
        )
    }

    /// 把主题写入当前外观对应槽。
    fn assign_selected_theme(&mut self, theme_id: String, cx: &App) {
        if self
            .appearance_mode
            .resolves_dark(crate::theme::system_is_dark(cx))
        {
            self.dark_theme_id = theme_id;
        } else {
            self.light_theme_id = theme_id;
        }
    }

    /// 判断草稿相对已保存值是否有未保存修改。
    fn has_unsaved_changes(&self) -> bool {
        self.startup_open != self.saved_startup_open
            || self.appearance_mode != self.saved_appearance_mode
            || self.light_theme_id != self.saved_light_theme_id
            || self.dark_theme_id != self.saved_dark_theme_id
            || self.image_paste_behavior != self.saved_image_paste_behavior
            || self.link_update_on_move != self.saved_link_update_on_move
            || self.auto_save != self.saved_auto_save
            || self.auto_save_delay_ms != self.saved_auto_save_delay_ms
            || self.export_include_toc != self.saved_export_include_toc
            || self.export_theme != self.saved_export_theme
            || normalize_shortcut_config(&self.keybindings)
                != normalize_shortcut_config(&self.saved_keybindings)
            || self.status_bar_enabled != self.saved_status_bar_enabled
            || self.status_bar_show_word_count != self.saved_status_bar_show_word_count
            || self.status_bar_show_cursor_position != self.saved_status_bar_show_cursor_position
            || self.status_bar_show_sidebar_toggle != self.saved_status_bar_show_sidebar_toggle
            || self.status_bar_show_mode_switch != self.saved_status_bar_show_mode_switch
            || self.custom_mirrors_text != self.saved_custom_mirrors_text
            || self.use_mirrors != self.saved_use_mirrors
    }

    /// 停止全部快捷键录制（切换偏好页时调用，避免后台残留录制态）。
    fn stop_all_hotkey_recordings(&mut self, cx: &mut Context<Self>) {
        for state in self.hotkey_inputs.values() {
            state.update(cx, |state, cx| {
                if state.is_recording() {
                    state.stop_recording(cx);
                }
            });
        }
    }

    /// 切换设置分区；离开 Shortcuts 时停止录制。
    fn set_nav(&mut self, nav: PreferencesNav, cx: &mut Context<Self>) {
        if nav != PreferencesNav::Shortcuts {
            self.stop_all_hotkey_recordings(cx);
        } else {
            self.shortcut_error = None;
        }
        self.nav = nav;
        cx.notify();
    }

    /// 取消修改并关闭偏好窗口（无底栏后保留给测试/兼容调用）。
    #[allow(dead_code)]
    fn cancel(&mut self, _: &ClickEvent, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    #[cfg(target_os = "windows")]
    fn set_default_markdown_app(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let i18n = cx.global::<I18nManager>().snapshot();
        let result = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|path| {
                crate::windows_integration::register_markdown_application(
                    &path,
                    &i18n.t("message_markdown_document", &[]),
                )
            });
        match result {
            Ok(()) => cx.open_url(crate::windows_integration::DEFAULT_APPS_URI),
            Err(error) => {
                let title = i18n.t("message_file_association_failed", &[]);
                let detail = format!("{error:#}");
                let ok = i18n.t("dialog_ok", &[]);
                let prompt = window.prompt(
                    PromptLevel::Critical,
                    &title,
                    Some(&detail),
                    &[ok.as_str()],
                    cx,
                );
                cx.spawn(async move |_, _| {
                    let _ = prompt.await;
                })
                .detach();
            }
        }
    }

    /// 把「用 Inimark 打开」登记到资源管理器右键菜单。
    #[cfg(target_os = "windows")]
    fn add_explorer_context_menu(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let i18n = cx.global::<I18nManager>().snapshot();
        let result = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|path| {
                crate::windows_integration::register_explorer_context_menu(
                    &path,
                    &i18n.t("context_open_with_inimark", &[]),
                )
            });
        let (title, detail, level) = match result {
            Ok(()) => (
                i18n.t("message_context_menu_added", &[]),
                i18n.t("message_context_menu_added_detail", &[]),
                PromptLevel::Info,
            ),
            Err(error) => (
                i18n.t("message_file_association_failed", &[]),
                format!("{error:#}"),
                PromptLevel::Critical,
            ),
        };
        let ok = i18n.t("dialog_ok", &[]);
        let prompt = window.prompt(level, &title, Some(&detail), &[ok.as_str()], cx);
        cx.spawn(async move |_, _| {
            let _ = prompt.await;
        })
        .detach();
    }

    /// 保存草稿偏好并应用到全局（保留给测试与兼容路径）。
    #[allow(dead_code)]
    fn save(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.persist_live(Some(window), cx);
    }

    /// 即时落盘并应用当前草稿；失败时若有窗口则沿用原 Save 提示。
    ///
    /// 运行时副作用（主题/键位/`refresh_windows`）延后到当前副作用周期结束，
    /// 避免在输入派发（`on_input`）仍占用 App 可变借用时又触发 hover/move/activate 重入崩溃。
    fn persist_live(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if !self.has_unsaved_changes() {
            return;
        }

        let preferences = match save_preferences_from_window(
            self.startup_open,
            self.appearance_mode,
            &self.light_theme_id,
            &self.dark_theme_id,
            self.image_paste_behavior,
            self.link_update_on_move,
            self.auto_save,
            self.auto_save_delay_ms,
            self.export_include_toc,
            self.export_theme,
            self.keybindings.clone(),
            &StatusBarPreferences {
                enabled: self.status_bar_enabled,
                show_word_count: self.status_bar_show_word_count,
                show_cursor_position: self.status_bar_show_cursor_position,
                show_sidebar_toggle: self.status_bar_show_sidebar_toggle,
                show_mode_switch: self.status_bar_show_mode_switch,
                custom_buttons: Vec::new(),
            },
            &mirrors_from_text(self.mirrors_input.read(cx).value().as_ref()),
            self.use_mirrors,
        ) {
            Ok(preferences) => preferences,
            Err(err) => {
                let Some(window) = window else {
                    return;
                };
                // 取保存失败弹窗文案（借用及时释放，避免与后续弹窗的可变借用冲突）。
                let (ok, title) = {
                    let i18n = cx.global::<I18nManager>().snapshot();
                    (
                        i18n.t("dialog_ok", &[]),
                        i18n.t("message_save_preferences_failed", &[]),
                    )
                };
                // 对话框 future 必须轮询才会弹出：转交后台任务等待用户响应。
                let title = title.clone();
                let detail = err.to_string();
                let ok = ok.clone();
                let buttons = [ok.as_str()];
                let prompt =
                    window.prompt(PromptLevel::Critical, &title, Some(&detail), &buttons, cx);
                cx.spawn(async move |_, _| {
                    let _ = prompt.await;
                })
                .detach();
                return;
            }
        };

        // sync 前记下旧主题/键位，供 defer 判断是否需要重装绑定。
        let theme_before = resolved_theme_id(
            self.saved_appearance_mode,
            &self.saved_light_theme_id,
            &self.saved_dark_theme_id,
            crate::theme::system_is_dark(cx),
        )
        .to_string();
        let keys_before = self.saved_keybindings.clone();
        // 写盘成功后立刻对齐草稿基线，避免延后 apply 前重复 persist。
        self.sync_saved_baselines();
        // Switch 点击时会把内部 state 设回旧 `checked`，必须本帧 notify 才能用新草稿重绘。
        cx.notify();
        let entity = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = entity.update(cx, |this, cx| {
                this.apply_runtime_preferences(&preferences, &theme_before, &keys_before, cx);
            });
        });
    }

    /// 把当前草稿字段同步为已保存基线（不碰主题/键位/刷新）。
    fn sync_saved_baselines(&mut self) {
        self.saved_startup_open = self.startup_open;
        self.saved_appearance_mode = self.appearance_mode;
        self.saved_light_theme_id = self.light_theme_id.clone();
        self.saved_dark_theme_id = self.dark_theme_id.clone();
        self.saved_image_paste_behavior = self.image_paste_behavior;
        self.saved_link_update_on_move = self.link_update_on_move;
        self.saved_auto_save = self.auto_save;
        self.saved_auto_save_delay_ms = self.auto_save_delay_ms;
        self.saved_export_include_toc = self.export_include_toc;
        self.saved_export_theme = self.export_theme;
        self.saved_keybindings = normalize_shortcut_config(&self.keybindings);
        self.saved_status_bar_enabled = self.status_bar_enabled;
        self.saved_status_bar_show_word_count = self.status_bar_show_word_count;
        self.saved_status_bar_show_cursor_position = self.status_bar_show_cursor_position;
        self.saved_status_bar_show_sidebar_toggle = self.status_bar_show_sidebar_toggle;
        self.saved_status_bar_show_mode_switch = self.status_bar_show_mode_switch;
        self.saved_custom_mirrors_text = self.custom_mirrors_text.clone();
        self.saved_use_mirrors = self.use_mirrors;
    }

    /// 将已落盘偏好应用到主题、键位与状态栏（不含激活窗口）。
    ///
    /// `theme_before` / `keys_before` 为本次变更前的已保存值，用于跳过无谓的键位重装。
    fn apply_runtime_preferences(
        &mut self,
        preferences: &AppPreferences,
        theme_before: &str,
        keys_before: &BTreeMap<String, Vec<String>>,
        cx: &mut Context<Self>,
    ) {
        let system_dark = crate::theme::system_is_dark(cx);
        let active_theme_id = preferences.active_theme_id(system_dark).to_string();
        let theme_changed = theme_before != active_theme_id.as_str();
        if theme_changed && !crate::theme::set_theme_by_id(cx, &active_theme_id) {
            crate::theme::set_theme_by_id(cx, FALLBACK_THEME_ID);
        }

        let keys_changed = normalize_shortcut_config(&preferences.keybindings)
            != normalize_shortcut_config(keys_before);
        if theme_changed || keys_changed {
            // 清空会连带移除输入框/树等框架绑定，重装时一并恢复。
            cx.clear_key_bindings();
            rgpui::input_ui::init(cx);
            rgpui::tree::init(cx);
            install_keybindings(cx, &preferences.keybindings);
            crate::app_menu::install_menus(cx);
        }

        cx.update_global::<EditorSettings, _>(|settings, _cx| {
            settings.status_bar_settings.status_bar_enabled = preferences.status_bar.enabled;
            settings.status_bar_settings.status_bar_show_word_count =
                preferences.status_bar.show_word_count;
            settings.status_bar_settings.status_bar_show_cursor_position =
                preferences.status_bar.show_cursor_position;
            settings.status_bar_settings.status_bar_show_sidebar_toggle =
                preferences.status_bar.show_sidebar_toggle;
            settings.status_bar_settings.status_bar_show_mode_switch =
                preferences.status_bar.show_mode_switch;
            settings.custom_mirrors = preferences.custom_mirrors.clone();
            settings.use_mirrors = preferences.use_mirrors;
        });
        // 主窗口状态栏等读全局快照；偏好窗 Switch 已靠前面的 notify 更新。
        cx.refresh_windows();
        cx.notify();
    }

    /// 将已保存偏好应用到主题、键位与状态栏（测试与显式 apply 路径）。
    #[allow(dead_code)]
    fn apply_saved_preferences(
        &mut self,
        preferences: AppPreferences,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let theme_before = crate::theme::active_theme_id(cx);
        let keys_before = self.saved_keybindings.clone();
        self.apply_runtime_preferences(&preferences, &theme_before, &keys_before, cx);
        // 仅显式 apply（非输入回调内的即时路径）才激活/聚焦窗口。
        if let Some(window) = window {
            window.activate_window();
            self.focus_handle.focus(window, cx);
        }
        self.sync_saved_baselines();
        cx.notify();
    }

    /// 构造左侧图标+标签导航行（宽约 220）。
    fn nav_item(
        &self,
        id: &'static str,
        icon: IconName,
        label: String,
        selected: bool,
        nav: PreferencesNav,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let button = Button::new(id)
            .icon(icon)
            .label(label)
            .w_full()
            .justify_start()
            .on_click(cx.listener(move |this, _, _, cx| this.set_nav(nav, cx)));
        if selected {
            button.primary()
        } else {
            button.ghost()
        }
    }

    /// 设置页外壳：内容从顶部开始排布，窗口较矮时可滚动。
    fn settings_page(id: &'static str, content: impl IntoElement) -> AnyElement {
        div()
            .id(id)
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(content)
            .into_any_element()
    }

    /// 设置行：左侧标签、右侧控件，整行撑满内容区。
    fn setting_row(label: &str, control: impl IntoElement, theme: &Theme) -> Div {
        let t = &ThemeTypography::DEFAULT;
        div()
            .w_full()
            .min_h(px(34.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(t.dialog_body_size))
                    .text_color(theme.foreground)
                    .child(SharedString::from(label.to_string())),
            )
            .child(control)
    }

    /// 渲染启动选项页（下拉框由框架 `Select` 组件承载）。
    fn render_startup_page(
        &self,
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = [
            StartupOpenPreference::NewFile,
            StartupOpenPreference::LastOpenedFile,
        ];
        let labels: Vec<SharedString> = options
            .iter()
            .map(|option| {
                let text = match option {
                    StartupOpenPreference::NewFile => i18n.t("pref_startup_new_file", &[]),
                    StartupOpenPreference::LastOpenedFile => {
                        i18n.t("pref_startup_last_opened", &[])
                    }
                };
                SharedString::from(text)
            })
            .collect();
        let selected = options
            .iter()
            .position(|option| *option == self.startup_open);
        let entity = cx.entity();
        let select = Select::new(labels)
            .id("preferences-startup-dropdown")
            .selected(selected)
            .w(px(280.0))
            .on_change(move |ix, _, _, cx| {
                if let Some(option) = options.get(ix).copied() {
                    let _ = entity.downgrade().update_in(cx, |this, window, cx| {
                        this.startup_open = option;
                        this.persist_live(Some(window), cx);
                    });
                }
            });
        let link_options = [
            LinkUpdateMode::Ask,
            LinkUpdateMode::Always,
            LinkUpdateMode::Never,
        ];
        let link_labels: Vec<SharedString> = link_options
            .iter()
            .map(|mode| SharedString::from(Self::link_update_mode_label(*mode, i18n)))
            .collect();
        let link_selected = link_options
            .iter()
            .position(|mode| *mode == self.link_update_on_move);
        let link_entity = cx.entity();
        let link_select = Select::new(link_labels)
            .id("preferences-link-update-dropdown")
            .selected(link_selected)
            .w(px(280.0))
            .on_change(move |ix, _, _, cx| {
                if let Some(mode) = link_options.get(ix).copied() {
                    let _ = link_entity.downgrade().update_in(cx, |this, window, cx| {
                        this.link_update_on_move = mode;
                        this.persist_live(Some(window), cx);
                    });
                }
            });
        let accent = theme.button_primary;
        let auto_save_entity = cx.entity();
        let auto_save = self.auto_save;
        let auto_save_toggle =
            Switch::new(ElementId::Name("preferences-toggle-auto-save".into()))
                .checked(auto_save)
                .color(accent)
                .on_change(move |new_checked: bool, _, cx| {
                    let value = new_checked;
                    let _ = auto_save_entity.downgrade().update_in(cx, |this, window, cx| {
                        this.auto_save = value;
                        this.persist_live(Some(window), cx);
                    });
                });
        let delay_units = [
            AutoSaveDelayUnit::Seconds,
            AutoSaveDelayUnit::Minutes,
            AutoSaveDelayUnit::Hours,
        ];
        let delay_unit_labels: Vec<SharedString> = delay_units
            .iter()
            .map(|unit| SharedString::from(Self::auto_save_delay_unit_label(*unit, i18n)))
            .collect();
        let delay_unit_selected = delay_units
            .iter()
            .position(|unit| *unit == self.auto_save_delay_unit);
        let delay_entity = cx.entity();
        let delay_unit_select = Select::new(delay_unit_labels)
            .id("preferences-auto-save-delay-unit")
            .selected(delay_unit_selected)
            .w(px(100.0))
            .on_change(move |ix, _, window, cx| {
                if let Some(unit) = delay_units.get(ix).copied() {
                    let sync_to = delay_entity.update(cx, |this, cx| {
                        this.auto_save_delay_unit = unit;
                        let text = this.auto_save_delay_input.read(cx).value().to_string();
                        let mut sync_to = None;
                        if let Ok(value) = text.trim().parse::<u64>() {
                            let ms = auto_save_delay_from_parts(value, unit);
                            if this.auto_save_delay_ms != ms {
                                this.auto_save_delay_ms = ms;
                            }
                            if value.checked_mul(unit.factor_ms()) != Some(ms) {
                                let (canonical, resolved) = auto_save_delay_to_parts(ms);
                                this.auto_save_delay_unit = resolved;
                                if text.trim() != canonical.to_string() {
                                    sync_to = Some(canonical.to_string());
                                }
                            }
                        }
                        sync_to
                    });
                    if let Some(text) = sync_to {
                        delay_entity.update(cx, |this, cx| {
                            this.auto_save_delay_input.update(cx, |input, cx| {
                                input.set_value(text, window, cx);
                            });
                        });
                    }
                    let _ = delay_entity.downgrade().update_in(cx, |this, window, cx| {
                        this.persist_live(Some(window), cx);
                    });
                }
            });
        let delay_controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(div().w(px(100.0)).child(Input::new(&self.auto_save_delay_input)))
            .child(delay_unit_select);
        let page = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(Self::setting_row(
                &i18n.t("pref_startup_label", &[]),
                select,
                theme,
            ))
            .child(Self::setting_row(
                &i18n.t("pref_auto_save", &[]),
                auto_save_toggle,
                theme,
            ))
            .child(Self::setting_row(
                &i18n.t("pref_auto_save_delay", &[]),
                delay_controls,
                theme,
            ))
            .child(Self::setting_row(
                &i18n.t("pref_link_update_on_move", &[]),
                link_select,
                theme,
            ));
        #[cfg(target_os = "windows")]
        let page = page
            .child(Self::setting_row(
                &i18n.t("pref_context_menu", &[]),
                Button::new("preferences-context-menu")
                    .label(i18n.t("pref_context_menu_button", &[]))
                    .w(px(280.0))
                    .secondary()
                    .on_click(cx.listener(Self::add_explorer_context_menu)),
                theme,
            ))
            .child(Self::setting_row(
                &i18n.t("pref_file_association", &[]),
                Button::new("preferences-file-association")
                    .label(i18n.t("pref_file_association_button", &[]))
                    .w(px(280.0))
                    .secondary()
                    .on_click(cx.listener(Self::set_default_markdown_app)),
                theme,
            ))
            .child(
                div()
                    .w_full()
                    .text_size(px(ThemeTypography::DEFAULT.dialog_body_size))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("pref_file_association_hint", &[])),
            );
        Self::settings_page("preferences-page-editor", page)
    }

    /// 渲染主题页：列表态（外观 + 卡片 + 导入导出）或内嵌编辑态。
    fn render_theme_page(
        &self,
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.theme_edit.is_some() {
            return self.render_theme_edit_page(theme, i18n, cx);
        }
        self.render_theme_list_page(theme, i18n, cx)
    }

    /// Theme 列表态：外观模式、主题卡片、导入/导出。
    fn render_theme_list_page(
        &self,
        theme: &Theme,
        _i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let d = ThemeDimensions::get(cx);
        let t = &ThemeTypography::DEFAULT;
        let selected_id = self.selected_theme_id(cx).to_string();
        let system_dark = crate::theme::system_is_dark(cx);

        let appearance_row = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .text_size(px(t.dialog_body_size))
                    .text_color(theme.foreground)
                    .child("Appearance"),
            )
            .child(
                div()
                    .flex()
                    .gap(px(d.dialog_button_gap))
                    .child(self.appearance_mode_button(
                        "pref-appearance-light",
                        "Light",
                        AppearanceMode::Light,
                        theme,
                        cx,
                    ))
                    .child(self.appearance_mode_button(
                        "pref-appearance-dark",
                        "Dark",
                        AppearanceMode::Dark,
                        theme,
                        cx,
                    ))
                    .child(self.appearance_mode_button(
                        "pref-appearance-system",
                        "System",
                        AppearanceMode::System,
                        theme,
                        cx,
                    )),
            );

        let mut cards = div()
            .id("preferences-theme-cards")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(d.dialog_gap));

        for entry in &self.theme_options {
            let id = entry.id.clone();
            let name = entry.name.clone();
            let selected = id == selected_id;
            let builtin = theme_id_is_builtin(&id);
            let swatches = crate::theme::preview_swatches(cx, &id);
            let entity = cx.entity();
            let card_id = format!("preferences-theme-card-{id}");

            let mut actions = div().flex().gap(px(d.dialog_button_gap));
            if builtin {
                let fork_source = id.clone();
                let fork_name = format!("{name} Copy");
                actions = actions.child(
                    Button::new(format!("pref-theme-edit-{id}"))
                        .label("Edit")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.enter_theme_edit_fork(&fork_source, &fork_name, window, cx);
                        })),
                );
            } else {
                let edit_id = id.clone();
                let delete_id = id.clone();
                actions = actions
                    .child(
                        Button::new(format!("pref-theme-edit-{id}"))
                            .label("Edit")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.enter_theme_edit_existing(&edit_id, window, cx);
                            })),
                    )
                    .child(
                        Button::new(format!("pref-theme-delete-{id}"))
                            .label("Delete")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.delete_theme_card(&delete_id, window, cx);
                            })),
                    );
            }

            let select_id = id.clone();
            let select_hit = div()
                .id(SharedString::from(format!("preferences-theme-select-{id}")))
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .cursor_pointer()
                .on_click({
                    let entity = entity.clone();
                    move |_, _, cx| {
                        let theme_id = select_id.clone();
                        let _ = entity.downgrade().update_in(cx, |this, window, cx| {
                            this.assign_selected_theme(theme_id, cx);
                            this.persist_live(Some(window), cx);
                        });
                    }
                })
                .child(
                    div()
                        .text_size(px(t.dialog_body_size))
                        .font_weight(t.dialog_button_weight)
                        .text_color(theme.foreground)
                        .child(name),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .children(swatches.into_iter().enumerate().map(|(ix, raw)| {
                            let color = parse_css_color(&raw).unwrap_or(theme.background);
                            div()
                                .id(SharedString::from(format!(
                                    "pref-theme-swatch-{id}-{ix}"
                                )))
                                .w(px(28.0))
                                .h(px(18.0))
                                .rounded(px(4.0))
                                .border(px(1.0))
                                .border_color(theme.border)
                                .bg(color)
                        })),
                );

            cards = cards.child(
                div()
                    .id(SharedString::from(card_id))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(10.0))
                    .rounded(px(d.dialog_radius))
                    .border(px(if selected {
                        d.dialog_border_width.max(2.0)
                    } else {
                        d.dialog_border_width
                    }))
                    .border_color(if selected {
                        theme.button_primary
                    } else {
                        theme.border
                    })
                    .bg(theme.background)
                    .hover(|this| this.bg(theme.button_secondary_hover))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(8.0))
                            .child(select_hit)
                            .child(actions),
                    ),
            );
        }

        let entity = cx.entity();
        let bottom = div()
            .w_full()
            .flex()
            .gap(px(d.dialog_button_gap))
            .child(
                Button::new("pref-theme-import")
                    .label("Import")
                    .on_click({
                        let entity = entity.clone();
                        move |_, _, cx| {
                            let _ = entity.downgrade().update_in(cx, |this, window, cx| {
                                this.import_themes_from_prompt(window, cx);
                            });
                        }
                    }),
            )
            .child(
                Button::new("pref-theme-export")
                    .label("Export")
                    .on_click({
                        let entity = entity.clone();
                        move |_, _, cx| {
                            let _ = entity.downgrade().update_in(cx, |this, window, cx| {
                                this.export_themes_via_prompt(window, cx);
                            });
                        }
                    }),
            );

        let _ = system_dark; // reserved for future dual-slot badges
        Self::settings_page(
            "preferences-page-theme",
            div()
                .flex()
                .flex_col()
                .gap(px(d.dialog_gap))
                .child(appearance_row)
                .child(
                    div()
                        .text_size(px(t.dialog_body_size))
                        .font_weight(t.dialog_button_weight)
                        .text_color(theme.foreground)
                        .child("Themes"),
                )
                .child(cards)
                .child(bottom),
        )
    }

    fn appearance_mode_button(
        &self,
        id: &'static str,
        label: &'static str,
        mode: AppearanceMode,
        _theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.appearance_mode == mode;
        let button = Button::new(id).label(label).on_click(cx.listener(
            move |this, _, window, cx| {
                this.appearance_mode = mode;
                this.persist_live(Some(window), cx);
            },
        ));
        if selected {
            button.primary()
        } else {
            button
        }
    }

    /// Theme 编辑态：分区切换 + 字段（色块/尺寸）+ Back/Save。
    fn render_theme_edit_page(
        &self,
        theme: &Theme,
        _i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(edit) = self.theme_edit.as_ref() else {
            return self.render_theme_list_page(theme, _i18n, cx);
        };
        let d = ThemeDimensions::get(cx);
        let t = &ThemeTypography::DEFAULT;
        let theme_name = edit.theme_name.clone();
        let current_section = edit.section;

        let header = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .gap(px(d.dialog_button_gap))
                    .child(
                        Button::new("pref-theme-edit-back")
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_theme_edit(window, cx);
                            })),
                    )
                    .child(
                        Button::new("pref-theme-edit-save")
                            .label("Save")
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_theme_edit(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(t.dialog_body_size))
                    .font_weight(t.dialog_button_weight)
                    .text_color(theme.foreground)
                    .child(format!("Editing: {theme_name}")),
            );

        let mut section_tabs = div()
            .id("pref-theme-section-tabs")
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(4.0));
        for section in EDITOR_SECTIONS {
            let selected = *section == current_section;
            let section = *section;
            let tab = Button::new(format!("pref-theme-section-{}", section.as_str()))
                .label(editor_section_label(section))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_theme_edit_section(section, window, cx);
                }));
            section_tabs = section_tabs.child(if selected { tab.primary() } else { tab });
        }

        let mut fields_col = div()
            .id("pref-theme-edit-fields")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0));

        for field in fields_for_section(current_section) {
            let raw = edit
                .draft
                .get_raw(field.name)
                .unwrap_or("")
                .to_string();
            let input = edit.field_inputs.get(field.name);
            let mut row = div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(140.0))
                        .flex_shrink_0()
                        .text_size(px(t.dialog_body_size))
                        .text_color(theme.foreground)
                        .child(field.label),
                );

            if field.kind == EditorFieldKind::Color {
                let color = parse_css_color(&raw).unwrap_or(theme.background);
                row = row.child(
                    div()
                        .id(SharedString::from(format!(
                            "pref-theme-field-swatch-{}",
                            field.name
                        )))
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(4.0))
                        .border(px(1.0))
                        .border_color(theme.border)
                        .bg(color),
                );
            }

            if let Some(input) = input {
                row = row.child(div().flex_1().child(Input::new(input)));
            } else {
                row = row.child(
                    div()
                        .flex_1()
                        .text_size(px(t.dialog_body_size * 0.85))
                        .text_color(theme.muted_foreground)
                        .child(raw),
                );
            }
            fields_col = fields_col.child(row);
        }

        Self::settings_page(
            "preferences-page-theme-edit",
            div()
                .flex()
                .flex_col()
                .gap(px(d.dialog_gap))
                .child(header)
                .child(section_tabs)
                .child(fields_col),
        )
    }

    /// 为当前编辑分区重建字段 Input（约一节字段量，避免一次挂 55 个）。
    fn rebuild_theme_field_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (section, draft) = {
            let Some(edit) = self.theme_edit.as_mut() else {
                return;
            };
            edit.field_inputs.clear();
            (edit.section, edit.draft.clone())
        };

        let mut inputs = BTreeMap::new();
        for field in fields_for_section(section) {
            let value = draft.get_raw(field.name).unwrap_or("").to_string();
            let var_name = field.name.to_string();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .submit_on_enter(false)
                    .default_value(value)
            });
            let var_for_sub = var_name.clone();
            cx.subscribe_in(&input, window, move |this, input, event, _window, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let text = input.read(cx).value().to_string();
                let Some(edit) = this.theme_edit.as_mut() else {
                    return;
                };
                edit.draft.set(var_for_sub.clone(), text);
                this.schedule_theme_preview(cx);
            })
            .detach();
            inputs.insert(var_name, input);
        }

        if let Some(edit) = self.theme_edit.as_mut() {
            edit.field_inputs = inputs;
        }
    }

    fn set_theme_edit_section(
        &mut self,
        section: EditorSectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = self.theme_edit.as_mut() else {
            return;
        };
        if edit.section == section {
            return;
        }
        edit.section = section;
        self.rebuild_theme_field_inputs(window, cx);
        cx.notify();
    }

    fn schedule_theme_preview(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.theme_edit.as_mut() else {
            return;
        };
        edit.preview_generation = edit.preview_generation.wrapping_add(1);
        let generation = edit.preview_generation;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            let _ = weak.update(cx, |this, cx| {
                let Some(edit) = this.theme_edit.as_ref() else {
                    return;
                };
                if edit.preview_generation != generation {
                    return;
                }
                let id = edit.theme_id.clone();
                let draft = edit.draft.clone();
                crate::theme::apply_preview_variables(cx, &id, draft);
                cx.notify();
            });
        })
        .detach();
    }

    fn begin_theme_edit(
        &mut self,
        theme_id: String,
        theme_name: String,
        restore_theme_id: String,
        forked_unsaved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = crate::theme::set_theme_by_id(cx, &theme_id);
        let draft = ActiveThemeState::try_get(cx)
            .map(|state| state.variables.clone())
            .unwrap_or_else(ThemeVariableMap::builtin_light);
        self.theme_edit = Some(ThemeEditState {
            theme_id,
            theme_name,
            draft,
            restore_theme_id,
            forked_unsaved,
            section: EditorSectionId::Body,
            field_inputs: BTreeMap::new(),
            preview_generation: 0,
        });
        self.rebuild_theme_field_inputs(window, cx);
        cx.notify();
    }

    fn enter_theme_edit_fork(
        &mut self,
        source_id: &str,
        desired_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let restore = self.selected_theme_id(cx).to_string();
        match crate::theme::fork_theme_from(cx, source_id, desired_name) {
            Ok(new_id) => {
                self.theme_options = crate::theme::available_theme_catalog(cx);
                let name = new_id.clone();
                self.begin_theme_edit(new_id, name, restore, true, window, cx);
            }
            Err(err) => {
                self.prompt_theme_error("Fork theme failed", &err.to_string(), window, cx);
            }
        }
    }

    fn enter_theme_edit_existing(
        &mut self,
        theme_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let restore = self.selected_theme_id(cx).to_string();
        let name = self
            .theme_options
            .iter()
            .find(|entry| entry.id == theme_id)
            .map(|entry| entry.name.clone())
            .unwrap_or_else(|| theme_id.to_string());
        self.begin_theme_edit(
            theme_id.to_string(),
            name,
            restore,
            false,
            window,
            cx,
        );
    }

    fn cancel_theme_edit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.theme_edit.take() else {
            return;
        };
        if edit.forked_unsaved {
            let _ = crate::theme::delete_custom_theme(cx, &edit.theme_id);
        }
        let _ = crate::theme::set_theme_by_id(cx, &edit.restore_theme_id);
        self.theme_options = crate::theme::available_theme_catalog(cx);
        cx.refresh_windows();
        cx.notify();
    }

    fn save_theme_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.theme_edit.take() else {
            return;
        };
        if let Err(err) =
            crate::theme::save_custom_theme_variables(cx, &edit.theme_id, edit.draft.clone())
        {
            // 保存失败时把编辑态放回，避免丢草稿。
            self.theme_edit = Some(edit);
            self.prompt_theme_error("Save theme failed", &err.to_string(), window, cx);
            return;
        }
        let _ = crate::theme::set_theme_by_id(cx, &edit.theme_id);
        self.assign_selected_theme(edit.theme_id.clone(), cx);
        self.theme_options = crate::theme::available_theme_catalog(cx);
        self.persist_live(Some(window), cx);
        cx.notify();
    }

    fn delete_theme_card(
        &mut self,
        theme_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if theme_id_is_builtin(theme_id) {
            return;
        }
        if let Err(err) = crate::theme::delete_custom_theme(cx, theme_id) {
            self.prompt_theme_error("Delete theme failed", &err.to_string(), window, cx);
            return;
        }
        let was_light = self.light_theme_id == theme_id;
        let was_dark = self.dark_theme_id == theme_id;
        if was_light {
            self.light_theme_id = FALLBACK_THEME_ID.into();
        }
        if was_dark {
            self.dark_theme_id = FALLBACK_DARK_THEME_ID.into();
        }
        self.theme_options = crate::theme::available_theme_catalog(cx);
        if was_light || was_dark {
            self.persist_live(Some(window), cx);
        } else {
            cx.notify();
        }
    }

    fn import_themes_from_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt_title = cx
            .global::<I18nManager>()
            .snapshot()
            .t("dialog_add_theme_prompt", &[]);
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt_title.into()),
        });
        let weak = cx.entity().downgrade();
        let window_handle = window.window_handle();
        cx.spawn(async move |_this, cx| {
            let paths = match prompt.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(err)) => {
                    let detail = err.to_string();
                    let _ = cx.update_window(window_handle, |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.prompt_theme_error(
                                "Import theme failed",
                                &detail,
                                window,
                                cx,
                            );
                        });
                    });
                    return;
                }
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = cx.update_window(window_handle, move |_, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    match import_theme_config_and_select(cx, &path) {
                        Ok(names) => {
                            this.theme_options = crate::theme::available_theme_catalog(cx);
                            if let Some(first) = names.first() {
                                this.assign_selected_theme(first.clone(), cx);
                                // 菜单路径已写盘；对齐窗口草稿基线，避免重复 persist。
                                this.saved_light_theme_id = this.light_theme_id.clone();
                                this.saved_dark_theme_id = this.dark_theme_id.clone();
                            }
                            cx.refresh_windows();
                            cx.notify();
                        }
                        Err(err) => {
                            this.prompt_theme_error(
                                "Import theme failed",
                                &err.to_string(),
                                window,
                                cx,
                            );
                        }
                    }
                });
            });
        })
        .detach();
    }

    fn export_themes_via_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.selected_theme_id(cx).to_string();
        let mut ids = vec![active];
        for entry in &self.theme_options {
            if !theme_id_is_builtin(&entry.id) && !ids.iter().any(|id| id == &entry.id) {
                ids.push(entry.id.clone());
            }
        }
        let json = match crate::theme::export_themes_pack_json(cx, "Inimark Themes", &ids) {
            Ok(json) => json,
            Err(err) => {
                self.prompt_theme_error("Export theme failed", &err.to_string(), window, cx);
                return;
            }
        };

        let default_dir = InimarkConfigDirs::from_system()
            .map(|dirs| dirs.themes_dir())
            .unwrap_or_else(|_| PathBuf::from("."));
        let prompt = cx.prompt_for_new_path(&default_dir, Some("theme.inimark-theme.json"));
        let weak = cx.entity().downgrade();
        let window_handle = window.window_handle();
        cx.spawn(async move |_this, cx| {
            let path = match prompt.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(err)) => {
                    let detail = err.to_string();
                    let _ = cx.update_window(window_handle, |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.prompt_theme_error(
                                "Export theme failed",
                                &detail,
                                window,
                                cx,
                            );
                        });
                    });
                    return;
                }
            };
            let write_result = write_text(&path, &json);
            let _ = cx.update_window(window_handle, move |_, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if let Err(err) = write_result {
                        this.prompt_theme_error(
                            "Export theme failed",
                            &err.to_string(),
                            window,
                            cx,
                        );
                    }
                });
            });
        })
        .detach();
    }

    fn prompt_theme_error(
        &self,
        title: &str,
        detail: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ok = cx.global::<I18nManager>().snapshot().t("dialog_ok", &[]);
        let buttons = [ok.as_str()];
        let prompt = window.prompt(
            PromptLevel::Critical,
            title,
            Some(detail),
            &buttons,
            cx,
        );
        cx.spawn(async move |_, _| {
            let _ = prompt.await;
        })
        .detach();
    }

    /// 返回「移动时更新链接」策略的显示文案。
    fn link_update_mode_label(mode: LinkUpdateMode, i18n: &crate::i18n::I18nSnapshot) -> String {
        match mode {
            LinkUpdateMode::Ask => i18n.t("pref_link_update_ask", &[]),
            LinkUpdateMode::Always => i18n.t("pref_link_update_always", &[]),
            LinkUpdateMode::Never => i18n.t("pref_link_update_never", &[]),
        }
    }

    /// 返回自动保存延迟单位的显示文案。
    fn auto_save_delay_unit_label(
        unit: AutoSaveDelayUnit,
        i18n: &crate::i18n::I18nSnapshot,
    ) -> String {
        match unit {
            AutoSaveDelayUnit::Seconds => i18n.t("pref_auto_save_delay_unit_seconds", &[]),
            AutoSaveDelayUnit::Minutes => i18n.t("pref_auto_save_delay_unit_minutes", &[]),
            AutoSaveDelayUnit::Hours => i18n.t("pref_auto_save_delay_unit_hours", &[]),
        }
    }

    /// 返回图片粘贴行为的显示文案。
    fn image_paste_behavior_label(
        behavior: ImagePasteBehavior,
        i18n: &crate::i18n::I18nSnapshot,
    ) -> String {
        match behavior {
            ImagePasteBehavior::None => i18n.t("pref_image_paste_none", &[]),
            ImagePasteBehavior::CopyToDocumentFolder => {
                i18n.t("pref_image_paste_document_folder", &[])
            }
            ImagePasteBehavior::CopyToAssetsFolder => i18n.t("pref_image_paste_assets_folder", &[]),
            ImagePasteBehavior::CopyToNamedAssetsFolder => {
                i18n.t("pref_image_paste_named_assets_folder", &[])
            }
            ImagePasteBehavior::EmbedAsDataUri => i18n.t("pref_image_paste_embed_data_uri", &[]),
        }
    }

    /// 渲染图片插入行为页（下拉框由框架 `Select` 组件承载）。
    fn render_image_page(
        &self,
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = [
            ImagePasteBehavior::None,
            ImagePasteBehavior::CopyToDocumentFolder,
            ImagePasteBehavior::CopyToAssetsFolder,
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            ImagePasteBehavior::EmbedAsDataUri,
        ];
        let labels: Vec<SharedString> = options
            .iter()
            .map(|behavior| Self::image_paste_behavior_label(*behavior, i18n).into())
            .collect();
        let selected = options
            .iter()
            .position(|behavior| *behavior == self.image_paste_behavior);
        let entity = cx.entity();
        let select = Select::new(labels)
            .id("preferences-image-dropdown")
            .selected(selected)
            .w(px(280.0))
            .on_change(move |ix, _, _, cx| {
                if let Some(behavior) = options.get(ix).copied() {
                    let _ = entity.downgrade().update_in(cx, |this, window, cx| {
                        this.image_paste_behavior = behavior;
                        this.persist_live(Some(window), cx);
                    });
                }
            });
        Self::settings_page(
            "preferences-page-image",
            Self::setting_row(&i18n.t("pref_image_insert_behavior", &[]), select, theme),
        )
    }

    /// 返回导出配色的显示文案。
    fn export_theme_label(mode: ExportThemeMode, i18n: &crate::i18n::I18nSnapshot) -> String {
        match mode {
            ExportThemeMode::FollowEditor => i18n.t("pref_export_theme_follow", &[]),
            ExportThemeMode::Light => i18n.t("pref_export_theme_light", &[]),
            ExportThemeMode::Dark => i18n.t("pref_export_theme_dark", &[]),
        }
    }

    /// 渲染导出选项页（目录开关 + 配色下拉框）。
    fn render_export_page(
        &self,
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accent = theme.button_primary;
        let entity = cx.entity();
        let include_toc = self.export_include_toc;
        let toggle = Switch::new(ElementId::Name("preferences-toggle-export-toc".into()))
            .checked(include_toc)
            .color(accent)
            .on_change(move |new_checked: bool, _, cx| {
                let value = new_checked;
                let _ = entity.downgrade().update_in(cx, |this, window, cx| {
                    this.export_include_toc = value;
                    this.persist_live(Some(window), cx);
                });
            });
        let options = [
            ExportThemeMode::FollowEditor,
            ExportThemeMode::Light,
            ExportThemeMode::Dark,
        ];
        let labels: Vec<SharedString> = options
            .iter()
            .map(|mode| Self::export_theme_label(*mode, i18n).into())
            .collect();
        let selected = options.iter().position(|mode| *mode == self.export_theme);
        let theme_entity = cx.entity();
        let select = Select::new(labels)
            .id("preferences-export-theme-dropdown")
            .selected(selected)
            .w(px(280.0))
            .on_change(move |ix, _, _, cx| {
                if let Some(mode) = options.get(ix).copied() {
                    let _ = theme_entity.downgrade().update_in(cx, |this, window, cx| {
                        this.export_theme = mode;
                        this.persist_live(Some(window), cx);
                    });
                }
            });
        let page = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(Self::setting_row(
                &i18n.t("pref_export_include_toc", &[]),
                toggle,
                theme,
            ))
            .child(Self::setting_row(
                &i18n.t("pref_export_theme", &[]),
                select,
                theme,
            ));
        Self::settings_page("preferences-page-export", page)
    }

    /// 返回快捷键分组的显示文案。
    fn shortcut_category_label(
        category: ShortcutCategory,
        i18n: &crate::i18n::I18nSnapshot,
    ) -> String {
        match category {
            ShortcutCategory::File => i18n.t("keys_group_file", &[]),
            ShortcutCategory::Edit => i18n.t("keys_group_edit", &[]),
            ShortcutCategory::Navigation => i18n.t("keys_group_navigation", &[]),
            ShortcutCategory::Formatting => i18n.t("keys_group_formatting", &[]),
            ShortcutCategory::Block => i18n.t("keys_group_block", &[]),
            ShortcutCategory::Other => i18n.t("keys_group_other", &[]),
        }
    }

    /// 返回快捷键命令的显示文案。
    fn shortcut_command_label(
        command: ShortcutCommand,
        i18n: &crate::i18n::I18nSnapshot,
    ) -> String {
        match command {
            ShortcutCommand::Newline => i18n.t("keys_newline", &[]),
            ShortcutCommand::DeleteBack => i18n.t("keys_delete_back", &[]),
            ShortcutCommand::Delete => i18n.t("keys_delete", &[]),
            ShortcutCommand::WordDeleteBack => i18n.t("keys_word_delete_back", &[]),
            ShortcutCommand::WordDeleteForward => i18n.t("keys_word_delete_forward", &[]),
            ShortcutCommand::FocusPrev => i18n.t("keys_focus_prev", &[]),
            ShortcutCommand::FocusNext => i18n.t("keys_focus_next", &[]),
            ShortcutCommand::MoveLeft => i18n.t("keys_move_left", &[]),
            ShortcutCommand::MoveRight => i18n.t("keys_move_right", &[]),
            ShortcutCommand::WordMoveLeft => i18n.t("keys_word_move_left", &[]),
            ShortcutCommand::WordMoveRight => i18n.t("keys_word_move_right", &[]),
            ShortcutCommand::Home => i18n.t("keys_home", &[]),
            ShortcutCommand::End => i18n.t("keys_end", &[]),
            ShortcutCommand::BlockUp => i18n.t("keys_block_up", &[]),
            ShortcutCommand::BlockDown => i18n.t("keys_block_down", &[]),
            ShortcutCommand::PageUp => i18n.t("keys_page_up", &[]),
            ShortcutCommand::PageDown => i18n.t("keys_page_down", &[]),
            ShortcutCommand::JumpToTop => i18n.t("keys_jump_to_top", &[]),
            ShortcutCommand::JumpToBottom => i18n.t("keys_jump_to_bottom", &[]),
            ShortcutCommand::SelectLeft => i18n.t("keys_select_left", &[]),
            ShortcutCommand::SelectRight => i18n.t("keys_select_right", &[]),
            ShortcutCommand::SelectUp => i18n.t("keys_select_up", &[]),
            ShortcutCommand::SelectDown => i18n.t("keys_select_down", &[]),
            ShortcutCommand::WordSelectLeft => i18n.t("keys_word_select_left", &[]),
            ShortcutCommand::WordSelectRight => i18n.t("keys_word_select_right", &[]),
            ShortcutCommand::SelectHome => i18n.t("keys_select_home", &[]),
            ShortcutCommand::SelectEnd => i18n.t("keys_select_end", &[]),
            ShortcutCommand::SelectAll => i18n.t("keys_select_all", &[]),
            ShortcutCommand::Copy => i18n.t("keys_copy", &[]),
            ShortcutCommand::Cut => i18n.t("keys_cut", &[]),
            ShortcutCommand::Paste => i18n.t("keys_paste", &[]),
            ShortcutCommand::Undo => i18n.t("keys_undo", &[]),
            ShortcutCommand::Redo => i18n.t("keys_redo", &[]),
            ShortcutCommand::BoldSelection => i18n.t("keys_bold_selection", &[]),
            ShortcutCommand::ItalicSelection => i18n.t("keys_italic_selection", &[]),
            ShortcutCommand::UnderlineSelection => i18n.t("keys_underline_selection", &[]),
            ShortcutCommand::CodeSelection => i18n.t("keys_code_selection", &[]),
            ShortcutCommand::IndentBlock => i18n.t("keys_indent_block", &[]),
            ShortcutCommand::OutdentBlock => i18n.t("keys_outdent_block", &[]),
            ShortcutCommand::ExitCodeBlock => i18n.t("keys_exit_code_block", &[]),
            ShortcutCommand::SaveDocument => i18n.t("keys_save_document", &[]),
            ShortcutCommand::SaveDocumentAs => i18n.t("keys_save_document_as", &[]),
            ShortcutCommand::NewWindow => i18n.t("keys_new_window", &[]),
            ShortcutCommand::OpenFile => i18n.t("keys_open_file", &[]),
            ShortcutCommand::OpenFolder => i18n.t("keys_open_folder", &[]),
            ShortcutCommand::QuitApplication => i18n.t("keys_quit_application", &[]),
            ShortcutCommand::CloseWindow => i18n.t("keys_close_window", &[]),
            ShortcutCommand::DismissTransientUi => i18n.t("keys_dismiss_transient_ui", &[]),
            ShortcutCommand::ToggleViewMode => i18n.t("keys_toggle_view_mode", &[]),
            ShortcutCommand::ToggleWorkspace => i18n.t("keys_toggle_workspace", &[]),
            ShortcutCommand::InsertLink => i18n.t("keys_insert_link", &[]),
            ShortcutCommand::InsertImage => i18n.t("keys_insert_image", &[]),
            ShortcutCommand::InsertTable => i18n.t("keys_insert_table", &[]),
            ShortcutCommand::InsertCodeBlock => i18n.t("keys_insert_code_block", &[]),
            ShortcutCommand::InsertMathBlock => i18n.t("keys_insert_math_block", &[]),
            ShortcutCommand::InsertQuote => i18n.t("keys_insert_quote", &[]),
            ShortcutCommand::InsertBulletedList => i18n.t("keys_insert_bulleted_list", &[]),
            ShortcutCommand::InsertNumberedList => i18n.t("keys_insert_numbered_list", &[]),
            ShortcutCommand::InsertTaskList => i18n.t("keys_insert_task_list", &[]),
            ShortcutCommand::InsertSeparator => i18n.t("keys_insert_separator", &[]),
            ShortcutCommand::InsertParagraphAbove => i18n.t("keys_insert_paragraph_above", &[]),
            ShortcutCommand::InsertParagraphBelow => i18n.t("keys_insert_paragraph_below", &[]),
            ShortcutCommand::ConvertHeading1 => i18n.t("keys_convert_heading_1", &[]),
            ShortcutCommand::ConvertHeading2 => i18n.t("keys_convert_heading_2", &[]),
            ShortcutCommand::ConvertHeading3 => i18n.t("keys_convert_heading_3", &[]),
            ShortcutCommand::ConvertHeading4 => i18n.t("keys_convert_heading_4", &[]),
            ShortcutCommand::ConvertHeading5 => i18n.t("keys_convert_heading_5", &[]),
            ShortcutCommand::ConvertHeading6 => i18n.t("keys_convert_heading_6", &[]),
            ShortcutCommand::ConvertParagraph => i18n.t("keys_convert_paragraph", &[]),
            ShortcutCommand::FindInDocument => i18n.t("keys_find_in_document", &[]),
            ShortcutCommand::TableInsertRowAbove => i18n.t("keys_table_insert_row_above", &[]),
            ShortcutCommand::TableInsertRowBelow => i18n.t("keys_table_insert_row_below", &[]),
            ShortcutCommand::TableDeleteRow => i18n.t("keys_table_delete_row", &[]),
            ShortcutCommand::TableInsertColumnLeft => i18n.t("keys_table_insert_column_left", &[]),
            ShortcutCommand::TableInsertColumnRight => {
                i18n.t("keys_table_insert_column_right", &[])
            }
            ShortcutCommand::TableDeleteColumn => i18n.t("keys_table_delete_column", &[]),
            ShortcutCommand::TableMoveRowUp => i18n.t("keys_table_move_row_up", &[]),
            ShortcutCommand::TableMoveRowDown => i18n.t("keys_table_move_row_down", &[]),
            ShortcutCommand::TableMoveColumnLeft => i18n.t("keys_table_move_column_left", &[]),
            ShortcutCommand::TableMoveColumnRight => i18n.t("keys_table_move_column_right", &[]),
            ShortcutCommand::TableAlignColumnLeft => i18n.t("keys_table_align_column_left", &[]),
            ShortcutCommand::TableAlignColumnCenter => {
                i18n.t("keys_table_align_column_center", &[])
            }
            ShortcutCommand::TableAlignColumnRight => i18n.t("keys_table_align_column_right", &[]),
            ShortcutCommand::ToggleTableHeaders => i18n.t("keys_toggle_table_headers", &[]),
        }
    }

    /// 重置指定命令的快捷键为默认值。
    fn reset_shortcut(
        &mut self,
        command: ShortcutCommand,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(definition) = shortcut_definitions()
            .iter()
            .find(|definition| definition.command == command)
        {
            self.keybindings.remove(definition.id);
        }
        // 草稿回到默认值后，录制组件显示同步回退。
        let current = self.effective_hotkey_values(command);
        if let Some(state) = self.hotkey_inputs.get(&command).cloned() {
            state.update(cx, |state, cx| state.set_hotkeys(current, cx));
        }
        self.shortcut_error = None;
        self.persist_live(Some(window), cx);
    }

    /// 当前草稿下指定命令的生效快捷键（框架值形式，用于初始化与回滚）。
    fn effective_hotkey_values(&self, command: ShortcutCommand) -> Vec<HotkeyValue> {
        hotkey_values_from_keys(&resolved_shortcut_keys(&self.keybindings, command))
    }

    /// 提交录制组件变化后的快捷键列表（含规范化、冲突检查与回滚）。
    fn commit_hotkey_list(
        &mut self,
        command: ShortcutCommand,
        values: &[HotkeyValue],
        cx: &mut Context<Self>,
    ) {
        let keys = hotkey_keys_from_values(values);
        // 冲突或无效时把组件显示回滚到草稿值（旧捕获逻辑同语义）。
        let revert = |this: &mut Self, cx: &mut Context<Self>| {
            let current = this.effective_hotkey_values(command);
            if let Some(state) = this.hotkey_inputs.get(&command).cloned() {
                state.update(cx, |state, cx| state.set_hotkeys(current, cx));
            }
        };

        let Some(keys) = normalize_shortcut_keys(&keys) else {
            let offender = hotkey_keys_from_values(values)
                .into_iter()
                .find(|key| normalize_shortcut_keys(std::slice::from_ref(key)).is_none())
                .unwrap_or_default();
            let message = cx
                .global::<I18nManager>()
                .snapshot()
                .t("pref_keys_invalid", &[("shortcut", offender.as_str())]);
            revert(self, cx);
            self.shortcut_error = Some(message);
            cx.notify();
            return;
        };

        if let Some(conflict) = shortcut_conflict_for(command, &keys, &self.keybindings) {
            // 快捷键冲突时按模板填充冲突命令占位符。
            let message = {
                let i18n = cx.global::<I18nManager>().snapshot();
                let label = Self::shortcut_command_label(conflict.command, &i18n);
                i18n.t("pref_keys_conflict", &[("command", label.as_str())])
            };
            revert(self, cx);
            self.shortcut_error = Some(message);
            cx.notify();
            return;
        }

        if let Some(definition) = shortcut_definitions()
            .iter()
            .find(|definition| definition.command == command)
        {
            let defaults = definition
                .default_keys
                .iter()
                .map(|key| key.to_string())
                .collect::<Vec<_>>();
            if keys == defaults {
                self.keybindings.remove(definition.id);
            } else {
                self.keybindings.insert(definition.id.to_string(), keys);
            }
        }
        self.shortcut_error = None;
        cx.notify();
    }

    /// 构造快捷键录制与重置按钮。
    fn shortcut_action_button(
        id: impl Into<ElementId>,
        label: String,
        theme: &Theme,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let d = ThemeDimensions::get(cx);
        let t = &ThemeTypography::DEFAULT;
        div()
            .id(id)
            .h(px(28.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px((d.dialog_radius - 5.0).max(0.0)))
            .border(px(d.dialog_border_width))
            .border_color(theme.border)
            .bg(theme.button_secondary)
            .hover(|this| this.bg(theme.button_secondary_hover))
            .cursor_pointer()
            .text_size(px((t.dialog_button_size - 1.0).max(10.0)))
            .font_weight(t.dialog_button_weight)
            .text_color(theme.button_secondary_foreground)
            .child(label)
            .on_click(cx.listener(on_click))
    }

    /// 渲染单条快捷键设置行（多值录制由框架 `HotkeyListInput` 承载）。
    fn render_shortcut_row(
        &self,
        definition: ShortcutDefinition,
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let d = ThemeDimensions::get(cx);
        let t = &ThemeTypography::DEFAULT;
        let label = Self::shortcut_command_label(definition.command, i18n);
        let command = definition.command;

        // 录制组件按命令持有实体；变化经提交函数走规范化与冲突检查。
        let input = self.hotkey_inputs.get(&command).cloned().map(|state| {
            let window_entity = cx.entity().downgrade();
            HotkeyListInput::new(state)
                .recording_text(i18n.t("pref_keys_recording", &[]))
                .on_change(move |values, _window, cx| {
                    let values = values.to_vec();
                    // 成功提交后再落盘；persist 不放进 commit_hotkey_list，以免破坏草稿脏检查测试。
                    let _ = window_entity.update_in(cx, |this, window, cx| {
                        this.commit_hotkey_list(command, &values, cx);
                        if this.shortcut_error.is_none() && this.has_unsaved_changes() {
                            this.persist_live(Some(window), cx);
                        }
                    });
                })
        });

        div()
            .w_full()
            .min_h(px(38.0))
            .px(px(10.0))
            .py(px(4.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .rounded(px(d.menu_item_radius))
            .bg(theme.popover)
            .child(
                div()
                    .min_w(px(144.0))
                    .text_size(px(t.dialog_body_size))
                    .text_color(theme.foreground)
                    .child(label),
            )
            .child(div().flex_1().children(input))
            .child(Self::shortcut_action_button(
                ("preferences-shortcut-reset", definition.command as u32),
                i18n.t("pref_keys_reset", &[]),
                theme,
                move |this, event, window, cx| this.reset_shortcut(command, event, window, cx),
                cx,
            ))
            .into_any_element()
    }

    /// 渲染快捷键设置页。
    fn render_shortcuts_page(
        &self,
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let d = ThemeDimensions::get(cx);
        let t = &ThemeTypography::DEFAULT;
        let mut content = div()
            .id("preferences-shortcuts-scroll")
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .pr(px(4.0));

        let categories = [
            ShortcutCategory::File,
            ShortcutCategory::Edit,
            ShortcutCategory::Navigation,
            ShortcutCategory::Formatting,
            ShortcutCategory::Block,
            ShortcutCategory::Other,
        ];

        for category in categories {
            let mut group = div().w_full().flex().flex_col().gap(px(6.0)).child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(t.dialog_body_size))
                            .font_weight(t.dialog_button_weight)
                            .text_color(theme.popover_foreground)
                            .child(Self::shortcut_category_label(category, i18n)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(d.dialog_border_width.max(1.0)))
                            .bg(theme.border),
                    ),
            );
            for definition in shortcut_definitions()
                .iter()
                .copied()
                .filter(|definition| definition.category == category)
            {
                group = group.child(self.render_shortcut_row(definition, theme, i18n, cx));
            }
            content = content.child(group);
        }

        let mut page = div()
            .w_full()
            .h_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0));
        if let Some(error) = &self.shortcut_error {
            page = page.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .text_size(px(t.dialog_body_size))
                    .text_color(theme.button_danger)
                    .child(error.clone()),
            );
        }
        page.child(content).into_any_element()
    }

    /// 渲染状态栏设置页。
    fn render_status_bar_page(
        &self,
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 开关行：标签 + rgpui 开关组件（选中色沿用Inimark主题强调色）。
        let accent = theme.button_primary;
        let switch_row = |label: &str,
                          checked: bool,
                          on_toggle: fn(&mut Self, bool, &mut Window, &mut Context<Self>),
                          cx: &mut Context<Self>| {
            let entity = cx.entity().clone();
            let toggle = Switch::new(ElementId::Name(
                format!("preferences-toggle-{label}").into(),
            ))
            .checked(checked)
            .color(accent)
            .on_change(move |new_checked: bool, _, cx| {
                let value = new_checked;
                let _ = entity.downgrade().update_in(cx, |this, window, cx| {
                    on_toggle(this, value, window, cx);
                });
            });
            Self::setting_row(label, toggle, theme)
        };

        let items = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(switch_row(
                &i18n.t("pref_status_bar_enabled", &[]),
                self.status_bar_enabled,
                |this, value, window, cx| {
                    this.status_bar_enabled = value;
                    this.persist_live(Some(window), cx);
                },
                cx,
            ))
            .child(switch_row(
                &i18n.t("pref_status_bar_word_count", &[]),
                self.status_bar_show_word_count,
                |this, value, window, cx| {
                    this.status_bar_show_word_count = value;
                    this.persist_live(Some(window), cx);
                },
                cx,
            ))
            .child(switch_row(
                &i18n.t("pref_status_bar_cursor_position", &[]),
                self.status_bar_show_cursor_position,
                |this, value, window, cx| {
                    this.status_bar_show_cursor_position = value;
                    this.persist_live(Some(window), cx);
                },
                cx,
            ))
            .child(switch_row(
                &i18n.t("pref_status_bar_sidebar_toggle", &[]),
                self.status_bar_show_sidebar_toggle,
                |this, value, window, cx| {
                    this.status_bar_show_sidebar_toggle = value;
                    this.persist_live(Some(window), cx);
                },
                cx,
            ))
            .child(switch_row(
                &i18n.t("pref_status_bar_mode_switch", &[]),
                self.status_bar_show_mode_switch,
                |this, value, window, cx| {
                    this.status_bar_show_mode_switch = value;
                    this.persist_live(Some(window), cx);
                },
                cx,
            ));

        Self::settings_page("preferences-page-appearance", items)
    }

    /// 镜像输入框变更：草稿同步；失焦时即时落盘。
    fn on_mirrors_input_change(
        &mut self,
        _input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.custom_mirrors_text = self.mirrors_input.read(cx).value().to_string();
                cx.notify();
            }
            InputEvent::Blur => {
                self.custom_mirrors_text = self.mirrors_input.read(cx).value().to_string();
                self.persist_live(Some(window), cx);
            }
            _ => {}
        }
    }

    /// 自动保存延迟输入：合法数值写入草稿毫秒；失焦后回写规范值并落盘。
    fn on_auto_save_delay_input_change(
        &mut self,
        _input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let text = self.auto_save_delay_input.read(cx).value();
                if let Ok(value) = text.trim().parse::<u64>() {
                    let ms = auto_save_delay_from_parts(value, self.auto_save_delay_unit);
                    if self.auto_save_delay_ms != ms {
                        self.auto_save_delay_ms = ms;
                        cx.notify();
                    }
                }
            }
            InputEvent::Blur => {
                let (value, _) = auto_save_delay_to_parts(self.auto_save_delay_ms);
                let text = value.to_string();
                self.auto_save_delay_input.update(cx, |input, cx| {
                    input.set_value(text, window, cx);
                });
                self.persist_live(Some(window), cx);
            }
            _ => {}
        }
    }

    /// 镜像开关变更后即时落盘。
    fn on_use_mirrors_change(
        &mut self,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.use_mirrors = checked;
        self.persist_live(Some(window), cx);
    }

    /// 「检查镜像」：后台逐个探测候选的 API 与安装包，结果写回「更新」页。
    fn check_mirrors(&mut self, cx: &mut Context<Self>) {
        if self.mirror_probe_checking {
            return;
        }
        self.mirror_probe_checking = true;
        self.mirror_probe_results.clear();
        cx.notify();

        let config = updater::updater_config(
            mirrors_from_text(&self.custom_mirrors_text),
            self.use_mirrors,
        );
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            let results = updater::run_blocking(move || updater::probe_mirrors(&config)).await;
            let _ = weak.update(cx, |this, cx| {
                this.mirror_probe_checking = false;
                this.mirror_probe_results = results;
                cx.notify();
            });
        })
        .detach();
    }

    /// 把内置推荐镜像填入自定义输入框，用户仍可继续编辑顺序和内容。
    fn fill_default_mirrors(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = updater::RECOMMENDED_MIRRORS.join("\n");
        self.mirrors_input
            .update(cx, |input, cx| input.set_value(text.clone(), window, cx));
        self.custom_mirrors_text = text;
        self.persist_live(Some(window), cx);
    }

    /// 「更新」偏好页：镜像开关 + 自定义镜像前缀 + 手动检查更新按钮。
    fn render_update_page(
        &mut self,
        _window: &mut Window,
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mirrors_input = &self.mirrors_input;
        let d = ThemeDimensions::get(cx);

        let items = div()
            .flex()
            .flex_col()
            .gap(px(d.dialog_gap))
            .child(
                div()
                    .text_size(px(ThemeTypography::DEFAULT.dialog_body_size))
                    .font_weight(ThemeTypography::DEFAULT.dialog_button_weight)
                    .child(i18n.t("pref_update_title", &[])),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(d.dialog_gap * 0.5))
                    .child(
                        div()
                            .text_size(px(ThemeTypography::DEFAULT.dialog_body_size))
                            .font_weight(ThemeTypography::DEFAULT.dialog_button_weight)
                            .child(i18n.t("pref_update_mirrors_label", &[])),
                    )
                    .child(
                        div()
                            .text_size(px(ThemeTypography::DEFAULT.dialog_body_size * 0.85))
                            .text_color(theme.muted_foreground)
                            .child(i18n.t("pref_update_mirrors_hint", &[])),
                    )
                    .child(div().w_full().child(TextArea::new(mirrors_input).rows(4)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(d.dialog_button_gap))
                            .child(
                                Button::new("pref-update-fill-default-mirrors")
                                    .label(i18n.t("pref_update_fill_default_mirrors", &[]))
                                    .on_click(cx.listener(Self::fill_default_mirrors)),
                            ),
                    )
                    .when(!self.mirror_probe_results.is_empty(), |this| {
                        this.child(
                            div()
                                .id("pref-update-mirror-probe-results")
                                .w_full()
                                .h(px(88.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .p(px(6.0))
                                .border_1()
                                .border_color(theme.border)
                                .overflow_y_scrollbar()
                                .children(self.mirror_probe_results.iter().map(|probe| {
                                    let name = if probe.mirror.is_empty() {
                                        i18n.t("pref_update_direct", &[])
                                    } else {
                                        probe.mirror.clone()
                                    };
                                    let api = if probe.api_ok {
                                        i18n.t("pref_update_api_ok", &[])
                                    } else {
                                        i18n.t("pref_update_api_failed", &[])
                                    };
                                    let download = if probe.download_ok {
                                        i18n.t("pref_update_download_ok", &[])
                                    } else {
                                        i18n.t("pref_update_download_failed", &[])
                                    };
                                    let suffix = if probe.detail.is_empty() {
                                        String::new()
                                    } else {
                                        format!("（{}）", probe.detail)
                                    };
                                    div()
                                        .text_size(px(
                                            ThemeTypography::DEFAULT.dialog_body_size * 0.8
                                        ))
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{name}：{api} / {download}{suffix}"))
                                })),
                        )
                    }),
            )
            // 官方直连优先；只有直连失败且开启回退时才按这里的顺序尝试镜像。
            .child({
                let entity = cx.entity().clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(d.dialog_gap * 0.5))
                    .child(Self::setting_row(
                        &i18n.t("pref_update_use_mirrors", &[]),
                        Switch::new(ElementId::Name(
                            "preferences-toggle-update-use-mirrors".into(),
                        ))
                        .checked(self.use_mirrors)
                        .color(theme.button_primary)
                        .on_change(move |checked, _, cx| {
                            let _ = entity.downgrade().update_in(cx, |this, window, cx| {
                                this.on_use_mirrors_change(checked, window, cx);
                            });
                        }),
                        theme,
                    ))
                    .child(
                        div()
                            .text_size(px(ThemeTypography::DEFAULT.dialog_body_size * 0.85))
                            .text_color(theme.muted_foreground)
                            .child(i18n.t("pref_update_use_mirrors_hint", &[])),
                    )
            })
            .child(
                div()
                    .flex()
                    .gap(px(d.dialog_button_gap))
                    .child(
                        Button::new("pref-update-check-mirrors")
                            .label(if self.mirror_probe_checking {
                                i18n.t("pref_update_checking_mirrors", &[])
                            } else {
                                i18n.t("pref_update_check_mirrors", &[])
                            })
                            .disabled(self.mirror_probe_checking)
                            .on_click(cx.listener(|this, _, _, cx| this.check_mirrors(cx))),
                    )
                    .child(
                        Button::new("pref-update-check-button")
                            .label(i18n.t("pref_update_check_button", &[]))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.dispatch_action(&crate::components::CheckForUpdates);
                            })),
                    ),
            );

        Self::settings_page("preferences-page-about", items)
    }

    /// 未实现分区的占位页。
    fn render_placeholder_page(
        theme: &Theme,
        i18n: &crate::i18n::I18nSnapshot,
    ) -> AnyElement {
        Self::settings_page(
            "preferences-page-placeholder",
            div()
                .w_full()
                .flex_1()
                .min_h(px(120.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(ThemeTypography::DEFAULT.dialog_body_size))
                .text_color(theme.muted_foreground)
                .child(i18n.t("pref_section_placeholder", &[])),
        )
    }

    /// 导航分区导航文案。
    fn nav_label(nav: PreferencesNav, i18n: &crate::i18n::I18nSnapshot) -> String {
        match nav {
            PreferencesNav::Editor => i18n.t("pref_nav_editor", &[]),
            PreferencesNav::Appearance => i18n.t("pref_nav_appearance", &[]),
            PreferencesNav::Theme => i18n.t("pref_nav_theme", &[]),
            PreferencesNav::Shortcuts => i18n.t("pref_nav_shortcuts", &[]),
            PreferencesNav::Libraries => i18n.t("pref_nav_libraries", &[]),
            PreferencesNav::Publish => i18n.t("pref_nav_publish", &[]),
            PreferencesNav::Image => i18n.t("pref_nav_image", &[]),
            PreferencesNav::Export => i18n.t("pref_nav_export", &[]),
            PreferencesNav::Graph => i18n.t("pref_nav_graph", &[]),
            PreferencesNav::Ai => i18n.t("pref_nav_ai", &[]),
            PreferencesNav::About => i18n.t("pref_nav_about", &[]),
        }
    }

    /// 分区对应图标（来自 rgpui assets）。
    fn nav_icon(nav: PreferencesNav) -> IconName {
        match nav {
            PreferencesNav::Editor => IconName::File,
            PreferencesNav::Appearance => IconName::LayoutDashboard,
            PreferencesNav::Theme => IconName::Palette,
            PreferencesNav::Shortcuts => IconName::Settings2,
            PreferencesNav::Libraries => IconName::BookOpen,
            PreferencesNav::Publish => IconName::Globe,
            PreferencesNav::Image => IconName::GalleryVerticalEnd,
            PreferencesNav::Export => IconName::ExternalLink,
            PreferencesNav::Graph => IconName::Network,
            PreferencesNav::Ai => IconName::Bot,
            PreferencesNav::About => IconName::Info,
        }
    }

    /// 分区导航元素 id。
    fn nav_element_id(nav: PreferencesNav) -> &'static str {
        match nav {
            PreferencesNav::Editor => "preferences-nav-editor",
            PreferencesNav::Appearance => "preferences-nav-appearance",
            PreferencesNav::Theme => "preferences-nav-theme",
            PreferencesNav::Shortcuts => "preferences-nav-shortcuts",
            PreferencesNav::Libraries => "preferences-nav-libraries",
            PreferencesNav::Publish => "preferences-nav-publish",
            PreferencesNav::Image => "preferences-nav-image",
            PreferencesNav::Export => "preferences-nav-export",
            PreferencesNav::Graph => "preferences-nav-graph",
            PreferencesNav::Ai => "preferences-nav-ai",
            PreferencesNav::About => "preferences-nav-about",
        }
    }

    /// 该分区可被搜索匹配的静态文案（分区标题 + 已有设置项标签）。
    fn nav_search_terms(nav: PreferencesNav, i18n: &crate::i18n::I18nSnapshot) -> Vec<String> {
        let mut terms = vec![Self::nav_label(nav, i18n)];
        match nav {
            PreferencesNav::Editor => {
                terms.push(i18n.t("pref_startup_label", &[]));
                terms.push(i18n.t("pref_auto_save", &[]));
                terms.push(i18n.t("pref_auto_save_delay", &[]));
                terms.push(i18n.t("pref_link_update_on_move", &[]));
                terms.push(i18n.t("pref_context_menu", &[]));
                terms.push(i18n.t("pref_file_association", &[]));
            }
            PreferencesNav::Appearance => {
                terms.push(i18n.t("pref_status_bar_enabled", &[]));
                terms.push(i18n.t("pref_status_bar_word_count", &[]));
                terms.push(i18n.t("pref_status_bar_cursor_position", &[]));
                terms.push(i18n.t("pref_status_bar_sidebar_toggle", &[]));
                terms.push(i18n.t("pref_status_bar_mode_switch", &[]));
            }
            PreferencesNav::Theme => {
                terms.push(i18n.t("pref_theme_local", &[]));
            }
            PreferencesNav::Shortcuts => {
                terms.push(i18n.t("keys_group_file", &[]));
                terms.push(i18n.t("keys_group_edit", &[]));
                terms.push(i18n.t("keys_group_navigation", &[]));
                terms.push(i18n.t("keys_group_formatting", &[]));
                terms.push(i18n.t("keys_group_block", &[]));
                terms.push(i18n.t("keys_group_other", &[]));
            }
            PreferencesNav::Image => {
                terms.push(i18n.t("pref_image_insert_behavior", &[]));
            }
            PreferencesNav::Export => {
                terms.push(i18n.t("pref_export_include_toc", &[]));
                terms.push(i18n.t("pref_export_theme", &[]));
            }
            PreferencesNav::About => {
                terms.push(i18n.t("pref_update_title", &[]));
                terms.push(i18n.t("pref_update_mirrors_label", &[]));
                terms.push(i18n.t("pref_update_use_mirrors", &[]));
            }
            PreferencesNav::Libraries
            | PreferencesNav::Publish
            | PreferencesNav::Graph
            | PreferencesNav::Ai => {}
        }
        terms
    }

    /// 当前搜索词是否命中该分区。
    fn nav_matches_search(&self, nav: PreferencesNav, i18n: &crate::i18n::I18nSnapshot) -> bool {
        let query = self.search_query.trim();
        if query.is_empty() {
            return true;
        }
        let query = query.to_lowercase();
        Self::nav_search_terms(nav, i18n)
            .into_iter()
            .any(|term| term.to_lowercase().contains(&query))
    }

    /// 搜索框变更：更新查询；回车跳到首个匹配分区。
    fn on_search_input_change(
        &mut self,
        _input: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.search_query = self.search_input.read(cx).value().to_string();
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                self.search_query = self.search_input.read(cx).value().to_string();
                let i18n = cx.global::<I18nManager>().snapshot();
                if let Some(nav) = PREFERENCES_NAV_ORDER
                    .iter()
                    .copied()
                    .find(|nav| self.nav_matches_search(*nav, &i18n))
                {
                    self.set_nav(nav, cx);
                }
            }
            _ => {}
        }
    }

    /// Ctrl/Cmd+F 聚焦搜索框。
    fn on_preferences_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        let secondary = modifiers.control || modifiers.platform;
        if secondary
            && !modifiers.alt
            && !modifiers.shift
            && event.keystroke.key.eq_ignore_ascii_case("f")
        {
            self.search_input.update(cx, |input, cx| input.focus(window, cx));
            cx.stop_propagation();
        }
    }
}

impl Render for PreferencesWindow {
    /// 渲染偏好设置窗口。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = rgpui::Theme::global(cx).clone();
        let i18n = cx.global::<I18nManager>().snapshot();
        let d = ThemeDimensions::get(cx);
        let window_title = SharedString::from(format!("Inimark - {}", i18n.t("pref_title", &[])));
        window.set_window_title(window_title.as_ref());

        let mut nav_column = div()
            .w(px(220.0))
            .flex_shrink_0()
            .h_full()
            .p(px(d.dialog_padding))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .border_r(px(d.dialog_border_width))
            .border_color(theme.border)
            .child(div().w_full().child(Input::new(&self.search_input)));

        let mut visible_count = 0usize;
        for nav in PREFERENCES_NAV_ORDER.iter().copied() {
            if !self.nav_matches_search(nav, &i18n) {
                continue;
            }
            visible_count += 1;
            nav_column = nav_column.child(self.nav_item(
                Self::nav_element_id(nav),
                Self::nav_icon(nav),
                Self::nav_label(nav, &i18n),
                self.nav == nav,
                nav,
                cx,
            ));
        }
        if !self.search_query.trim().is_empty() && visible_count == 0 {
            nav_column = nav_column.child(
                div()
                    .w_full()
                    .pt(px(8.0))
                    .text_size(px(ThemeTypography::DEFAULT.dialog_body_size * 0.85))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("pref_search_no_results", &[])),
            );
        }

        let page = match self.nav {
            PreferencesNav::Editor => self
                .render_startup_page(&theme, &i18n, cx)
                .into_any_element(),
            PreferencesNav::Appearance => self
                .render_status_bar_page(&theme, &i18n, cx)
                .into_any_element(),
            PreferencesNav::Theme => self.render_theme_page(&theme, &i18n, cx).into_any_element(),
            PreferencesNav::Shortcuts => self
                .render_shortcuts_page(&theme, &i18n, cx)
                .into_any_element(),
            PreferencesNav::Libraries
            | PreferencesNav::Publish
            | PreferencesNav::Graph
            | PreferencesNav::Ai => Self::render_placeholder_page(&theme, &i18n).into_any_element(),
            PreferencesNav::Image => self.render_image_page(&theme, &i18n, cx).into_any_element(),
            PreferencesNav::Export => self
                .render_export_page(&theme, &i18n, cx)
                .into_any_element(),
            PreferencesNav::About => self
                .render_update_page(window, &theme, &i18n, cx)
                .into_any_element(),
        };

        let content = div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .key_context("Preferences")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_preferences_key_down))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(nav_column)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .p(px(d.dialog_padding))
                    .flex()
                    .flex_col()
                    .gap(px(d.dialog_gap))
                    .child(page),
            );
        // 组件标题栏走流式布局，占据顶部固定高度。
        let root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(
                TitleBar::new().child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        // 与主窗口品牌同字号同字重，保持跨窗口标题栏观感一致。
                        .text_size(px(d.titlebar_brand_text_size))
                        .line_height(relative(1.0))
                        .font_weight(rgpui::FontWeight::SEMIBOLD)
                        .text_color(theme.button_secondary_foreground)
                        .child(window_title),
                ),
            );
        root.child(content)
    }
}
/// 用给定状态打开偏好设置窗口（任务栏标题由窗口渲染时经 `set_window_title` 设置）。
fn open_preferences_window_with_state(
    cx: &mut App,
    preferences: AppPreferences,
    theme_options: Vec<ThemeCatalogEntry>,
) -> WindowHandle<PreferencesWindow> {
    let bounds = Bounds::centered(None, size(px(900.0), px(640.0)), cx);
    let handle = cx
        .open_window(inimark_window_options(bounds), move |window, cx| {
            cx.new(move |cx| PreferencesWindow::new(preferences, theme_options, window, cx))
        })
        .expect("preferences window should open");

    handle
        .update(cx, |preferences, window, cx| {
            window.activate_window();
            preferences.focus_handle.focus(window, cx);
        })
        .expect("newly opened preferences window should be updateable");

    handle
}

/// 打开偏好设置窗口。
pub(crate) fn open_preferences_window(cx: &mut App) -> WindowHandle<PreferencesWindow> {
    let preferences = read_app_preferences().unwrap_or_default();
    let theme_options = crate::theme::available_theme_catalog(cx);
    open_preferences_window_with_state(cx, preferences, theme_options)
}

#[cfg(test)]
mod tests {
    use super::{
        AUTO_SAVE_DELAY_MS_DEFAULT, AUTO_SAVE_DELAY_MS_MAX, AUTO_SAVE_DELAY_MS_MIN,
        AppearanceMode, AppPreferences, AutoSaveDelayUnit, ConfigRecoveryReason, EditorSettings,
        ExportThemeMode, ImagePasteBehavior, LinkUpdateMode, PREFERENCES_CACHE_HITS,
        PendingConfigRecovery, PreferencesRecovery, StartupOpenPreference, StatusBarButton,
        StatusBarPreferences, auto_save_delay_from_parts, auto_save_delay_to_parts,
        content_checksum, hotkey_keys_from_values, hotkey_values_from_keys,
        load_or_create_app_preferences_with_dirs_and_locales, normalize_auto_save_delay_ms,
        open_preferences_window_with_state, read_app_preferences_with_dirs, resolved_theme_id,
        save_app_preferences_with_dirs, save_preferences_from_window_with_dirs,
    };
    use crate::components::ShortcutCommand;
    use crate::config::InimarkConfigDirs;
    use crate::i18n::I18nManager;
    use crate::theme::ThemeCatalogEntry;
    use crate::update as updater;
    use rgpui::TestAppContext;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// 初始化偏好设置测试应用（测试辅助）。
    fn init_preferences_test_app(cx: &mut TestAppContext) {
        cx.update(|cx| {
            I18nManager::init_with_language_id(cx, "en-US");
            rgpui::theme::init(cx);
            crate::components::init(cx);
            EditorSettings::init(cx, true);
        });
    }

    /// 构造默认主题选项列表（测试辅助）。
    fn default_theme_options() -> Vec<ThemeCatalogEntry> {
        vec![ThemeCatalogEntry {
            id: "inimark".into(),
            name: "Inimark".into(),
        }]
    }

    #[rgpui::test]
    fn pending_config_recovery_take_is_noop_without_registration(cx: &mut TestAppContext) {
        cx.update(|cx| {
            // 未登记过恢复提示时全局不存在，取值不得 panic。
            assert!(PendingConfigRecovery::take(cx).is_none());
        });
    }

    #[rgpui::test]
    fn pending_config_recovery_is_consumed_once(cx: &mut TestAppContext) {
        let recovery = PreferencesRecovery {
            damaged_path: PathBuf::from("/tmp/config.toml"),
            backup_path: PathBuf::from("/tmp/config.toml.bak"),
            reason: ConfigRecoveryReason::Damaged,
        };
        cx.update(|cx| {
            PendingConfigRecovery::set(cx, recovery);
            let taken = PendingConfigRecovery::take(cx).expect("recovery should be pending");
            assert_eq!(taken.damaged_path, PathBuf::from("/tmp/config.toml"));
            assert_eq!(taken.backup_path, PathBuf::from("/tmp/config.toml.bak"));
            assert!(PendingConfigRecovery::take(cx).is_none());
        });
    }

    #[test]
    fn missing_preferences_file_returns_defaults() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-missing-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = InimarkConfigDirs::from_root(&root);
        let preferences =
            read_app_preferences_with_dirs(&dirs).expect("missing preferences should load");
        assert_eq!(preferences, AppPreferences::default());
        // 默认成对槽 + System；兼容字段指向浅色槽。
        assert_eq!(preferences.appearance_mode, AppearanceMode::System);
        assert_eq!(preferences.light_theme_id, "inimark-light");
        assert_eq!(preferences.dark_theme_id, "inimark");
        assert_eq!(preferences.default_theme_id, "inimark-light");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn resolved_theme_id_follows_appearance_mode() {
        assert_eq!(
            resolved_theme_id(AppearanceMode::Light, "L", "D", true),
            "L"
        );
        assert_eq!(
            resolved_theme_id(AppearanceMode::Dark, "L", "D", false),
            "D"
        );
        assert_eq!(
            resolved_theme_id(AppearanceMode::System, "L", "D", true),
            "D"
        );
        assert_eq!(
            resolved_theme_id(AppearanceMode::System, "L", "D", false),
            "L"
        );
    }

    #[test]
    fn legacy_default_theme_id_migrates_into_paired_slots() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-theme-migrate-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);

        std::fs::write(
            dirs.app_config_file(),
            "[theme]\ndefault_theme_id = \"inimark\"\n",
        )
        .expect("legacy dark theme");
        let dark_legacy =
            read_app_preferences_with_dirs(&dirs).expect("legacy dark should migrate");
        assert_eq!(dark_legacy.appearance_mode, AppearanceMode::System);
        assert_eq!(dark_legacy.light_theme_id, "inimark-light");
        assert_eq!(dark_legacy.dark_theme_id, "inimark");
        assert_eq!(dark_legacy.default_theme_id, "inimark-light");

        std::fs::write(
            dirs.app_config_file(),
            "[theme]\ndefault_theme_id = \"custom-day\"\n",
        )
        .expect("legacy light/custom theme");
        let light_legacy =
            read_app_preferences_with_dirs(&dirs).expect("legacy light should migrate");
        assert_eq!(light_legacy.light_theme_id, "custom-day");
        assert_eq!(light_legacy.dark_theme_id, "inimark");
        assert_eq!(light_legacy.default_theme_id, "custom-day");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn content_checksum_detects_same_length_content_change() {
        let root =
            std::env::temp_dir().join(format!("inimark-preferences-hash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let path = root.join("config.toml");

        std::fs::write(&path, "[theme]\ndefault_theme_id = \"inimark\"\n").expect("write");
        let before = content_checksum(&path);
        // 等长但内容不同：mtime/长度都相同的场景靠校验和兜底。
        std::fs::write(&path, "[theme]\ndefault_theme_id = \"rumarK\"\n").expect("write");
        assert_ne!(before, content_checksum(&path));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn repeated_preference_reads_reuse_memory_cache() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-cache-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        let first = read_app_preferences_with_dirs(&dirs).expect("first read");

        let before = PREFERENCES_CACHE_HITS.load(std::sync::atomic::Ordering::Relaxed);
        let second = read_app_preferences_with_dirs(&dirs).expect("second read");
        assert_eq!(second, first);
        assert!(
            PREFERENCES_CACHE_HITS.load(std::sync::atomic::Ordering::Relaxed) > before,
            "签名未变时第二次读取应命中内存缓存"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn startup_does_not_rewrite_unchanged_config() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-no-rewrite-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        // 先跑一次启动路径，把可能存在的规范化/补默认值动作做完。
        load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["zh-CN"])
            .expect("首次启动应成功");

        let path = dirs.app_config_file();
        let mut text = std::fs::read_to_string(&path).expect("config should exist");
        text.push_str("\n# 用户手写注释：启动流程不应抹掉\n");
        std::fs::write(&path, &text).expect("追加注释");

        let (preferences, recovery) =
            load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["zh-CN"])
                .expect("再次启动应成功");
        assert!(recovery.is_none());
        assert_eq!(preferences.default_language_id, "zh-CN");
        assert_eq!(
            std::fs::read_to_string(&path).expect("读回配置"),
            text,
            "内容未变时不应触发原子写（注释也不该丢）"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saving_preferences_invalidates_cache_for_other_windows() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-invalidate-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);

        let mut preferences = read_app_preferences_with_dirs(&dirs).expect("first read");
        preferences.light_theme_id = "inimark-dark".to_string();
        preferences.sync_compat_default_theme_id_for_disk();
        save_app_preferences_with_dirs(&preferences, &dirs).expect("save preferences");

        let reloaded = read_app_preferences_with_dirs(&dirs).expect("read after save");
        assert_eq!(reloaded.light_theme_id, "inimark-dark");
        assert_eq!(reloaded.default_theme_id, "inimark-dark");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn external_preferences_edit_is_detected() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-external-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        let _ = read_app_preferences_with_dirs(&dirs).expect("seed defaults");

        std::fs::write(
            dirs.app_config_file(),
            "[theme]\ndefault_theme_id = \"inimark-dark\"\n",
        )
        .expect("external write");
        let reloaded = read_app_preferences_with_dirs(&dirs).expect("read after external edit");
        assert_eq!(reloaded.default_theme_id, "inimark-dark");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn partial_or_invalid_preferences_fall_back_by_field() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-partial-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [startup]
                open = "not-valid"

                [theme]
                default_theme_id = "inimark-light"
            "#,
        )
        .expect("preferences should be written");

        let preferences =
            read_app_preferences_with_dirs(&dirs).expect("partial preferences should load");
        assert_eq!(preferences.startup_open, StartupOpenPreference::NewFile);
        assert_eq!(preferences.default_language_id, "en-US");
        assert_eq!(preferences.default_theme_id, "inimark-light");
        assert_eq!(preferences.image_paste_behavior, ImagePasteBehavior::None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_image_paste_behavior_falls_back_to_none() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-image-invalid-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [editor]
                image_paste_behavior = "somewhere-dangerous"
            "#,
        )
        .expect("preferences should be written");

        let preferences = read_app_preferences_with_dirs(&dirs).expect("preferences should load");
        assert_eq!(preferences.image_paste_behavior, ImagePasteBehavior::None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn damaged_preferences_file_is_reported_and_backed_up() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-damaged-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        let damaged_text = "not = [valid";
        std::fs::write(dirs.app_config_file(), damaged_text)
            .expect("preferences should be written");

        // 纯读取不改写文件，但必须报错：损坏不能再被静默当成默认值。
        let err = read_app_preferences_with_dirs(&dirs)
            .expect_err("damaged preferences should be reported");
        assert!(
            err.to_string().contains("failed to parse"),
            "unexpected error: {err}"
        );

        // 启动路径会先备份原文件再重建默认配置，原内容不得丢失。
        let (preferences, recovery) =
            load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["zh-CN"])
                .expect("damaged preferences should recover");
        let recovery = recovery.expect("damaged config should report recovery");
        assert_eq!(
            std::fs::read_to_string(&recovery.backup_path).expect("backup should exist"),
            damaged_text
        );
        assert_eq!(recovery.damaged_path, dirs.app_config_file());
        assert_eq!(
            preferences.default_language_id, "zh-CN",
            "detected language should still apply"
        );
        assert_eq!(
            preferences.default_theme_id,
            AppPreferences::default().default_theme_id
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn newer_preferences_version_is_backed_up_and_replaced_with_defaults() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-future-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        let future_text = "version = 99\n";
        std::fs::write(dirs.app_config_file(), future_text).expect("preferences should be written");

        // 旧版本打开新配置：备份原文件、按默认配置重建，并登记可展示的恢复提示。
        let (preferences, recovery) =
            load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["zh-CN"])
                .expect("future version should be recovered instead of failing");
        let recovery = recovery.expect("future version should report recovery");
        assert_eq!(recovery.reason, ConfigRecoveryReason::FutureVersion);
        assert_eq!(recovery.damaged_path, dirs.app_config_file());
        assert_eq!(
            std::fs::read_to_string(&recovery.backup_path).expect("backup should exist"),
            future_text
        );
        assert_eq!(preferences.default_language_id, "zh-CN");
        assert_eq!(
            preferences.default_theme_id,
            AppPreferences::default().default_theme_id
        );
        let text = std::fs::read_to_string(dirs.app_config_file()).expect("config should exist");
        assert!(text.contains("version = 2"), "text: {text}");

        // 重建后偏好窗口的保存路径必须可用，不能再因版本检查报错。
        read_app_preferences_with_dirs(&dirs).expect("rebuilt config should be readable");
        save_preferences_from_window_with_dirs(
            StartupOpenPreference::NewFile,
            AppearanceMode::System,
            "inimark-light",
            "inimark",
            ImagePasteBehavior::None,
            LinkUpdateMode::Ask,
            true,
            AUTO_SAVE_DELAY_MS_DEFAULT,
            false,
            ExportThemeMode::FollowEditor,
            std::collections::BTreeMap::new(),
            &StatusBarPreferences::default(),
            &[],
            true,
            &dirs,
        )
        .expect("saving preferences after recovery should succeed");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_config_toc_is_migrated_to_disabled() {
        // v1 配置里的 `include_toc = true` 是旧默认值，升级后应重置为关闭并回写 v2。
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-toc-migration-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            "version = 1\n[export]\ninclude_toc = true\n",
        )
        .expect("legacy preferences should be written");

        let (preferences, _) =
            load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["zh-CN"])
                .expect("legacy config should load");
        assert!(
            !preferences.export_include_toc,
            "旧配置的目录开关应迁移为关闭"
        );
        let text = std::fs::read_to_string(dirs.app_config_file()).expect("config should exist");
        assert!(text.contains("version = 2"), "text: {text}");
        assert!(text.contains("include_toc = false"), "text: {text}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn mirror_toggle_preference_roundtrips_and_defaults_to_direct_first() {
        let defaults = AppPreferences::default();
        assert!(defaults.use_mirrors, "镜像作为直连失败后的回退默认开启");
        assert_eq!(defaults.custom_mirrors, updater::recommended_mirrors());

        let root = std::env::temp_dir().join(format!(
            "inimark-mirror-preference-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = InimarkConfigDirs::from_root(&root);
        let preferences = AppPreferences {
            use_mirrors: true,
            custom_mirrors: vec!["https://mirror.example".into()],
            ..AppPreferences::default()
        };
        save_app_preferences_with_dirs(&preferences, &dirs).expect("mirror preference should save");

        let loaded = read_app_preferences_with_dirs(&dirs).expect("mirror preference should read");
        assert!(loaded.use_mirrors);
        assert_eq!(loaded.custom_mirrors, vec!["https://mirror.example"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn auto_save_delay_helpers_normalize_and_roundtrip_parts() {
        assert_eq!(normalize_auto_save_delay_ms(0), AUTO_SAVE_DELAY_MS_MIN);
        assert_eq!(normalize_auto_save_delay_ms(499), AUTO_SAVE_DELAY_MS_MIN);
        assert_eq!(normalize_auto_save_delay_ms(500), 500);
        assert_eq!(
            normalize_auto_save_delay_ms(AUTO_SAVE_DELAY_MS_MAX + 1),
            AUTO_SAVE_DELAY_MS_MAX
        );
        assert_eq!(
            auto_save_delay_to_parts(60_000),
            (1, AutoSaveDelayUnit::Minutes)
        );
        assert_eq!(
            auto_save_delay_from_parts(1, AutoSaveDelayUnit::Minutes),
            60_000
        );
        assert_eq!(
            auto_save_delay_from_parts(0, AutoSaveDelayUnit::Seconds),
            AUTO_SAVE_DELAY_MS_DEFAULT
        );
    }

    #[test]
    fn saves_and_reads_preferences() {
        let root =
            std::env::temp_dir().join(format!("inimark-preferences-save-{}", uuid::Uuid::new_v4()));
        let dirs = InimarkConfigDirs::from_root(&root);
        let preferences = AppPreferences {
            startup_open: StartupOpenPreference::LastOpenedFile,
            default_language_id: "zh-CN".into(),
            appearance_mode: AppearanceMode::System,
            light_theme_id: "inimark-light".into(),
            dark_theme_id: "inimark".into(),
            default_theme_id: "inimark-light".into(),
            table_headers_visible: false,
            image_paste_behavior: ImagePasteBehavior::CopyToAssetsFolder,
            link_update_on_move: LinkUpdateMode::Always,
            auto_save: false,
            auto_save_delay_ms: 5000,
            export_include_toc: false,
            export_theme: ExportThemeMode::Dark,
            keybindings: BTreeMap::new(),
            status_bar: StatusBarPreferences::default(),
            custom_mirrors: Vec::new(),
            use_mirrors: false,
        };

        save_app_preferences_with_dirs(&preferences, &dirs)
            .expect("preferences should save to config.toml");
        let loaded = read_app_preferences_with_dirs(&dirs).expect("preferences should read back");
        assert_eq!(loaded, preferences);

        let text =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        assert!(text.contains("open = \"last_opened_file\""), "text: {text}");
        assert!(
            text.contains("default_language_id = \"zh-CN\""),
            "text: {text}"
        );
        assert!(
            text.contains("default_theme_id = \"inimark-light\""),
            "text: {text}"
        );
        assert!(
            text.contains("table_headers_visible = false"),
            "text: {text}"
        );
        assert!(
            text.contains("image_paste_behavior = \"copy_to_assets_folder\""),
            "text: {text}"
        );
        assert!(
            text.contains("link_update_on_move = \"always\""),
            "text: {text}"
        );
        assert!(text.contains("auto_save = false"), "text: {text}");
        assert!(text.contains("auto_save_delay_ms = 5000"), "text: {text}");
        assert!(text.contains("include_toc = false"), "text: {text}");
        assert!(text.contains("theme = \"dark\""), "text: {text}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_preferences_file_is_created_with_detected_language() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-create-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = InimarkConfigDirs::from_root(&root);
        let (preferences, recovery) =
            load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["zh-HK"])
                .expect("preferences should be created");
        assert!(recovery.is_none(), "fresh config needs no recovery");
        assert_eq!(preferences.default_language_id, "zh-CN");
        assert!(!preferences.export_include_toc, "新建配置默认不带目录");
        assert!(dirs.app_config_file().exists());
        let text =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        assert!(text.contains("[language]"), "text: {text}");
        assert!(
            text.contains("default_language_id = \"zh-CN\""),
            "text: {text}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_preferences_are_normalized_with_language() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-legacy-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("temp root should exist");
        let dirs = InimarkConfigDirs::from_root(&root);
        std::fs::write(
            dirs.app_config_file(),
            r#"
                [startup]
                open = "last_opened_file"

                [theme]
                default_theme_id = "inimark-light"
            "#,
        )
        .expect("legacy preferences should be written");

        let (preferences, recovery) =
            load_or_create_app_preferences_with_dirs_and_locales(&dirs, ["en-GB"])
                .expect("legacy preferences should normalize");
        assert!(recovery.is_none(), "legacy config needs no recovery");
        assert_eq!(
            preferences.startup_open,
            StartupOpenPreference::LastOpenedFile
        );
        assert_eq!(preferences.default_language_id, "en-US");
        assert_eq!(preferences.default_theme_id, "inimark-light");
        assert_eq!(preferences.light_theme_id, "inimark-light");
        assert_eq!(preferences.dark_theme_id, "inimark");
        assert_eq!(preferences.appearance_mode, AppearanceMode::System);
        let text =
            std::fs::read_to_string(dirs.app_config_file()).expect("config.toml should exist");
        assert!(text.contains("[language]"), "text: {text}");
        assert!(text.contains("appearance_mode = \"system\""), "text: {text}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saving_preferences_window_preserves_language() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-window-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = InimarkConfigDirs::from_root(&root);
        let preferences = AppPreferences {
            startup_open: StartupOpenPreference::NewFile,
            default_language_id: "zh-CN".into(),
            appearance_mode: AppearanceMode::Dark,
            light_theme_id: "inimark-light".into(),
            dark_theme_id: "inimark".into(),
            default_theme_id: "inimark".into(),
            table_headers_visible: true,
            image_paste_behavior: ImagePasteBehavior::None,
            link_update_on_move: LinkUpdateMode::Ask,
            auto_save: true,
            auto_save_delay_ms: AUTO_SAVE_DELAY_MS_DEFAULT,
            export_include_toc: true,
            export_theme: ExportThemeMode::FollowEditor,
            keybindings: BTreeMap::new(),
            status_bar: StatusBarPreferences::default(),
            custom_mirrors: Vec::new(),
            use_mirrors: false,
        };
        save_app_preferences_with_dirs(&preferences, &dirs)
            .expect("preferences should save to config.toml");

        let saved = save_preferences_from_window_with_dirs(
            StartupOpenPreference::LastOpenedFile,
            AppearanceMode::Light,
            "inimark-light",
            "inimark",
            ImagePasteBehavior::CopyToNamedAssetsFolder,
            LinkUpdateMode::Always,
            false,
            5000,
            false,
            ExportThemeMode::Dark,
            BTreeMap::from([("save_document".to_string(), vec!["ctrl-alt-s".to_string()])]),
            &StatusBarPreferences::default(),
            &[],
            false,
            &dirs,
        )
        .expect("window preferences should save");
        assert_eq!(saved.default_language_id, "zh-CN");
        assert_eq!(saved.startup_open, StartupOpenPreference::LastOpenedFile);
        assert_eq!(saved.appearance_mode, AppearanceMode::Light);
        assert_eq!(saved.light_theme_id, "inimark-light");
        assert_eq!(saved.default_theme_id, "inimark-light");
        assert_eq!(
            saved.image_paste_behavior,
            ImagePasteBehavior::CopyToNamedAssetsFolder
        );
        assert_eq!(saved.link_update_on_move, LinkUpdateMode::Always);
        assert!(!saved.auto_save);
        assert_eq!(saved.auto_save_delay_ms, 5000);
        assert!(!saved.export_include_toc);
        assert_eq!(saved.export_theme, ExportThemeMode::Dark);
        assert_eq!(
            saved.keybindings.get("save_document"),
            Some(&vec!["ctrl-alt-s".to_string()])
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saving_preferences_window_preserves_custom_status_bar_buttons() {
        let root = std::env::temp_dir().join(format!(
            "inimark-preferences-window-buttons-{}",
            uuid::Uuid::new_v4()
        ));
        let dirs = InimarkConfigDirs::from_root(&root);
        let custom = vec![StatusBarButton {
            id: "custom-1".into(),
            label: "Do Thing".into(),
            action_id: "inimark::do_thing".into(),
        }];
        let preferences = AppPreferences {
            status_bar: StatusBarPreferences {
                custom_buttons: custom.clone(),
                ..StatusBarPreferences::default()
            },
            ..AppPreferences::default()
        };
        save_app_preferences_with_dirs(&preferences, &dirs)
            .expect("preferences with custom buttons should save");

        // 偏好窗口不管理自定义按钮：传入空列表也不应清空磁盘上的既有配置。
        save_preferences_from_window_with_dirs(
            StartupOpenPreference::LastOpenedFile,
            AppearanceMode::System,
            "inimark-light",
            "inimark",
            ImagePasteBehavior::None,
            LinkUpdateMode::Ask,
            true,
            AUTO_SAVE_DELAY_MS_DEFAULT,
            true,
            ExportThemeMode::FollowEditor,
            BTreeMap::new(),
            &StatusBarPreferences::default(),
            &[],
            false,
            &dirs,
        )
        .expect("window preferences should save");

        let loaded = read_app_preferences_with_dirs(&dirs).expect("preferences should read back");
        assert_eq!(loaded.status_bar.custom_buttons, custom);
        let _ = std::fs::remove_dir_all(root);
    }

    #[rgpui::test]
    async fn editor_settings_global_keeps_custom_status_bar_buttons(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);
        let custom = vec![StatusBarButton {
            id: "custom-1".into(),
            label: "按钮".into(),
            action_id: "inimark::do_thing".into(),
        }];
        let status_bar = StatusBarPreferences {
            custom_buttons: custom.clone(),
            ..StatusBarPreferences::default()
        };
        cx.update(|cx| {
            // 运行时全局快照必须携带自定义按钮，否则状态栏永远拿不到它们。
            EditorSettings::set_global(cx, true, &status_bar, &[], false);
            let snapshot = EditorSettings::status_bar_preferences(cx);
            assert_eq!(snapshot.custom_buttons, custom);
        });
    }

    #[rgpui::test]
    async fn preferences_window_activates_and_focuses_on_open(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
            )
        });
        cx.run_until_parked();

        let active_window = cx.update(|cx| cx.active_window().expect("window should be active"));
        assert_eq!(active_window.window_id(), handle.window_id());
        assert!(
            handle
                .update(cx, |preferences, window, _cx| preferences
                    .focus_handle
                    .is_focused(window))
                .expect("preferences window should be updateable")
        );
        assert!(
            !handle
                .update(cx, |preferences, _window, _cx| preferences
                    .has_unsaved_changes())
                .expect("preferences window should be updateable")
        );
    }

    #[rgpui::test]
    async fn preferences_dirty_state_tracks_draft_changes(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
            )
        });
        cx.run_until_parked();

        handle
            .update(cx, |preferences, _window, _cx| {
                assert!(!preferences.has_unsaved_changes());
                preferences.startup_open = StartupOpenPreference::LastOpenedFile;
                assert!(preferences.has_unsaved_changes());
                preferences.startup_open = StartupOpenPreference::NewFile;
                assert!(!preferences.has_unsaved_changes());

                preferences.image_paste_behavior = ImagePasteBehavior::CopyToAssetsFolder;
                assert!(preferences.has_unsaved_changes());
                preferences.image_paste_behavior = ImagePasteBehavior::None;
                assert!(!preferences.has_unsaved_changes());

                preferences
                    .keybindings
                    .insert("save_document".into(), vec!["ctrl-alt-s".into()]);
                assert!(preferences.has_unsaved_changes());
            })
            .expect("preferences window should be updateable");
    }
    #[test]
    fn hotkey_key_conversion_round_trips() {
        let values = hotkey_values_from_keys(&["ctrl-a".to_string(), "ctrl-alt-s".to_string()]);
        assert_eq!(values.len(), 2);
        assert_eq!(
            hotkey_keys_from_values(&values),
            vec!["ctrl-a".to_string(), "ctrl-alt-s".to_string()]
        );
        // 解析失败的条目丢弃（如多段非修饰键）。
        assert!(hotkey_values_from_keys(&["a-b".to_string()]).is_empty());
    }

    #[rgpui::test]
    async fn hotkey_list_commit_updates_draft(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
            )
        });
        cx.run_until_parked();

        handle
            .update(cx, |preferences, _window, cx| {
                let values = hotkey_values_from_keys(&["ctrl-alt-s".to_string()]);
                assert_eq!(values.len(), 1);
                preferences.commit_hotkey_list(ShortcutCommand::SaveDocument, &values, cx);
                assert!(preferences.shortcut_error.is_none());
                assert_eq!(
                    preferences.keybindings.get("save_document"),
                    Some(&vec!["ctrl-alt-s".to_string()])
                );
                assert!(preferences.has_unsaved_changes());
            })
            .expect("preferences window should be updateable");
    }

    #[rgpui::test]
    async fn hotkey_list_conflict_reverts_and_errors(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
            )
        });
        cx.run_until_parked();

        handle
            .update(cx, |preferences, _window, cx| {
                // `ctrl-x` 已被剪切占用，给复制提交应冲突回滚。
                let values = hotkey_values_from_keys(&["ctrl-x".to_string()]);
                preferences.commit_hotkey_list(ShortcutCommand::Copy, &values, cx);
                assert!(preferences.shortcut_error.is_some());
                assert!(!preferences.keybindings.contains_key("copy"));
            })
            .expect("preferences window should be updateable");
    }

    #[rgpui::test]
    async fn applying_saved_preferences_keeps_window_open_and_focused(cx: &mut TestAppContext) {
        init_preferences_test_app(cx);

        let handle = cx.update(|cx| {
            open_preferences_window_with_state(
                cx,
                AppPreferences::default(),
                default_theme_options(),
            )
        });
        cx.run_until_parked();

        handle
            .update(cx, |preferences, window, cx| {
                preferences.startup_open = StartupOpenPreference::LastOpenedFile;
                assert!(preferences.has_unsaved_changes());
                let saved = AppPreferences {
                    startup_open: StartupOpenPreference::LastOpenedFile,
                    ..AppPreferences::default()
                };
                preferences.apply_saved_preferences(saved, Some(window), cx);
            })
            .expect("preferences window should be updateable");
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        let active_window = cx.update(|cx| cx.active_window().expect("window should be active"));
        assert_eq!(active_window.window_id(), handle.window_id());
        assert!(
            handle
                .update(cx, |preferences, window, _cx| preferences
                    .focus_handle
                    .is_focused(window))
                .expect("preferences window should remain updateable")
        );
        assert!(
            !handle
                .update(cx, |preferences, _window, _cx| preferences
                    .has_unsaved_changes())
                .expect("preferences window should remain updateable")
        );
    }
}
