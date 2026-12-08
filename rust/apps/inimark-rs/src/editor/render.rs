//! 编辑器窗口渲染：居中可滚动块列、未保存对话框、自定义滚动条
//! 与延迟操作（焦点、滚动、保存、窗口标题）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use rgpui::*;

use super::{Editor, MountedRow};
use crate::components::CalloutVariant;
use crate::components::{
    Block, BlockKind, FloatingHtmlImage, HtmlImageAlign, NoRecentFiles, tool_button,
    update_entity_forgiving,
};
use crate::i18n::{I18nManager, I18nSnapshot};
use crate::theme::{ThemeDimensions, ThemeTypography};
use rgpui::menu::{ContextMenuExt, PopupMenu};
use rgpui::prelude::FluentBuilder as _;
use rgpui::title_bar::TitleBar;

pub(crate) const GITHUB_URL: &str = "https://github.com/launcher-rs/inimark";

/// 距视口此像素内的行保持挂载，快速滚动时提前绘制，避免露出空白边缘。
const OVERDRAW_PX: f32 = 800.0;

/// 浮动图片最多并排多少个后续段落。
///
/// 段落列比整行窄，并太多会把长正文挤成细长一列；留一点余量后剩余内容
/// 回到整行宽度，与 GitHub 上浮动结束后正文恢复满宽的观感一致。
const FLOAT_MAX_PARAGRAPHS: usize = 3;

/// 加载视图文字的透明度呼吸曲线：`delta` 在一个动画周期内 0→1 循环，
/// 本函数让透明度在 0.6~1.0 间平滑往返（两端最暗、中点最亮）。
fn loading_pulse_opacity(delta: f32) -> f32 {
    0.6 + 0.4 * (1.0 - (2.0 * delta - 1.0).abs())
}

/// 在浏览器中打开关于页的仓库链接。
pub(crate) fn open_about_github_url(cx: &mut App) {
    cx.open_url(GITHUB_URL);
}

/// 构造编辑器文本字体（含藏文回退字体）。
fn editor_text_font() -> Font {
    // 字体回退表内部为引用计数向量，每进程构建一次、每帧克隆引用，
    // 因 `editor_text_font()` 在每帧渲染中调用。
    static FALLBACKS: std::sync::OnceLock<FontFallbacks> = std::sync::OnceLock::new();
    let fallbacks = FALLBACKS
        .get_or_init(|| {
            FontFallbacks::from_fonts(tibetan_font_fallbacks_for_target_os(std::env::consts::OS))
        })
        .clone();
    let mut font = font(".SystemUIFont");
    font.fallbacks = Some(fallbacks);
    font
}

/// 按目标系统返回藏文回退字体族列表。
fn tibetan_font_fallbacks_for_target_os(target_os: &str) -> Vec<String> {
    let families = match target_os {
        "windows" => &[
            "Microsoft Himalaya",
            "Noto Serif Tibetan",
            "Noto Sans Tibetan",
            "BabelStone Tibetan",
        ][..],
        "macos" => &["Kailasa", "Noto Serif Tibetan", "Noto Sans Tibetan"][..],
        _ => &[
            "Noto Serif Tibetan",
            "Noto Sans Tibetan",
            "Microsoft Himalaya",
            "Kailasa",
            "BabelStone Tibetan",
        ][..],
    };
    families
        .iter()
        .map(|family| (*family).to_string())
        .collect()
}

/// 一行内的分段：普通块，或共用脚注外壳的连续块。
enum RowSegment {
    /// 单个块独占一行。
    Block(usize),
    /// 连续脚注块区间（含头，不含尾）。
    FootnoteGroup { start: usize, end: usize },
}

/// 行外壳的宽度约束，由行分组决定。
#[derive(Clone, Copy, Debug)]
enum RowChildWidth {
    /// 整行宽（提示框、脚注外壳内使用）。
    Full,
    /// 居中列宽。
    Column(f32),
    /// 固定像素宽（浮动图片列）。
    Fixed(f32),
    /// 吃掉剩余宽度（浮动行的段落列）。
    Fill,
}

/// 一个渲染行的分组计划。先完成分组，元素只为视口内的行构建。
enum RowPlan {
    /// 单个块独占一行。
    Single { block: usize, top_gap: f32 },
    /// 连续脚注块共用一个脚注外壳。
    Footnote {
        start: usize,
        end: usize,
        top_gap: f32,
    },
    /// 提示框外壳内的若干分块（其中可再含脚注子组）。
    Callout {
        start: usize,
        top_gap: f32,
        variant: CalloutVariant,
        segments: Vec<RowSegment>,
    },
    /// 浮动图片与其后继段落同行：图片占固定宽度的一列，段落文字在另一侧。
    ///
    /// 对应 GitHub 上 `align="left"` / `align="right"` 的 CSS float 效果，
    /// 让正文绕排在图片旁边，而不是从图片下方才开始。
    Float {
        /// 浮动图片块下标。
        image: usize,
        /// 与图片同行的段落区间起点（`image + 1`）。
        paragraph_start: usize,
        /// 与图片同行的段落区间终点（不含）。
        paragraph_end: usize,
        /// 浮动方向。
        side: HtmlImageAlign,
        /// 浮动列的显示宽度（已含块左右内边距）。
        column_width: f32,
        top_gap: f32,
    },
}

/// 可见块对应的行分组索引，按文档树结构修订缓存。
pub(super) struct RenderRowsCache {
    revision: u64,
    plans: Vec<RowPlan>,
    starts: Vec<usize>,
    top_gaps: Vec<f32>,
    first_ids: Vec<EntityId>,
}

impl RowPlan {
    /// 行首可见块下标，用作焦点行定位与行足迹的缓存键。
    fn start(&self) -> usize {
        match self {
            RowPlan::Single { block, .. } => *block,
            RowPlan::Float { image, .. } => *image,
            RowPlan::Footnote { start, .. } | RowPlan::Callout { start, .. } => *start,
        }
    }

    /// 行前导边距，占位高度需要减去挂载行自行应用的那一份。
    fn top_gap(&self) -> f32 {
        match self {
            RowPlan::Single { top_gap, .. }
            | RowPlan::Float { top_gap, .. }
            | RowPlan::Footnote { top_gap, .. }
            | RowPlan::Callout { top_gap, .. } => *top_gap,
        }
    }

    /// 本行消费到的下一个块下标（浮动行会一次吃掉图片与并排的若干段落）。
    fn next_block_index(&self) -> usize {
        match self {
            RowPlan::Float { paragraph_end, .. } => *paragraph_end,
            other => other.start() + 1,
        }
    }
}

/// 相邻行元数据，用于折叠视觉组内的间距。

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RowSpacingInfo {
    quote_group_anchor: Option<uuid::Uuid>,
    visible_quote_group_anchor: Option<uuid::Uuid>,
    callout_anchor: Option<uuid::Uuid>,
    callout_variant: Option<CalloutVariant>,
    is_callout_header: bool,
    footnote_anchor: Option<uuid::Uuid>,
    is_footnote_header: bool,
}

impl RowSpacingInfo {
    /// 从块读取相邻行间距所需的分组元数据。
    fn from_block(block: &Block) -> Self {
        Self {
            quote_group_anchor: block.quote_group_anchor,
            visible_quote_group_anchor: block.visible_quote_group_anchor,
            callout_anchor: block.callout_anchor,
            callout_variant: block.callout_variant,
            is_callout_header: block.kind().is_callout(),
            footnote_anchor: block.footnote_anchor,
            is_footnote_header: block.kind().is_footnote_definition(),
        }
    }
}

/// 计算相邻渲染行的顶部间隙（同引用组合并为零）。
fn rendered_row_top_gap(
    previous: Option<RowSpacingInfo>,
    current: RowSpacingInfo,
    default_gap: f32,
) -> f32 {
    let Some(previous) = previous else {
        return 0.0;
    };

    if previous.quote_group_anchor.is_some()
        && previous.quote_group_anchor == current.quote_group_anchor
    {
        0.0
    } else {
        default_gap
    }
}

/// 计算提示框行的顶部间隙（同组折叠，首尾用主题间距）。
fn callout_row_top_gap(
    previous: Option<RowSpacingInfo>,
    current: RowSpacingInfo,
    dimensions: &ThemeDimensions,
) -> f32 {
    let Some(previous) = previous else {
        return 0.0;
    };

    if previous.visible_quote_group_anchor.is_some()
        && previous.visible_quote_group_anchor == current.visible_quote_group_anchor
    {
        return 0.0;
    }

    if previous.is_callout_header {
        dimensions.callout_header_margin_bottom
    } else {
        dimensions.callout_body_gap
    }
}

/// 计算脚注行的顶部间隙（定义头后稍收紧）。
fn footnote_row_top_gap(previous: Option<RowSpacingInfo>, default_gap: f32) -> f32 {
    let Some(previous) = previous else {
        return 0.0;
    };

    if previous.is_footnote_header {
        default_gap * 0.75
    } else {
        default_gap
    }
}

