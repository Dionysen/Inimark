//! Inimark 主题变量真源（对齐 Web `--*` CSS 变量名）。
//!
//! 颜色与尺寸以字符串变量表存放，便于与 `inimark-theme-pack` v2 往返；
//! 应用到运行时再解析为 `Hsla` / `f32`，并映射进 rgpui `Theme` 与 `ThemeDimensions`。

use std::collections::BTreeMap;

use rgpui::{App, Global, Hsla, Theme, hsla, px, try_parse_color};

use super::ThemeDimensions;

/// 当前生效的 Inimark 主题变量与派生尺寸。
#[derive(Debug, Clone)]
pub struct ActiveThemeState {
    /// 当前主题标识（内置 id 或自定义名）。
    pub id: String,
    /// Web 对齐的变量表（含颜色与尺寸）。
    pub variables: ThemeVariableMap,
    /// 由变量表叠加默认后得到的布局尺寸。
    pub dimensions: ThemeDimensions,
}

impl Global for ActiveThemeState {}

impl ActiveThemeState {
    /// 确保全局状态存在（未 init 时用浅色内置默认）。
    pub fn ensure(cx: &mut App) -> &mut Self {
        if !cx.has_global::<Self>() {
            let variables = ThemeVariableMap::builtin_light();
            let dimensions = ThemeDimensions::DEFAULT.with_size_vars(&variables);
            cx.set_global(Self {
                id: super::THEME_ID_LIGHT.to_string(),
                variables,
                dimensions,
            });
        }
        cx.global_mut::<Self>()
    }

    /// 只读访问；尚未安装时返回 `None`。
    pub fn try_get(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }
}

/// Web 对齐的主题变量表。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeVariableMap {
    vars: BTreeMap<String, String>,
}

impl ThemeVariableMap {
    /// 从键值对构建（导入主题包时用）。
    pub fn from_records(records: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut map = Self::default();
        for (name, value) in records {
            map.set(name, value);
        }
        map
    }

    /// 写入或覆盖一个变量。
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();
        if name.is_empty() {
            return;
        }
        self.vars.insert(name, value);
    }

    /// 用另一张表覆盖同名键（缺省键保留）。
    pub fn merge_overrides(&mut self, overrides: &Self) {
        for (name, value) in &overrides.vars {
            self.vars.insert(name.clone(), value.clone());
        }
    }

    /// 以内置浅色为底，再叠加入参（主题包缺字段回退）。
    pub fn with_defaults_for_mode(overrides: &Self, dark: bool) -> Self {
        let mut base = if dark {
            Self::builtin_dark()
        } else {
            Self::builtin_light()
        };
        base.merge_overrides(overrides);
        base
    }

    /// 原始变量迭代（导出主题包）。
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.vars.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// 取原始字符串。
    pub fn get_raw(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str)
    }

    /// 解析颜色变量；失败时回退。
    pub fn color(&self, name: &str, fallback: Hsla) -> Hsla {
        self.get_raw(name)
            .and_then(|raw| parse_css_color(raw))
            .unwrap_or(fallback)
    }

    /// 解析以 px 为主的尺寸；无单位纯数字也接受。
    pub fn px_value(&self, name: &str, fallback: f32) -> f32 {
        self.get_raw(name)
            .and_then(parse_css_px)
            .unwrap_or(fallback)
    }

    /// 无单位系数（如 `--sidebar-chrome-opacity`）。
    #[allow(dead_code)]
    pub fn number(&self, name: &str, fallback: f32) -> f32 {
        self.get_raw(name)
            .and_then(|raw| raw.trim().parse::<f32>().ok())
            .unwrap_or(fallback)
    }

    /// 内置深色（对齐 Web `:root` / Ocean 默认）。
    pub fn builtin_dark() -> Self {
        Self::from_records(BUILTIN_DARK.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())))
    }

    /// 内置浅色（对齐 Web `[data-theme=light]`）。
    pub fn builtin_light() -> Self {
        Self::from_records(BUILTIN_LIGHT.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())))
    }

    /// 按亮度粗判是否深色主题（对齐 Web `inferAppThemeIsDark`）。
    pub fn infer_dark(&self) -> bool {
        let bg = self.color("--bg-primary", hsla(0.0, 0.0, 1.0, 1.0));
        bg.l < 0.5
    }
}

/// 解析 CSS 颜色字符串（hex / rgb / rgba / transparent）。
pub fn parse_css_color(raw: &str) -> Option<Hsla> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.eq_ignore_ascii_case("transparent") {
        return Some(hsla(0.0, 0.0, 0.0, 0.0));
    }
    try_parse_color(raw).ok()
}

