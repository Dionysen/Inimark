//! 壳层图标工具按钮：对齐 Web chrome（默认 26px 命中区 / 14px 图标）。

use rgpui::*;

/// 壳层工具按钮边长默认（对齐 `--shell-chrome-btn-size`，主题未提供时回退）。
pub(crate) const TOOL_BUTTON_SIZE: f32 = 26.0;

/// 壳层工具按钮内图标边长默认（对齐 `--shell-chrome-icon-size`）。
pub(crate) const TOOL_BUTTON_ICON: f32 = 14.0;

/// 创建 ghost 方钮：主题尺寸优先，缺省 26×26 命中区、14px 图标。
///
/// 返回普通 [`Button`]，可继续链式 `.tooltip` / `.selected` / `.disabled` /
/// `.dropdown_menu` / `.on_click`。
///
/// 不用 [`Button::icon`]：它会把图标强制成按钮尺寸的 0.75 倍（约 19.5px）。
pub(crate) fn tool_button(id: impl Into<ElementId>, icon: impl Into<Icon>, cx: &App) -> Button {
    let size = crate::theme::chrome_px(cx, "--shell-chrome-btn-size", TOOL_BUTTON_SIZE);
    let icon_size = crate::theme::chrome_px(cx, "--shell-chrome-icon-size", TOOL_BUTTON_ICON);
    Button::new(id)
        .ghost()
        .child(icon.into().with_size(px(icon_size)))
        .size(px(size))
        .p_0()
}