/// 判断目标系统是否支持窗内菜单（除 macOS 外均支持）。
fn supports_in_window_menu_for_target_os(target_os: &str) -> bool {
    target_os != "macos"
}

/// 判断当前系统是否支持窗内菜单。
///
/// 沉浸式标题栏已不再绘制窗内 File/Edit；保留辅助函数供平台判定单测与后续入口复用。
#[allow(dead_code)]
fn supports_in_window_menu() -> bool {
    supports_in_window_menu_for_target_os(std::env::consts::OS)
}

/// 标题栏品牌文案（空文档时的居中标题已直接用 "Inimark"；保留常量避免散落字面量）。
#[allow(dead_code)]
const TITLEBAR_BRAND_LABEL: &str = "Inimark";

/// 把原生菜单项逐项装入框架弹出菜单（递归处理子菜单）。
/// 点击后经窗口标准分发路由到已注册的动作处理。
#[allow(dead_code)]
pub(super) fn push_owned_menu_items(
    mut menu: PopupMenu,
    items: &[OwnedMenuItem],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for item in items {
        match item {
            OwnedMenuItem::Separator => {
                menu = menu.separator();
            }
            OwnedMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => {
                // 禁用态以数据为准，空历史占位项同样置灰。
                let disabled = *disabled || action.as_ref().as_any().is::<NoRecentFiles>();
                if *checked {
                    menu = menu.menu_with_check_and_disabled(
                        name.clone(),
                        true,
                        action.boxed_clone(),
                        disabled,
                    );
                } else {
                    menu = menu.menu_with_disabled(name.clone(), action.boxed_clone(), disabled);
                }
            }
            OwnedMenuItem::Submenu(submenu) => {
                let label = submenu.name.clone();
                let sub_items = submenu.items.clone();
                menu = menu.submenu(label, window, cx, move |sub, window, cx| {
                    push_owned_menu_items(sub, &sub_items, window, cx)
                });
            }
            // 系统菜单只存在于 macOS 原生栏，窗内菜单不会遇到。
            OwnedMenuItem::SystemMenu(_) => {}
        }
    }
    menu
}

/// 构造脚注分组的外层容器样式。
fn footnote_group_shell(
    children: Vec<AnyElement>,
    theme: &Theme,
    dimensions: &ThemeDimensions,
) -> AnyElement {
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(0.0))
        .px(px(dimensions.footnote_padding_x))
        .py(px(dimensions.footnote_padding_y))
        .rounded(px(dimensions.footnote_radius))
        .border(px(1.0))
        .border_color(theme.border)
        .bg(theme.popover)
        .children(children)
        .into_any_element()
}

impl Editor {
    /// 安装窗口关闭拦截（已安装时跳过）。
    pub(crate) fn install_close_guard(&mut self, cx: &mut Context<Self>, window: &mut Window) {
        if self.close_guard_installed {
            return;
        }

        self.force_install_close_guard(cx, window);
    }

