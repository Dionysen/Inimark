//! 外观模式解析：按 Light / Dark / System 选择明暗主题槽。

use rgpui::{App, WindowAppearance};

/// 系统窗口外观是否为深色（含 VibrantDark）。
pub fn system_is_dark(cx: &App) -> bool {
    matches!(
        cx.window_appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// 按是否需要深色槽，从成对主题 id 中选出当前生效标识。
pub fn resolve_theme_id<'a>(want_dark: bool, light_id: &'a str, dark_id: &'a str) -> &'a str {
    if want_dark {
        dark_id
    } else {
        light_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_picks_slot_by_flag() {
        assert_eq!(resolve_theme_id(false, "light", "dark"), "light");
        assert_eq!(resolve_theme_id(true, "light", "dark"), "dark");
    }
}