fn parse_css_px(raw: &str) -> Option<f32> {
    let raw = raw.trim();
    if let Some(num) = raw.strip_suffix("px") {
        return num.trim().parse().ok();
    }
    if let Some(num) = raw.strip_suffix("rem") {
        return num.trim().parse::<f32>().ok().map(|v| v * 16.0);
    }
    raw.parse().ok()
}

impl ThemeDimensions {
    /// 用主题尺寸变量覆盖可映射字段；其余保持默认。
    pub fn with_size_vars(&self, vars: &ThemeVariableMap) -> Self {
        let mut d = self.clone();
        let radius = vars.px_value("--radius", d.callout_radius.min(d.code_bg_radius.max(6.0)));
        d.quote_border_width = vars.px_value("--blockquote-border-width", d.quote_border_width);
        d.quote_padding_left = vars.px_value("--padding-blockquote-x", d.quote_padding_left);
        // Web 的 blockquote y padding 映射到块纵向松紧的近似。
        let quote_y = vars.px_value("--padding-blockquote-y", d.block_padding_y);
        d.block_padding_y = quote_y;
        d.code_bg_pad_x = vars.px_value("--padding-code-inline-x", d.code_bg_pad_x);
        d.code_bg_pad_y = vars.px_value("--padding-code-inline-y", d.code_bg_pad_y);
        d.code_bg_radius = vars.px_value("--radius", d.code_bg_radius);
        d.code_language_input_radius = radius;
        d.code_language_input_border_width =
            vars.px_value("--border-width", d.code_language_input_border_width);
        d.callout_radius = vars.px_value("--radius", d.callout_radius);
        d.callout_border_width = vars.px_value("--border-width", d.callout_border_width).max(3.0);
        d.footnote_radius = radius;
        d.image_radius = vars.px_value("--radius", d.image_radius).max(8.0);
        d.dialog_radius = vars.px_value("--radius", d.dialog_radius).max(8.0);
        d.dialog_border_width = vars.px_value("--border-width", d.dialog_border_width);
        d.menu_item_radius = radius;
        d.task_checkbox_radius = (radius * 0.66).max(2.0);
        d.task_checkbox_border_width =
            vars.px_value("--border-width", d.task_checkbox_border_width);
        d.scrollbar_width = vars.px_value("--scrollbar-size", d.scrollbar_width);
        d.h1_border_width = vars.px_value("--border-width", d.h1_border_width);
        d.separator_thickness = vars.px_value("--border-width", d.separator_thickness);
        d
    }

    /// 当前生效尺寸；未安装 ActiveThemeState 时回退 `DEFAULT`。
    pub fn get(cx: &App) -> Self {
        ActiveThemeState::try_get(cx)
            .map(|state| state.dimensions.clone())
            .unwrap_or(Self::DEFAULT)
    }
}

/// 把变量表应用到 rgpui Theme + ActiveThemeState。
pub fn apply_variable_map(cx: &mut App, theme_id: &str, variables: ThemeVariableMap) {
    let dimensions = ThemeDimensions::DEFAULT.with_size_vars(&variables);
    patch_rgpui_theme(cx, &variables, &dimensions);

    let state = ActiveThemeState::ensure(cx);
    state.id = theme_id.to_string();
    state.variables = variables;
    state.dimensions = dimensions;
}

fn patch_rgpui_theme(cx: &mut App, vars: &ThemeVariableMap, dimensions: &ThemeDimensions) {
    if !cx.has_global::<Theme>() {
        return;
    }
    let theme = Theme::global_mut(cx);
    let fg = vars.color("--text-primary", theme.foreground);
    let bg = vars.color("--bg-primary", theme.background);
    let muted = vars.color("--bg-secondary", theme.muted);
    let border = vars.color("--border", theme.border);
    let accent = vars.color("--accent", theme.accent);
    let accent_hover = vars.color("--accent-hover", theme.accent);
    let danger = vars.color("--danger", theme.danger);
    let input = vars.color("--bg-input", theme.input);
    let secondary_fg = vars.color("--text-secondary", theme.muted_foreground);

    theme.background = bg;
    theme.foreground = fg;
    theme.popover = vars.color("--bg-menu", theme.popover);
    theme.popover_foreground = fg;
    theme.primary = accent;
    theme.primary_foreground = vars.color("--text-strong", theme.primary_foreground);
    theme.primary_hover = accent_hover;
    theme.secondary = muted;
    theme.secondary_foreground = secondary_fg;
    theme.muted = muted;
    theme.muted_foreground = secondary_fg;
    theme.accent = accent;
    theme.accent_foreground = theme.primary_foreground;
    theme.danger = danger;
    theme.danger_foreground = theme.primary_foreground;
    theme.border = border;
    theme.input = input;
    theme.ring = accent;
    theme.link = accent;
    theme.scrollbar = vars.color("--scrollbar-track", theme.scrollbar);
    theme.scrollbar_thumb = vars.color("--scrollbar-thumb", theme.scrollbar_thumb);

    theme.radius = px(dimensions.menu_item_radius);
    theme.radius_lg = px(dimensions.dialog_radius);
}