    /// 强制安装窗口关闭拦截并标记已安装。
    pub(crate) fn force_install_close_guard(
        &mut self,
        cx: &mut Context<Self>,
        window: &mut Window,
    ) {
        let editor = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            editor
                .update(cx, |this, cx| this.on_window_should_close(window, cx))
                .unwrap_or(true)
        });
        self.close_guard_installed = true;
    }

    /// 渲染外部修改/删除横幅（编辑区顶部条）。
    fn render_disk_banner(
        &self,
        theme: &rgpui::Theme,
        i18n: &crate::i18n::I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use super::active_file_sync::DiskBanner;

        if matches!(self.disk_banner, DiskBanner::None) {
            return None;
        }

        let d = &ThemeDimensions::DEFAULT;
        let t = &ThemeTypography::DEFAULT;
        let message = match &self.disk_banner {
            DiskBanner::Modified { .. } => i18n.t("disk_banner_modified", &[]),
            DiskBanner::Deleted => i18n.t("disk_banner_deleted", &[]),
            DiskBanner::None => unreachable!(),
        };

        let actions = match &self.disk_banner {
            DiskBanner::Modified { .. } => div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    Button::new("disk-banner-keep")
                        .label(i18n.t("disk_banner_keep", &[]))
                        .secondary()
                        .compact()
                        .on_click(cx.listener(Self::on_disk_banner_keep)),
                )
                .child(
                    Button::new("disk-banner-reload")
                        .label(i18n.t("disk_banner_reload", &[]))
                        .primary()
                        .compact()
                        .on_click(cx.listener(Self::on_disk_banner_reload)),
                ),
            DiskBanner::Deleted => div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    Button::new("disk-banner-close")
                        .label(i18n.t("disk_banner_close", &[]))
                        .secondary()
                        .compact()
                        .on_click(cx.listener(Self::on_disk_banner_close)),
                )
                .child(
                    Button::new("disk-banner-save-as")
                        .label(i18n.t("disk_banner_save_as", &[]))
                        .primary()
                        .compact()
                        .on_click(cx.listener(Self::on_disk_banner_save_as)),
                ),
            DiskBanner::None => unreachable!(),
        };

        Some(
            div()
                .id("disk-change-banner")
                .w_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(d.editor_padding))
                .py(px(8.0))
                .bg(theme.popover)
                .border_b(px(d.dialog_border_width))
                .border_color(theme.border)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(t.dialog_body_size))
                        .font_weight(t.dialog_button_weight)
                        .text_color(theme.foreground)
                        .child(message),
                )
                .child(actions)
                .into_any_element(),
        )
    }

    /// 应用挂起的焦点请求并聚焦对应块。
    fn apply_pending_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entity_id) = self.pending_focus.take()
            && let Some(block) = self.focusable_entity_by_id(entity_id)
        {
            let focus_handle = block.read(cx).focus_handle.clone();
            focus_handle.focus(window, cx);
        }
    }

    /// 确保聚焦光标可见，必要时滚动视口，成功返回真。
    ///
    /// 查找栏内定位时焦点仍在输入框，没有聚焦的文档块；此时回退到
    /// `active_entity_id`（最近一次定位的匹配块），否则滚动会被跳过。
    fn ensure_focused_caret_visible(&mut self, window: &Window, cx: &App) -> bool {
        let target = self.focused_edit_target(window, cx).or_else(|| {
            self.active_entity_id
                .and_then(|entity_id| self.focusable_entity_by_id(entity_id))
        });
        let Some(focused_block) = target else {
            return false;
        };
        let Some(active_bounds) =
            focused_block.read_with(cx, |block, _cx| block.active_selection_or_cursor_bounds())
        else {
            return false;
        };

        let viewport = self.scroll_handle.bounds();
        let padding = px(20.0);
        let top_limit = viewport.top() + padding;
        let bottom_limit = viewport.bottom() - padding;
        let mut offset = self.scroll_handle.offset();
        let mut changed = false;

        if active_bounds.top() < top_limit {
            offset.y += top_limit - active_bounds.top();
            changed = true;
        } else if active_bounds.bottom() > bottom_limit {
            offset.y -= active_bounds.bottom() - bottom_limit;
            changed = true;
        }

        if changed {
            let max_offset_y = self.scroll_handle.max_offset().y.max(px(0.0));
            offset.y = offset.y.min(px(0.0)).max(-max_offset_y);
            self.scroll_handle.set_offset(offset);
        }

        true
    }

    /// 应用挂起的滚动到视口请求（含布局后重试）。
    fn apply_pending_scroll_into_view(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.scrollbar_drag.is_some() {
            return;
        }

        if !self.pending_scroll_active_block_into_view {
            return;
        }

        // 占位间隔会打乱按位置索引子项的滚动，故用聚焦块边界做像素换算，其恒挂载。
        let has_bounds = self.ensure_focused_caret_visible(window, cx);
        if self.pending_scroll_recheck_after_layout {
            self.pending_scroll_recheck_after_layout = false;
            self.schedule_scroll_recheck(cx);
            return;
        }

        if !has_bounds {
            self.schedule_scroll_recheck(cx);
            return;
        }

        self.pending_scroll_active_block_into_view = false;
        self.scroll_recheck_task = None;
    }

    /// 请求下一帧重绘，让待滚动在目标块布局后重试。`render` 内调用 `cx.notify()` 会被吞掉，
    /// 若无此延迟重试，下次刷新要等外部通知（如约半秒后的光标闪烁）。
    fn schedule_scroll_recheck(&mut self, cx: &mut Context<Self>) {
        self.scroll_recheck_task = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            // 借用冲突（标题栏拖拽等嵌套派发）时跳过，下次布局/通知再重试。
            let _ = update_entity_forgiving(&this, cx, |_this, cx| cx.notify());
        }));
    }

    /// 同步挂起的保存请求。
    fn sync_pending_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_save {
            self.pending_save = false;
            self.save_document(window, cx);
        }
    }

    /// 同步挂起的另存请求。
    fn sync_pending_save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_save_as {
            self.pending_save_as = false;
            self.save_document_as(window, cx);
        }
    }

    /// 同步挂起的链接跳转确认弹窗。
    fn sync_pending_open_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.pending_open_link.take() else {
            return;
        };

        let i18n = cx.global::<I18nManager>().snapshot();
        let open_text = i18n.t("dialog_open_link_open", &[]);
        let cancel_text = i18n.t("dialog_open_link_cancel", &[]);
        let title = i18n.t("dialog_open_link_title", &[]);
        let buttons = [open_text.as_str(), cancel_text.as_str()];
        let prompt = window.prompt(
            PromptLevel::Info,
            &title,
            Some(&link.prompt_target),
            &buttons,
            cx,
        );
        let window_handle = window.window_handle();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(choice) = prompt.await else {
                return;
            };
            if choice == 0 {
                let _ = cx.update_window(window_handle, |_view: AnyView, _window, cx| {
                    cx.open_url(&link.open_target);
                });
            }
        })
        .detach();
    }

    /// 同步窗口的已编辑标记。
    fn sync_window_edited_state(&mut self, window: &mut Window) {
        if self.pending_window_edited {
            self.pending_window_edited = false;
            window.set_window_edited(true);
        }
    }

    /// 同步滚动视口尺寸（变化时请求活动块进入视口）。
    fn sync_scroll_viewport(&mut self, viewport_size: Size<Pixels>, cx: &mut Context<Self>) {
        match self.last_scroll_viewport_size {
            Some(previous) if Self::viewport_size_changed(previous, viewport_size) => {
                self.last_scroll_viewport_size = Some(viewport_size);
                self.request_active_block_scroll_into_view(cx);
            }
            Some(_) => {}
            None => {
                self.last_scroll_viewport_size = Some(viewport_size);
            }
        }
    }

    /// 同步系统窗口标题（有挂起刷新时才执行）。
    fn sync_window_title(&mut self, window: &mut Window, i18n: &I18nSnapshot) {
        if self.pending_window_title_refresh {
            self.pending_window_title_refresh = false;
            let title = Self::window_title(self.file_path.as_deref(), self.document_dirty, i18n);
            window.set_window_title(&title);
        }
    }

    /// 打开未保存修改确认框（框架 `Dialog` 三按钮；`footer` 自定义）。
    ///
    /// 隐式关闭路径全禁（`keyboard`/`overlay_closable`/`close_button`），关闭只走
    /// 三个按钮（与旧自研 overlay“点遮罩/ESC 无反应”同语义）；按钮持有实体
    /// 直连既有 `on_*` 逻辑方法（派发期间窗口正被 take，不能走
    /// `downcast` + `WindowHandle::update`），视觉关闭由各方法内的 `close_dialog` 负责。
    pub(crate) fn open_unsaved_changes_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let i18n = cx.global::<I18nManager>().snapshot();
        let title = i18n.t("dialog_unsaved_title", &[]);
        let message = i18n.t("dialog_unsaved_message", &[]);
        let cancel = i18n.t("dialog_unsaved_cancel", &[]);
        let discard = i18n.t("dialog_unsaved_discard", &[]);
        let save = i18n.t("dialog_unsaved_save", &[]);
        let width = ThemeDimensions::DEFAULT.dialog_width;
        let gap = ThemeDimensions::DEFAULT.dialog_button_gap;
        let editor = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            // 构建闭包是 `Fn`（对话框层每帧重建都会调用），内层闭包捕获先克隆为本轮局部。
            let message = message.clone();
            // 按钮路由用实体直连（见 `dialog_button_click`）。
            let cancel_editor = editor.clone();
            let discard_editor = editor.clone();
            let save_editor = editor.clone();
            dialog
                .width(px(width))
                .title(title.clone())
                .keyboard(false)
                .overlay_closable(false)
                .close_button(false)
                .content(move |content, _, cx| {
                    let theme = cx.theme().clone();
                    let t = &ThemeTypography::DEFAULT;
                    content.child(
                        div()
                            .text_size(px(t.dialog_body_size))
                            .font_weight(t.dialog_button_weight)
                            .line_height(rems(t.text_line_height))
                            .text_color(theme.foreground)
                            .child(message.clone()),
                    )
                })
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(gap))
                        .child(
                            Button::new("cancel-close-dialog")
                                .label(cancel.clone())
                                .secondary()
                                .on_click(Self::dialog_button_click(
                                    cancel_editor,
                                    Self::on_cancel_close_dialog,
                                )),
                        )
                        .child(
                            Button::new("discard-and-close-dialog")
                                .label(discard.clone())
                                .danger()
                                .on_click(Self::dialog_button_click(
                                    discard_editor,
                                    Self::on_discard_and_close,
                                )),
                        )
                        .child(
                            Button::new("save-and-close-dialog")
                                .label(save.clone())
                                .primary()
                                .on_click(Self::dialog_button_click(
                                    save_editor,
                                    Self::on_save_and_close,
                                )),
                        ),
                )
        });
    }

    /// 打开拖放文件替换确认框（框架 `Dialog` 三按钮，约束同未保存确认框）。
    pub(crate) fn open_drop_replace_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let i18n = cx.global::<I18nManager>().snapshot();
        let title = i18n.t("dialog_drop_replace_title", &[]);
        let message = i18n.t("dialog_drop_replace_message", &[]);
        let cancel = i18n.t("dialog_drop_replace_cancel", &[]);
        let discard = i18n.t("dialog_drop_replace_discard", &[]);
        let save = i18n.t("dialog_drop_replace_save", &[]);
        let width = ThemeDimensions::DEFAULT.dialog_width;
        let gap = ThemeDimensions::DEFAULT.dialog_button_gap;
        let editor = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            // 构建闭包是 `Fn`（对话框层每帧重建都会调用），内层闭包捕获先克隆为本轮局部。
            let message = message.clone();
            // 按钮路由用实体直连（见 `dialog_button_click`）。
            let cancel_editor = editor.clone();
            let discard_editor = editor.clone();
            let save_editor = editor.clone();
            dialog
                .width(px(width))
                .title(title.clone())
                .keyboard(false)
                .overlay_closable(false)
                .close_button(false)
                .content(move |content, _, cx| {
                    let theme = cx.theme().clone();
                    let t = &ThemeTypography::DEFAULT;
                    content.child(
                        div()
                            .text_size(px(t.dialog_body_size))
                            .font_weight(t.dialog_button_weight)
                            .line_height(rems(t.text_line_height))
                            .text_color(theme.foreground)
                            .child(message.clone()),
                    )
                })
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(gap))
                        .child(
                            Button::new("cancel-drop-replace-dialog")
                                .label(cancel.clone())
                                .secondary()
                                .on_click(Self::dialog_button_click(
                                    cancel_editor,
                                    Self::on_cancel_drop_replace_dialog,
                                )),
                        )
                        .child(
                            Button::new("discard-and-replace-drop-dialog")
                                .label(discard.clone())
                                .danger()
                                .on_click(Self::dialog_button_click(
                                    discard_editor,
                                    Self::on_discard_and_replace_drop,
                                )),
                        )
                        .child(
                            Button::new("save-and-replace-drop-dialog")
                                .label(save.clone())
                                .primary()
                                .on_click(Self::dialog_button_click(
                                    save_editor,
                                    Self::on_save_and_replace_drop,
                                )),
                        ),
                )
        });
    }

    /// 打开关于对话框（框架 `Dialog` 单确认按钮；内容复刻旧自研浮层）。
    pub(crate) fn open_about_dialog(&self, window: &mut Window, cx: &mut App) {
        // 未保存弹窗打开时不覆盖（与旧自研守卫同语义）。
        if self.show_unsaved_changes_dialog {
            return;
        }
        let i18n = cx.global::<I18nManager>().snapshot();
        let title = i18n.t("dialog_about_title", &[]);
        let version = format!("Inimark {}", env!("CARGO_PKG_VERSION"));
        let message = i18n.t("dialog_about_message", &[]);
        let github_label = i18n.t("dialog_about_github", &[]);
        let star = i18n.t("dialog_about_star", &[]);
        let ok = i18n.t("dialog_ok", &[]);
        let width = ThemeDimensions::DEFAULT.dialog_width;
        window.open_dialog(cx, move |dialog, _, _| {
            // 外层构建闭包是 `Fn`（对话框层每帧重建都会调用），内层
            // `content` 闭包也是 `Fn`，不能直接移出捕获变量，先克隆为本轮局部。
            let version = version.clone();
            let message = message.clone();
            let github_label = github_label.clone();
            let star = star.clone();
            dialog
                .width(px(width))
                .title(title.clone())
                .button_props(DialogButtonProps::default().ok_text(ok.clone()))
                .content(move |content, _, cx| {
                    let theme = cx.theme().clone();
                    let t = &ThemeTypography::DEFAULT;
                    let d = &ThemeDimensions::DEFAULT;
                    let body_row = |text: String| {
                        div()
                            .text_size(px(t.dialog_body_size))
                            .font_weight(t.dialog_button_weight)
                            .text_color(theme.foreground)
                            .child(text)
                    };
                    content.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(d.dialog_gap * 0.5))
                            .child(body_row(version.clone()))
                            .child(body_row(message.clone()))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(4.0))
                                    .text_size(px(t.dialog_body_size))
                                    .text_color(theme.foreground)
                                    .child(format!("{github_label}:"))
                                    .child(
                                        div()
                                            .id("about-github-link")
                                            .cursor_pointer()
                                            .text_color(theme.link)
                                            .underline()
                                            .child(GITHUB_URL)
                                            .on_click(move |_, _, cx| {
                                                open_about_github_url(cx);
                                            }),
                                    ),
                            )
                            .child(body_row(star.clone())),
                    )
                })
        });
    }
}

impl Editor {
    /// 读取某可见行的间距元数据（分组外壳内的相邻间距需要逐块回看）。
    fn row_spacing_at(
        blocks: &[super::tree::VisibleBlock],
        index: usize,
        cx: &mut Context<Self>,
    ) -> RowSpacingInfo {
        blocks[index]
            .entity
            .read_with(cx, |block, _cx| RowSpacingInfo::from_block(block))
    }

    /// 挂载单个块行：稳定 ElementId，渲染/源码双模式都挂右键。
    /// 表格单元格走表格轴菜单，不挂插入菜单；`full_width` 行由外层外壳定宽。
    fn mounted_row_element(
        &self,
        entity: &Entity<Block>,
        full_width: bool,
        gap: f32,
        centered_width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width = if full_width {
            RowChildWidth::Full
        } else {
            RowChildWidth::Column(centered_width)
        };
        self.mounted_row_child(entity, width, gap, cx)
    }

    /// 挂载单个块行，宽度约束由调用方给出（行分组自己定宽时使用）。
    fn mounted_row_child(
        &self,
        entity: &Entity<Block>,
        width: RowChildWidth,
        gap: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = div()
            .id(ElementId::Name(
                format!("editor-row-{:?}", entity.entity_id()).into(),
            ))
            .flex_shrink_0()
            .mt(px(gap))
            .child(entity.clone());
        let row = match width {
            RowChildWidth::Full => row.w_full(),
            RowChildWidth::Column(centered) => row.w(px(centered)).max_w(relative(1.0)),
            RowChildWidth::Fixed(extent) => row.w(px(extent)),
            // 浮动行的段落列：吃掉剩余宽度，且必须允许收缩，否则长文本会把
            // 图片列顶出行外（行外壳默认 `flex_shrink_0`）。
            RowChildWidth::Fill => row.flex_grow(1.0).flex_shrink().min_w(px(0.0)),
        };
        let entity_id = entity.entity_id();
        if self.table_cell_binding(entity_id).is_some() {
            return row.into_any_element();
        }
        let row_entity = cx.entity().clone();
        row.context_menu(move |menu, window, cx| {
            Self::build_insert_context_popup(menu, &row_entity, Some(entity_id), window, cx)
        })
        .into_any_element()
    }

    /// 连续脚注块的行序列，共用一个脚注外壳。
    fn footnote_rows(
        &self,
        start: usize,
        end: usize,
        blocks: &[super::tree::VisibleBlock],
        centered_width: f32,
        d: &ThemeDimensions,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::with_capacity(end - start);
        let mut previous: Option<RowSpacingInfo> = None;
        for index in start..end {
            let spacing = Self::row_spacing_at(blocks, index, cx);
            rows.push(self.mounted_row_element(
                &blocks[index].entity,
                true,
                footnote_row_top_gap(previous, d.block_gap),
                centered_width,
                cx,
            ));
            previous = Some(spacing);
        }
        rows
    }

    /// 按计划构建一行元素。窗口外的行不进入这里，因此每帧的元素分配
    /// 只与视口高度相关，与文档长度无关；块切片按行临时借用，不跨阶段驻留。
    fn build_row_element(
        &self,
        plan: &RowPlan,
        centered_width: f32,
        theme: &Theme,
        d: &ThemeDimensions,
        focus_visible_index: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocks = self.document.visible_blocks();
        let shell = |children: Vec<AnyElement>, gap: f32| {
            div()
                .w(px(centered_width))
                .max_w(relative(1.0))
                .flex_shrink_0()
                .mt(px(gap))
                .children(children)
        };
        match plan {
            RowPlan::Single { block, top_gap } => self.mounted_row_element(
                &blocks[*block].entity,
                false,
                *top_gap,
                centered_width,
                cx,
            ),
            RowPlan::Float {
                image,
                paragraph_start,
                paragraph_end,
                side,
                column_width,
                top_gap,
            } => self.float_row_element(
                *image,
                *paragraph_start,
                *paragraph_end,
                *side,
                *column_width,
                *top_gap,
                centered_width,
                d,
                focus_visible_index,
                blocks,
                cx,
            ),
            RowPlan::Footnote {
                start,
                end,
                top_gap,
            } => {
                let children = self.footnote_rows(*start, *end, blocks, centered_width, d, cx);
                shell(
                    vec![footnote_group_shell(children, theme, d).into_any_element()],
                    *top_gap,
                )
                .into_any_element()
            }
            RowPlan::Callout {
                top_gap,
                variant,
                segments,
                ..
            } => {
                let (accent, background) =
                    crate::components::callout_accent_and_background(*variant, theme);
                let mut children: Vec<AnyElement> = Vec::with_capacity(segments.len());
                let mut previous: Option<RowSpacingInfo> = None;
                for segment in segments {
                    match segment {
                        RowSegment::Block(block) => {
                            let spacing = Self::row_spacing_at(blocks, *block, cx);
                            children.push(self.mounted_row_element(
                                &blocks[*block].entity,
                                true,
                                callout_row_top_gap(previous, spacing, d),
                                centered_width,
                                cx,
                            ));
                            previous = Some(spacing);
                        }
                        RowSegment::FootnoteGroup { start, end } => {
                            let first = Self::row_spacing_at(blocks, *start, cx);
                            let inner =
                                self.footnote_rows(*start, *end, blocks, centered_width, d, cx);
                            children.push(
                                div()
                                    .w_full()
                                    .flex_shrink_0()
                                    .mt(px(callout_row_top_gap(previous, first, d)))
                                    .child(footnote_group_shell(inner, theme, d))
                                    .into_any_element(),
                            );
                            previous = Some(Self::row_spacing_at(blocks, *end - 1, cx));
                        }
                    }
                }
                div()
                    .w(px(centered_width))
                    .max_w(relative(1.0))
                    .flex_shrink_0()
                    .mt(px(*top_gap))
                    .flex()
                    .flex_col()
                    .gap(px(0.0))
                    .px(px(d.callout_padding_x))
                    .py(px(d.callout_padding_y))
                    .rounded(px(d.callout_radius))
                    .border_l(px(d.callout_border_width))
                    .border_color(accent)
                    .bg(background)
                    .children(children)
                    .into_any_element()
            }
        }
    }

    /// 构建「浮动图片 + 后继段落」行元素。
    ///
    /// 图片列按声明宽度定宽，段落列吃掉剩余宽度，顺序由浮动方向决定。以下
    /// 情况退回上下堆叠（等价于未浮动的普通块渲染）：其中任一块正被聚焦
    /// （编辑源码时窄列放不下源码行），或整篇处于源码视图。
    #[allow(clippy::too_many_arguments)]
    fn float_row_element(
        &self,
        image: usize,
        paragraph_start: usize,
        paragraph_end: usize,
        side: HtmlImageAlign,
        column_width: f32,
        top_gap: f32,
        centered_width: f32,
        d: &ThemeDimensions,
        focus_visible_index: Option<usize>,
        blocks: &[super::tree::VisibleBlock],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focused_here = matches!(
            focus_visible_index,
            Some(index) if (paragraph_start..paragraph_end).contains(&index)
        ) || focus_visible_index == Some(image);
        // `is_source_raw_mode` 对 HTML 块恒为真（按类型推导），不能用来判断
        // 「源码文档视图」；行号开关才是整篇源码视图的信号。
        let raw_mode = blocks[image].entity.read(cx).show_source_line_numbers();

        let row = div()
            .w(px(centered_width))
            .max_w(relative(1.0))
            .flex_shrink_0()
            .mt(px(top_gap))
            .flex()
            .gap(px(d.block_gap * 0.5));

        // 与图片并排的段落（按文档顺序）。
        let paragraph_blocks = &blocks[paragraph_start..paragraph_end];

        if focused_here || raw_mode {
            // 编辑态/源码视图：各段占满整行，避免窄列里放源码行。
            let mut stacked = row.flex_col().child(self.mounted_row_child(
                &blocks[image].entity,
                RowChildWidth::Full,
                0.0,
                cx,
            ));
            for block in paragraph_blocks {
                stacked = stacked.child(self.mounted_row_child(
                    &block.entity,
                    RowChildWidth::Full,
                    0.0,
                    cx,
                ));
            }
            return stacked.into_any_element();
        }

        let image_row = self.mounted_row_child(
            &blocks[image].entity,
            RowChildWidth::Fixed(column_width),
            0.0,
            cx,
        );
        let mut paragraphs = div()
            .flex()
            .flex_col()
            .flex_grow(1.0)
            .flex_shrink()
            .min_w(px(0.0));
        for block in paragraph_blocks {
            paragraphs = paragraphs.child(self.mounted_row_child(
                &block.entity,
                RowChildWidth::Fill,
                0.0,
                cx,
            ));
        }

        match side {
            // 图片靠右：段落列在前，图片列在后。
            HtmlImageAlign::Right => row
                .flex_row()
                .items_start()
                .child(paragraphs)
                .child(image_row)
                .into_any_element(),
            _ => row
                .flex_row()
                .items_start()
                .child(image_row)
                .child(paragraphs)
                .into_any_element(),
        }
    }
}