/// Markdown / 壳层专用色（不在 rgpui 通用字段里的）。
pub fn markdown_color(cx: &App, name: &str) -> Hsla {
    let fallback = Theme::global(cx).foreground;
    ActiveThemeState::try_get(cx)
        .map(|state| state.variables.color(name, fallback))
        .unwrap_or(fallback)
}

/// 壳层尺寸辅助：控件高度等。
pub fn chrome_px(cx: &App, name: &str, fallback: f32) -> f32 {
    ActiveThemeState::try_get(cx)
        .map(|state| state.variables.px_value(name, fallback))
        .unwrap_or(fallback)
}

/// 壳层无单位系数。
#[allow(dead_code)] // 供侧栏透明度等后续接线
pub fn chrome_number(cx: &App, name: &str, fallback: f32) -> f32 {
    ActiveThemeState::try_get(cx)
        .map(|state| state.variables.number(name, fallback))
        .unwrap_or(fallback)
}

const BUILTIN_DARK: &[(&str, &str)] = &[
    ("--bg-primary", "#1b1d24"),
    ("--bg-secondary", "#111217"),
    ("--bg-surface", "#1b1d24"),
    ("--bg-menu", "#101116"),
    ("--bg-hover", "rgba(255, 255, 255, 0.08)"),
    ("--bg-tertiary", "#1b1d24"),
    ("--bg-code", "#1f2129"),
    ("--bg-code-inline", "#181a21"),
    ("--bg-input", "#0c0c10"),
    ("--text-primary", "#c1c3c2"),
    ("--text-secondary", "#818286"),
    ("--text-tertiary", "#5c5e63"),
    ("--text-strong", "#ffffff"),
    ("--text-code", "#ebebeb"),
    ("--accent", "#74a7fe"),
    ("--accent-rgb", "116, 167, 254"),
    ("--accent-hover", "#3a88fe"),
    ("--border", "rgba(161, 161, 170, 0.14)"),
    ("--danger", "#e06c75"),
    ("--code-inline-border", "rgba(110, 115, 121, 0.277)"),
    ("--blockquote-border", "rgba(255, 255, 255, 0.15)"),
    ("--blockquote-bg", "#21232b"),
    ("--blockquote-text", "#9e9e9e"),
    ("--metadata-bg", "#1f2129"),
    ("--metadata-border", "rgba(68, 68, 68, 0.509)"),
    ("--table-header-bg", "#17191e"),
    ("--table-cell-bg", "#1f2129"),
    ("--tag-bg", "rgba(16, 111, 255, 0.171)"),
    ("--tag-text", "#6390d4"),
    ("--tag-border", "rgba(16, 111, 255, 0.345)"),
    ("--scrollbar-thumb", "#aaaaaa"),
    ("--scrollbar-thumb-hover", "#6b6b6b"),
    ("--scrollbar-track", "transparent"),
    ("--tree-indent-hint-color", "rgba(145, 145, 145, 0.159)"),
    ("--library-volume-bg", "#1b1d24"),
    ("--library-chapter-bg", "rgba(255, 255, 255, 0.025)"),
    ("--library-chapter-preview", "#5c5e63"),
    ("--library-chapter-meta", "#4a4c52"),
    ("--sidebar-chrome-opacity", "0.21"),
    ("--radius", "6px"),
    ("--border-width", "1px"),
    ("--control-height", "32px"),
    ("--control-padding-x", "10px"),
    ("--control-font-size", "13px"),
    ("--menu-item-padding-y", "6px"),
    ("--tree-item-padding-y", "5px"),
    ("--tree-indent-hint-width", "1px"),
    ("--tree-indent-hint-size", "14px"),
    ("--tree-indent-hint-visible", "1"),
    ("--padding-code-inline-y", "1px"),
    ("--padding-code-inline-x", "3px"),
    ("--code-inline-border-width", "1px"),
    ("--margin-metadata-bottom", "40px"),
    ("--blockquote-border-width", "3px"),
    ("--padding-blockquote-y", "4px"),
    ("--padding-blockquote-x", "16px"),
    ("--padding-tag-y", "2px"),
    ("--padding-tag-x", "7px"),
    ("--scrollbar-size", "6px"),
    ("--shell-chrome-btn-size", "26px"),
    ("--shell-chrome-icon-size", "14px"),
];