impl Editor {
    /// 构造「浮动图片 + 后继段落」行计划；不满足条件时返回 `None`。
    ///
    /// 要求后继块是普通段落（标题、列表、表格等并排会打乱阅读顺序），且
    /// 不落在提示框/脚注分组里、本身也不是独立图片。任何一条不满足都退回
    /// 逐块的行渲染，行为与改动前一致。
    ///
    /// 最多并入 [`FLOAT_MAX_PARAGRAPHS`] 个连续段落：段落列比整行窄，并太
    /// 多会把长正文挤成细长一列；留一点余量后剩余内容回到整行宽度，与
    /// GitHub 上浮动结束后正文恢复满宽的观感一致。
    fn float_row_plan(
        &self,
        index: usize,
        float: FloatingHtmlImage,
        top_gap: f32,
        block_count: usize,
        dimensions: &ThemeDimensions,
        cx: &App,
    ) -> Option<RowPlan> {
        let paragraph_start = index + 1;
        if paragraph_start >= block_count {
            return None;
        }

        let mut paragraph_end = paragraph_start;
        while paragraph_end < block_count
            && paragraph_end - paragraph_start < FLOAT_MAX_PARAGRAPHS
            && self.document.visible_blocks()[paragraph_end]
                .entity
                .read_with(cx, |block, _cx| {
                    block.kind() == BlockKind::Paragraph
                        && block.callout_anchor.is_none()
                        && block.footnote_anchor.is_none()
                        && !block.renders_as_standalone_image()
                })
        {
            paragraph_end += 1;
        }
        // 第一段都并不到一起时退回普通块渲染。
        if paragraph_end == paragraph_start {
            return None;
        }

        Some(RowPlan::Float {
            image: index,
            paragraph_start,
            paragraph_end,
            side: float.side,
            // 块外壳自带左右内边距，浮动列要把它算进去，图片才不会被压窄。
            column_width: float.width + dimensions.block_padding_x * 2.0,
            top_gap,
        })
    }

    /// 读取或重建文档行计划，普通滚动帧直接复用已缓存索引。
    fn cached_render_rows(
        &mut self,
        cx: &mut Context<Self>,
        dimensions: &ThemeDimensions,
    ) -> Arc<RenderRowsCache> {
        let revision = self.document.revision();
        if let Some(cache) = self.render_rows_cache.as_ref()
            && cache.revision == revision
        {
            return cache.clone();
        }

        let block_count = self.document.visible_block_count();
        let spacing_for = |index: usize| -> RowSpacingInfo {
            self.document.visible_blocks()[index]
                .entity
                .read_with(cx, |block, _cx| RowSpacingInfo::from_block(block))
        };
        let mut plans = Vec::new();
        let mut previous_row_spacing: Option<RowSpacingInfo> = None;
        let mut index = 0usize;
        while index < block_count {
            let first_spacing = spacing_for(index);
            let top_gap =
                rendered_row_top_gap(previous_row_spacing, first_spacing, dimensions.block_gap);

            if let (Some(callout_anchor), Some(callout_variant)) =
                (first_spacing.callout_anchor, first_spacing.callout_variant)
            {
                let mut segments = Vec::new();
                let mut group_end = index;
                while group_end < block_count
                    && spacing_for(group_end).callout_anchor == Some(callout_anchor)
                {
                    let row_spacing = spacing_for(group_end);
                    if let Some(footnote_anchor) = row_spacing.footnote_anchor {
                        let footnote_start = group_end;
                        let mut footnote_end = group_end;
                        while footnote_end < block_count
                            && spacing_for(footnote_end).callout_anchor == Some(callout_anchor)
                            && spacing_for(footnote_end).footnote_anchor == Some(footnote_anchor)
                        {
                            footnote_end += 1;
                        }
                        segments.push(RowSegment::FootnoteGroup {
                            start: footnote_start,
                            end: footnote_end,
                        });
                        group_end = footnote_end;
                    } else {
                        segments.push(RowSegment::Block(group_end));
                        group_end += 1;
                    }
                }
                plans.push(RowPlan::Callout {
                    start: index,
                    top_gap,
                    variant: callout_variant,
                    segments,
                });
                previous_row_spacing = Some(spacing_for(group_end - 1));
                index = group_end;
                continue;
            }

            if let Some(footnote_anchor) = first_spacing.footnote_anchor {
                let mut group_end = index;
                while group_end < block_count
                    && spacing_for(group_end).footnote_anchor == Some(footnote_anchor)
                {
                    group_end += 1;
                }
                plans.push(RowPlan::Footnote {
                    start: index,
                    end: group_end,
                    top_gap,
                });
                previous_row_spacing = Some(spacing_for(group_end - 1));
                index = group_end;
                continue;
            }

            // 浮动图片：整块就是一张 `align="left/right"` 的 `<img>`，且下一块
            // 是普通段落时，把两者并排成一行，让文字绕排在图片另一侧。
            if let Some(float) = self.document.visible_blocks()[index]
                .entity
                .read_with(cx, |block, _cx| block.floating_html_image())
                && let Some(plan) =
                    self.float_row_plan(index, float, top_gap, block_count, dimensions, cx)
            {
                let next_index = plan.next_block_index();
                plans.push(plan);
                previous_row_spacing = Some(spacing_for(next_index - 1));
                index = next_index;
                continue;
            }

            plans.push(RowPlan::Single {
                block: index,
                top_gap,
            });
            previous_row_spacing = Some(first_spacing);
            index += 1;
        }

        let starts: Vec<usize> = plans.iter().map(RowPlan::start).collect();
        let top_gaps: Vec<f32> = plans.iter().map(RowPlan::top_gap).collect();
        let first_ids = starts
            .iter()
            .map(|&start| self.document.visible_block_entity_id(start))
            .collect();
        let cache = Arc::new(RenderRowsCache {
            revision,
            plans,
            starts,
            top_gaps,
            first_ids,
        });
        self.render_rows_cache = Some(cache.clone());
        cache
    }

    /// 大文件分批载入期间的占位视图：旋转指示器 + 文案呼吸动画。
    ///
    /// 用框架 `Spinner`（自带无限旋转动画）与 `with_animation`（透明度呼吸）
    /// 两条动画路径替换原来的一行静态文本，使加载状态更明确。
    /// 返回 `Stateful<Div>`，与正文内容区同类型，渲染时整体替换而非叠加。
    fn render_document_loading_view(&self, theme: &Theme, i18n: &I18nSnapshot) -> Stateful<Div> {
        let message = i18n.t("message_loading_document", &[]);
        div()
            .id("document-loading-view")
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(20.0))
            .child(
                Spinner::new()
                    .with_size(ElementSize::Large)
                    // accent 是「强调背景色」，在加载区的普通背景上对比度极低，
                    // 图标几乎看不见；用主前景色确保旋转指示器清晰可辨。
                    .color(theme.foreground),
            )
            .child(
                div()
                    .text_size(px(15.0))
                    .text_color(theme.muted_foreground)
                    .child(message)
                    .with_animation(
                        "document-loading-text",
                        Animation::new(Duration::from_millis(1200))
                            .repeat()
                            .with_easing(ease_in_out),
                        |this, delta| this.opacity(loading_pulse_opacity(delta)),
                    ),
            )
    }
}

impl Render for Editor {
    /// 渲染编辑器窗口（含菜单栏、文档列、对话框与延迟同步）。
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.install_close_guard(cx, window);
        self.install_window_activation_sync(window, cx);
        // 工作区搜索命中打开的文档：载入完成后定位到匹配（大文档要等分批载入结束）。
        self.apply_pending_reveal(cx);
        self.apply_pending_focus(window, cx);
        self.apply_pending_scroll_into_view(window, cx);
        if self.should_defer_large_document_refresh() {
            self.stable_snapshot_stale = true;
            // 排期空闲刷新：输入停顿后由定时器统一计算，不占下一次按键。
            self.schedule_stale_snapshot_refresh(cx);
        } else if self.stable_snapshot_stale {
            // 首次精确映射按需刷新，空闲重绘和滚动不触发全篇派生。
        } else {
            self.last_selection_snapshot = self.capture_source_selection_snapshot(cx);
        }
        self.sync_pending_save(window, cx);
        self.sync_pending_save_as(window, cx);
        self.sync_pending_auto_save(window, cx);
        self.sync_pending_open_link(window, cx);
        self.sync_window_edited_state(window);

        let viewport_bounds = self.scroll_handle.bounds();
        let viewport_size = viewport_bounds.size;
        self.sync_scroll_viewport(viewport_size, cx);

        let theme = rgpui::Theme::global(cx).clone();
        let i18n = cx.global::<I18nManager>().snapshot();
        self.sync_window_title(window, &i18n);

        let d = &ThemeDimensions::DEFAULT;
        let editor = cx.entity().downgrade();
        let scroll_trigger_padding = (d.block_min_height * 0.75).max(16.0);
        let max_scroll_y = f32::from(self.scroll_handle.max_offset().y.max(px(0.0)));
        let viewport_height = f32::from(viewport_bounds.size.height.max(px(1.0)));
        // 末块下方留白，使最末行可滚动到视口中央，而非钉在底边。
        let scroll_beyond_bottom = viewport_height * 0.5;
        let viewport_width = f32::from(viewport_bounds.size.width.max(px(1.0)));
        let has_overflow = max_scroll_y > 0.5;

        let centered_width = Self::centered_column_width(viewport_width, &ThemeDimensions::DEFAULT);
        let current_scroll_y = (-f32::from(self.scroll_handle.offset().y)).clamp(0.0, max_scroll_y);
        let scrollbar_geometry =
            Self::scrollbar_geometry(viewport_height, max_scroll_y, current_scroll_y);
        let track_height = scrollbar_geometry.track_height;
        let thumb_height = scrollbar_geometry.thumb_height;
        let thumb_top = scrollbar_geometry.thumb_top;

        let show_custom_scrollbar = has_overflow
            && (self.scrollbar_drag.is_some()
                || self.scrollbar_hovered
                || Instant::now() <= self.scrollbar_visible_until);

        let row_cache = self.cached_render_rows(cx, d);
        let row_plans = &row_cache.plans;
        let row_starts = &row_cache.starts;
        let row_top_gaps = &row_cache.top_gaps;

        // 聚焦行恒挂载以防光标失焦，表格单元格映射到其所属表格块的行。
        let focus_visible_index = self
            .focused_edit_target_entity_id(window, cx)
            .and_then(|id| {
                self.document.visible_index_for_entity_id(id).or_else(|| {
                    self.table_cell_binding(id).and_then(|binding| {
                        self.document
                            .visible_index_for_entity_id(binding.table_block.entity_id())
                    })
                })
            });
        let focus_row = focus_visible_index.map(|visible_index| {
            row_starts
                .partition_point(|&start| start <= visible_index)
                .saturating_sub(1)
        });

        // 以行首块为键缓存行足迹。
        let row_first_ids = &row_cache.first_ids;

        // 结构修订号可直接判断行映射是否变化，避免每帧逐块比较实体标识。
        let structural_change = self.prev_render_tree_revision != Some(row_cache.revision);
        self.prev_render_tree_revision = Some(row_cache.revision);

        // 足迹仅对其测量时的列宽有效。首帧尚无滚动边界，列宽塌到一像素底线，
        // 每块每行一字换行，保留该测量会使文档尺寸永久错误。
        let width_changed = self.row_stride_width != Some(centered_width);
        if width_changed {
            self.row_stride_cache.clear();
            self.row_stride_width = Some(centered_width);
        }

        // 行结构或列宽变化时重建一次高度索引；普通滚动帧不再分配、遍历整条高度数组。
        let estimate = d.block_min_height.max(1.0);
        if structural_change || width_changed || self.row_stride_index.len() != row_first_ids.len()
        {
            self.row_stride_index.rebuild(
                row_first_ids
                    .iter()
                    .map(|id| self.row_stride_cache.get(id).copied().unwrap_or(estimate))
                    .collect(),
            );
        }

        // 滚动容器记录每个挂载子项的布局边界，相邻顶部差恰为一行足迹，
        // 缓存差值而非原始位置可保持滚动时窗口稳定。
        if !structural_change
            && !width_changed
            && let Some(prev) = self
                .prev_mounted_run
                .filter(|prev| self.mounted_run_is_addressable(*prev))
        {
            let prev_end = prev.row_end.min(row_first_ids.len());
            let row_end = prev_end.saturating_sub(1);
            for (row, row_id) in row_first_ids
                .iter()
                .enumerate()
                .take(row_end)
                .skip(prev.row_start)
            {
                let child = prev.child_base + row - prev.row_start;
                if let (Some(bounds), Some(next_bounds)) = (
                    self.scroll_handle.bounds_for_item(child),
                    self.scroll_handle.bounds_for_item(child + 1),
                ) {
                    let stride = f32::from(next_bounds.top() - bounds.top());
                    if stride > 0.0 && stride.is_finite() {
                        self.row_stride_cache.insert(*row_id, stride);
                        self.row_stride_index.update(row, stride);
                    }
                }
            }
        }

        // 仅当缓存超过存活行时，按块更替裁剪缓存。
        if self.row_stride_cache.len() > row_first_ids.len().saturating_mul(2) {
            let live: std::collections::HashSet<EntityId> = row_first_ids.iter().copied().collect();
            self.row_stride_cache.retain(|id, _| live.contains(id));
        }

        let render_window = Self::rendered_window_indexed(
            &self.row_stride_index,
            current_scroll_y,
            viewport_height,
            OVERDRAW_PX,
            focus_row,
        );

        let island = render_window.focus_island;
        let island_before_run = island.is_some_and(|island| island.row < render_window.run_start);
        // 挂载行会重应用自身边距，前一段跨度已覆盖，故占位减去其前导行的边距。
        let spacer_before = |row: usize, height: f32| -> f32 {
            match row_top_gaps.get(row) {
                Some(gap) => (height - gap).max(0.0),
                None => height,
            }
        };
        let mut block_rows: Vec<AnyElement> =
            Vec::with_capacity(render_window.run_end - render_window.run_start + 4);
        let push_spacer = |rows: &mut Vec<AnyElement>, height: f32| {
            if height > 0.5 {
                rows.push(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .h(px(height))
                        .into_any_element(),
                );
            }
        };

        // 元素只为窗口内的行构建，屏外行不再分配 ElementId 字符串与菜单闭包。
        let mut build_row = |rows: &mut Vec<AnyElement>, row: usize| {
            if let Some(plan) = row_plans.get(row) {
                rows.push(self.build_row_element(
                    plan,
                    centered_width,
                    &theme,
                    d,
                    focus_visible_index,
                    cx,
                ));
            }
        };

        if let Some(island) = island.filter(|_| island_before_run) {
            push_spacer(&mut block_rows, spacer_before(island.row, island.lead_h));
            build_row(&mut block_rows, island.row);
        }
        push_spacer(
            &mut block_rows,
            spacer_before(render_window.run_start, render_window.top_h),
        );
        let run_child_base = block_rows.len();
        for row in render_window.run_start..render_window.run_end {
            build_row(&mut block_rows, row);
        }
        if let Some(island) = island.filter(|_| !island_before_run) {
            push_spacer(&mut block_rows, spacer_before(island.row, island.lead_h));
            build_row(&mut block_rows, island.row);
        }
        push_spacer(&mut block_rows, render_window.bottom_h);
        // 下帧按子项下标读回足迹，并先校验子项数再采信。
        self.prev_mounted_run = Some(MountedRow {
            row_start: render_window.run_start,
            row_end: render_window.run_end,
            child_base: run_child_base,
            child_count: block_rows.len(),
        });

        let scroll_content = div()
            .id("editor-scroll-inner")
            .flex()
            .flex_col()
            .flex_grow(1.)
            .h_full()
            .items_center()
            .bg(theme.background)
            .overflow_y_scroll()
            .scrollbar_width(px(0.0))
            .track_scroll(&self.scroll_handle)
            .on_hover(cx.listener(Self::on_editor_hover))
            .capture_any_mouse_down(cx.listener(Self::on_editor_capture_mouse_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_editor_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_editor_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_editor_mouse_up))
            .on_scroll_wheel(cx.listener(Self::on_editor_scroll_wheel))
            .p(px(d.editor_padding))
            .pb(px(d.editor_padding
                + scroll_trigger_padding
                + scroll_beyond_bottom))
            .children(block_rows);
        // 空白处右键：追加语义的插入菜单（框架弹出菜单，定位由组件处理）。
        let empty_menu_entity = cx.entity().clone();
        let scroll_content = scroll_content.context_menu(move |menu, window, cx| {
            Self::build_insert_context_popup(menu, &empty_menu_entity, None, window, cx)
        });

        let content_area = div()
            .id("editor-scroll")
            .debug_selector(|| "editor-scroll".to_string())
            .w_full()
            .h_full()
            .flex_1()
            .min_w(px(0.0))
            .bg(theme.background)
            .relative()
            .child(scroll_content);