const BUILTIN_LIGHT: &[(&str, &str)] = &[
    ("--bg-primary", "#ffffff"),
    ("--bg-secondary", "#f8f9fb"),
    ("--bg-surface", "#fafbfc"),
    ("--bg-menu", "#ffffff"),
    ("--bg-hover", "rgba(0, 0, 0, 0.04)"),
    ("--bg-tertiary", "#f1f3f5"),
    ("--bg-code", "#f6f8fa"),
    ("--bg-code-inline", "rgba(175, 184, 193, 0.2)"),
    ("--bg-input", "#ffffff"),
    ("--text-primary", "#1f2328"),
    ("--text-secondary", "#656d76"),
    ("--text-tertiary", "#8c959f"),
    ("--text-strong", "#1f2328"),
    ("--text-code", "#0550ae"),
    ("--accent", "#0078d4"),
    ("--accent-rgb", "0, 120, 212"),
    ("--accent-hover", "#005a9e"),
    ("--border", "#e5e5e5"),
    ("--danger", "#cf222e"),
    ("--code-inline-border", "#d0d7de"),
    ("--blockquote-border", "#d0d7de"),
    ("--blockquote-bg", "transparent"),
    ("--blockquote-text", "#656d76"),
    ("--metadata-bg", "#f6f8fa"),
    ("--metadata-border", "#d0d7de"),
    ("--table-header-bg", "#f6f8fa"),
    ("--table-cell-bg", "transparent"),
    ("--tag-bg", "rgba(0, 120, 212, 0.12)"),
    ("--tag-text", "#005a9e"),
    ("--tag-border", "rgba(0, 120, 212, 0.22)"),
    ("--scrollbar-thumb", "#c8c8c8"),
    ("--scrollbar-thumb-hover", "#8c959f"),
    ("--scrollbar-track", "transparent"),
    ("--tree-indent-hint-color", "#e5e5e5"),
    ("--library-volume-bg", "#ffffff"),
    ("--library-chapter-bg", "rgba(255, 255, 255, 0.72)"),
    ("--library-chapter-preview", "#8c959f"),
    ("--library-chapter-meta", "#a0a8b0"),
    ("--sidebar-chrome-opacity", "0.21"),
    ("--radius", "6px"),
    ("--border-width", "1px"),
    ("--control-height", "32px"),
    ("--control-padding-x", "10px"),
    ("--control-font-size", "13px"),
    ("--menu-item-padding-y", "6px"),
    ("--tree-item-padding-y", "5px"),
    ("--tree-indent-hint-width", "1px"),
    ("--tree-indent-hint-size", "14px"),
    ("--tree-indent-hint-visible", "1"),
    ("--padding-code-inline-y", "1px"),
    ("--padding-code-inline-x", "3px"),
    ("--code-inline-border-width", "1px"),
    ("--margin-metadata-bottom", "40px"),
    ("--blockquote-border-width", "3px"),
    ("--padding-blockquote-y", "4px"),
    ("--padding-blockquote-x", "16px"),
    ("--padding-tag-y", "2px"),
    ("--padding-tag-x", "7px"),
    ("--scrollbar-size", "6px"),
    ("--shell-chrome-btn-size", "26px"),
    ("--shell-chrome-icon-size", "14px"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_vars_override_dimensions() {
        let mut vars = ThemeVariableMap::builtin_light();
        vars.set("--radius", "12px");
        vars.set("--blockquote-border-width", "5px");
        let d = ThemeDimensions::DEFAULT.with_size_vars(&vars);
        assert!((d.menu_item_radius - 12.0).abs() < f32::EPSILON);
        assert!((d.quote_border_width - 5.0).abs() < f32::EPSILON);
    }

    #[test]
    fn missing_fields_keep_defaults() {
        let overrides = ThemeVariableMap::from_records([("--accent".into(), "#ff0000".into())]);
        let merged = ThemeVariableMap::with_defaults_for_mode(&overrides, false);
        assert_eq!(merged.get_raw("--accent"), Some("#ff0000"));
        assert!(merged.get_raw("--bg-primary").is_some());
    }
}