        let content_area = if show_custom_scrollbar {
            let scrollbar_editor = editor.clone();
            let track_origin_y = f32::from(viewport_bounds.origin.y);
            content_area.child(
                div()
                    .id("editor-scrollbar-thumb")
                    .debug_selector(|| "editor-scrollbar-thumb".to_string())
                    .absolute()
                    .occlude()
                    .top(px(thumb_top))
                    .right(px(d.scrollbar_right))
                    .w(px(d.scrollbar_width))
                    .h(px(thumb_height))
                    .rounded(px(999.0))
                    .bg(theme.scrollbar_thumb)
                    .cursor_pointer()
                    .on_hover(cx.listener(Self::on_editor_hover))
                    .on_mouse_down(MouseButton::Left, move |event, _window, cx| {
                        let pointer_offset_y =
                            f32::from(event.position.y) - track_origin_y - thumb_top;
                        let _ = scrollbar_editor.update(cx, |editor, cx| {
                            cx.stop_propagation();
                            editor.start_scrollbar_drag(
                                pointer_offset_y,
                                track_height,
                                thumb_height,
                                max_scroll_y,
                                cx,
                            );
                        });
                    })
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |_thumb_bounds, _, window, _| {
                                window.on_mouse_event({
                                    let editor = editor.clone();
                                    move |_event: &MouseUpEvent, phase, _window, cx| {
                                        if !phase.bubble() {
                                            return;
                                        }
                                        let _ = editor.update(cx, |editor, cx| {
                                            editor.end_scrollbar_drag(cx);
                                        });
                                    }
                                });

                                window.on_mouse_event({
                                    let editor = editor.clone();
                                    move |event: &MouseMoveEvent, phase, _window, cx| {
                                        if !phase.bubble() || !event.dragging() {
                                            return;
                                        }

                                        let pointer_y_in_track =
                                            f32::from(event.position.y) - track_origin_y;
                                        let _ = editor.update(cx, |editor, cx| {
                                            editor.update_scrollbar_drag(pointer_y_in_track, cx);
                                        });
                                    }
                                });
                            },
                        )
                        .size_full(),
                    ),
            )
        } else {
            content_area
        };

        // 跟随修饰键切换时重绘，使悬停链接的手形光标无需移动指针即更新。
        // 修饰键变化沿聚焦元素路径派发到根，本根为各块祖先，
        // 故一处监听覆盖编辑中任意块的链接，仅对次修饰键生效，选区中的换档不重绘。
        let follow_modifier_active = window.modifiers().secondary();

        let base = div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .relative()
            .bg(theme.background)
            // 挂在根元素上：所有块内 img 共用本窗口的有界缓存，
            // 远端图失败不再被框架永久缓存，条目数也不会无限增长。
            .image_cache(self.image_cache.clone())
            .font(editor_text_font())
            .on_modifiers_changed(move |event, window, _| {
                if event.modifiers.secondary() != follow_modifier_active {
                    window.refresh();
                }
            })
            // 挂在根元素而非滚动容器上：拖选指针移出滚动区（标题栏、状态栏）后
            // 仍能收到移动事件，越界自动滚动才知道指针的真实位置。
            .on_mouse_move(cx.listener(Self::on_editor_mouse_move))
            .capture_action(cx.listener(Self::on_copy_capture))
            .capture_action(cx.listener(Self::on_cut_capture))
            .capture_action(cx.listener(Self::on_delete_capture))
            .capture_action(cx.listener(Self::on_delete_back_capture))
            .capture_action(cx.listener(Self::on_move_left_capture))
            .capture_action(cx.listener(Self::on_move_right_capture))
            .capture_action(cx.listener(Self::on_word_move_left_capture))
            .capture_action(cx.listener(Self::on_word_move_right_capture))
            .capture_action(cx.listener(Self::on_focus_prev_capture))
            .capture_action(cx.listener(Self::on_focus_next_capture))
            .capture_action(cx.listener(Self::on_home_capture))
            .capture_action(cx.listener(Self::on_end_capture))
            .capture_key_down(cx.listener(Self::on_editor_key_down_capture))
            .can_drop(|dragged, _window, _cx| dragged.is::<ExternalPaths>())
            .on_drop::<ExternalPaths>(cx.listener(Self::on_external_paths_drop))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .on_action(cx.listener(Self::on_save_document))
            .on_action(cx.listener(Self::on_save_document_as))
            .on_action(cx.listener(Self::on_quit_application))
            .on_action(cx.listener(Self::on_close_window))
            .on_action(cx.listener(Self::on_toggle_view_mode_action))
            .on_action(cx.listener(Self::on_toggle_workspace_action))
            .on_action(cx.listener(Self::on_rename_workspace_entry_action))
            .on_action(cx.listener(Self::on_delete_workspace_entry_action))
            .on_action(cx.listener(Self::on_page_up))
            .on_action(cx.listener(Self::on_page_down))
            .on_action(cx.listener(Self::on_jump_to_top))
            .on_action(cx.listener(Self::on_jump_to_bottom))
            .on_action(cx.listener(Self::on_dismiss_transient_ui))
            .on_action(cx.listener(Self::on_install_cli_tool))
            .on_action(cx.listener(Self::on_uninstall_cli_tool))
            .on_action(cx.listener(Self::on_insert_link_action))
            .on_action(cx.listener(Self::on_insert_image_action))
            .on_action(cx.listener(Self::on_insert_table_action))
            .on_action(cx.listener(Self::on_insert_code_block_action))
            .on_action(cx.listener(Self::on_insert_math_block_action))
            .on_action(cx.listener(Self::on_insert_quote_action))
            .on_action(cx.listener(Self::on_insert_bulleted_list_action))
            .on_action(cx.listener(Self::on_insert_numbered_list_action))
            .on_action(cx.listener(Self::on_insert_task_list_action))
            .on_action(cx.listener(Self::on_insert_separator_action))
            .on_action(cx.listener(Self::on_insert_paragraph_above_action))
            .on_action(cx.listener(Self::on_insert_paragraph_below_action))
            .on_action(cx.listener(Self::on_convert_heading_1_action))
            .on_action(cx.listener(Self::on_convert_heading_2_action))
            .on_action(cx.listener(Self::on_convert_heading_3_action))
            .on_action(cx.listener(Self::on_convert_heading_4_action))
            .on_action(cx.listener(Self::on_convert_heading_5_action))
            .on_action(cx.listener(Self::on_convert_heading_6_action))
            .on_action(cx.listener(Self::on_convert_paragraph_action))
            .on_action(cx.listener(Self::on_table_insert_row_above_action))
            .on_action(cx.listener(Self::on_table_insert_row_below_action))
            .on_action(cx.listener(Self::on_table_delete_row_action))
            .on_action(cx.listener(Self::on_table_insert_column_left_action))
            .on_action(cx.listener(Self::on_table_insert_column_right_action))
            .on_action(cx.listener(Self::on_table_delete_column_action))
            .on_action(cx.listener(Self::on_table_move_row_up_action))
            .on_action(cx.listener(Self::on_table_move_row_down_action))
            .on_action(cx.listener(Self::on_table_move_column_left_action))
            .on_action(cx.listener(Self::on_table_move_column_right_action))
            .on_action(cx.listener(Self::on_table_align_column_left_action))
            .on_action(cx.listener(Self::on_table_align_column_center_action))
            .on_action(cx.listener(Self::on_table_align_column_right_action))
            .on_action(cx.listener(Self::on_toggle_table_headers_action))
            .on_action(cx.listener(Self::on_find_action));
        let workspace_width =
            self.workspace_effective_panel_width(f32::from(window.viewport_size().width));
        let is_resizing_workspace = self.workspace.resize_drag.is_some();
        let sidebar_open = self.workspace.is_open;
        // 沉浸式：TitleBar 只挂在编辑列顶，与侧栏顶栏并排；不再画 in-window File/Edit。
        // 背景与编辑区同色，并去掉底部分隔线（覆盖 rgpui 默认 border_b_1）。
        let mut titlebar = TitleBar::new().bg(theme.background).border_b(px(0.0));
        // 侧栏开时红绿灯叠在侧栏上，编辑列标题栏不再预留 80px；关侧栏时保留默认垫宽。
        if sidebar_open && cfg!(target_os = "macos") {
            titlebar = titlebar.pl(px(12.));
        }
        let expand_label = i18n.t("workspace_expand_sidebar", &[]);
        let document_label = Self::document_titlebar_label(
            self.file_path.as_deref(),
            self.document_dirty,
            &i18n,
        );
        let leading: AnyElement = if sidebar_open {
            div().flex_1().min_w(px(0.0)).into_any_element()
        } else {
            h_flex()
                .flex_1()
                .min_w(px(0.0))
                .items_center()
                .child(
                    tool_button("titlebar-expand-sidebar", IconName::PanelLeftOpen)
                        .tooltip(expand_label.clone())
                        .aria_label(expand_label)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_workspace_drawer(window, cx);
                        })),
                )
                .into_any_element()
        };
        let titlebar = titlebar.child(
            h_flex()
                .w_full()
                .h_full()
                .items_center()
                .gap(px(d.menu_bar_gap))
                .child(leading)
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(relative(0.5))
                        .px(px(8.0))
                        .text_size(px(d.titlebar_brand_text_size))
                        .line_height(relative(1.0))
                        .font_weight(rgpui::FontWeight::SEMIBOLD)
                        .text_color(theme.button_secondary_foreground)
                        .truncate()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(document_label),
                )
                .child(div().flex_1().min_w(px(0.0))),
        );
        let mut main_content = div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .min_w(px(0.0))
            .on_mouse_move(cx.listener(Self::on_workspace_panel_resize_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(Self::on_workspace_panel_resize_up),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(Self::on_workspace_panel_resize_up),
            );
        if let Some(workspace_panel) =
            self.render_workspace_panel(&theme, &i18n, workspace_width, window, cx)
        {
            // 侧边栏与正文之间的拖拽分隔条（8px 热区 + 1px 可见线，悬停/拖拽时高亮，双击恢复自动宽度）。
            let resize_handle = div()
                .id("workspace-resize-handle")
                .h_full()
                .w(px(8.0))
                .flex_shrink_0()
                .cursor_col_resize()
                .flex()
                .justify_center()
                .group("workspace-resize-handle")
                .child(
                    div()
                        .w(px(1.0))
                        .h_full()
                        .bg(if is_resizing_workspace {
                            theme.accent
                        } else {
                            theme.border
                        })
                        .group_hover("workspace-resize-handle", |this| this.bg(theme.accent)),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(Self::on_workspace_panel_resize_down),
                )
                .on_double_click(cx.listener(Self::on_workspace_panel_resize_reset));
            main_content = main_content.child(workspace_panel).child(resize_handle);
        }
        // 大文档分批载入期间用动画占位视图替换正文，避免只有一行静态文本；
        // 外壳（标题栏、工作区、状态栏）保持渲染，窗口看起来仍是完整编辑器。
        let content_area = if self.document_loading {
            self.render_document_loading_view(&theme, &i18n)
        } else {
            content_area
        };
        // 编辑列：TitleBar → 磁盘横幅 → 正文（不含侧栏）。
        let mut editor_column = div()
            .id("editor-column")
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .h_full()
            .child(titlebar);
        if let Some(banner) = self.render_disk_banner(&theme, &i18n, cx) {
            editor_column = editor_column.child(banner);
        }
        let editor_column = editor_column.child(content_area);
        let main_content = main_content.child(editor_column);
        let main_content = if let Some(outline_panel) =
            self.render_outline_sidebar(&theme, &i18n, workspace_width, cx)
        {
            main_content.child(outline_panel)
        } else {
            main_content
        };
        let base = base.child(main_content);
        let base = if let Some(find_bar) = self.render_find_bar(&theme, cx) {
            base.child(find_bar)
        } else {
            base
        };
        let base = if self.status_bar_enabled(cx) {
            base.child(self.status_bar_element(&i18n, cx))
        } else {
            base
        };
        let base = if let Some(update_dialog) = self.render_update_dialog_overlay(&i18n, cx) {
            base.child(update_dialog)
        } else {
            base
        };
        let base = if let Some(table_dialog) = self.render_table_insert_dialog_overlay(&theme, cx) {
            base.child(table_dialog)
        } else {
            base
        };
        let base = if let Some(link_dialog) = self.render_link_dialog_overlay(&theme, cx) {
            base.child(link_dialog)
        } else {
            base
        };
        // 未保存/替换确认已迁框架 `Dialog`（由对话框层渲染，此处只挂载）。
        base.when_some(Root::render_dialog_layer(window, cx), |this, layer| {
            this.child(layer)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RowSpacingInfo, callout_row_top_gap, editor_text_font, loading_pulse_opacity,
        rendered_row_top_gap, supports_in_window_menu_for_target_os,
        tibetan_font_fallbacks_for_target_os,
    };
    use crate::theme::ThemeDimensions;
    use uuid::Uuid;

    #[test]
    fn loading_pulse_opacity_breaths_between_bounds() {
        // 周期两端最暗、中点最亮，其余区间不越界。
        assert!((loading_pulse_opacity(0.0) - 0.6).abs() < 1e-6);
        assert!((loading_pulse_opacity(0.5) - 1.0).abs() < 1e-6);
        assert!((loading_pulse_opacity(1.0) - 0.6).abs() < 1e-6);
        for delta in [0.1, 0.25, 0.75, 0.9] {
            let opacity = loading_pulse_opacity(delta);
            assert!((0.6..=1.0).contains(&opacity), "opacity: {opacity}");
        }
    }

    #[test]
    fn contiguous_quote_rows_collapse_inter_row_gap() {
        let group = Uuid::new_v4();
        let gap = rendered_row_top_gap(
            Some(RowSpacingInfo {
                quote_group_anchor: Some(group),
                ..RowSpacingInfo::default()
            }),
            RowSpacingInfo {
                quote_group_anchor: Some(group),
                ..RowSpacingInfo::default()
            },
            4.0,
        );
        assert_eq!(gap, 0.0);
    }

    #[test]
    fn editor_text_font_keeps_system_ui_as_primary_family() {
        assert_eq!(editor_text_font().family.to_string(), ".SystemUIFont");
    }

    #[test]
    fn tibetan_font_fallbacks_prioritize_platform_defaults() {
        assert_eq!(
            tibetan_font_fallbacks_for_target_os("windows")
                .first()
                .map(String::as_str),
            Some("Microsoft Himalaya")
        );
        assert_eq!(
            tibetan_font_fallbacks_for_target_os("macos")
                .first()
                .map(String::as_str),
            Some("Kailasa")
        );
        assert_eq!(
            tibetan_font_fallbacks_for_target_os("linux")
                .first()
                .map(String::as_str),
            Some("Noto Serif Tibetan")
        );
        assert_eq!(
            tibetan_font_fallbacks_for_target_os("unknown")
                .first()
                .map(String::as_str),
            Some("Noto Serif Tibetan")
        );
    }

    #[test]
    fn nested_quote_separator_row_keeps_outer_group_gap_collapsed() {
        let group = Uuid::new_v4();
        let gap = rendered_row_top_gap(
            Some(RowSpacingInfo {
                quote_group_anchor: Some(group),
                ..RowSpacingInfo::default()
            }),
            RowSpacingInfo {
                quote_group_anchor: Some(group),
                ..RowSpacingInfo::default()
            },
            4.0,
        );
        assert_eq!(gap, 0.0);
    }

    #[test]
    fn distinct_quote_groups_keep_default_gap() {
        let gap = rendered_row_top_gap(
            Some(RowSpacingInfo {
                quote_group_anchor: Some(Uuid::new_v4()),
                ..RowSpacingInfo::default()
            }),
            RowSpacingInfo {
                quote_group_anchor: Some(Uuid::new_v4()),
                ..RowSpacingInfo::default()
            },
            4.0,
        );
        assert_eq!(gap, 4.0);
    }

    #[test]
    fn non_quote_rows_keep_default_gap() {
        let gap = rendered_row_top_gap(
            Some(RowSpacingInfo {
                quote_group_anchor: None,
                ..RowSpacingInfo::default()
            }),
            RowSpacingInfo {
                quote_group_anchor: Some(Uuid::new_v4()),
                ..RowSpacingInfo::default()
            },
            4.0,
        );
        assert_eq!(gap, 4.0);
    }

    #[test]
    fn callout_inner_spacing_uses_header_and_body_tokens() {
        let dimensions = &ThemeDimensions::DEFAULT;

        let header_gap = callout_row_top_gap(
            Some(RowSpacingInfo {
                is_callout_header: true,
                ..RowSpacingInfo::default()
            }),
            RowSpacingInfo::default(),
            dimensions,
        );
        let body_gap = callout_row_top_gap(
            Some(RowSpacingInfo {
                is_callout_header: false,
                ..RowSpacingInfo::default()
            }),
            RowSpacingInfo::default(),
            dimensions,
        );

        assert_eq!(header_gap, dimensions.callout_header_margin_bottom);
        assert_eq!(body_gap, dimensions.callout_body_gap);
    }

    #[test]
    fn nested_quote_rows_inside_callout_collapse_body_gap() {
        let dimensions = &ThemeDimensions::DEFAULT;
        let group = Uuid::new_v4();

        let gap = callout_row_top_gap(
            Some(RowSpacingInfo {
                is_callout_header: false,
                visible_quote_group_anchor: Some(group),
                ..RowSpacingInfo::default()
            }),
            RowSpacingInfo {
                visible_quote_group_anchor: Some(group),
                ..RowSpacingInfo::default()
            },
            dimensions,
        );

        assert_eq!(gap, 0.0);
    }

    #[test]
    fn in_window_menu_is_enabled_for_every_target_except_macos() {
        for target_os in [
            "windows",
            "linux",
            "freebsd",
            "openbsd",
            "netbsd",
            "dragonfly",
            "solaris",
            "illumos",
            "android",
            "unknown",
        ] {
            assert!(
                supports_in_window_menu_for_target_os(target_os),
                "{target_os} should use the in-window fallback menu"
            );
        }
        assert!(!supports_in_window_menu_for_target_os("macos"));
    }
}
