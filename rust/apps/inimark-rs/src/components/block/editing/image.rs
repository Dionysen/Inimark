//! 渲染后独立图片运行时状态。

use super::*;
use crate::components::markdown::html::{HtmlImageAlign, parse_html_image_block};

/// 独立浮动图片的布局信息。
///
/// `align="left"` / `align="right"` 在 GitHub 上是 CSS float：图片浮在
/// 一侧，后继段落的文字绕排在另一侧。这里的宽度用于给浮动列定宽，
/// 让后继段落能并排铺在剩余空间里。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FloatingHtmlImage {
    /// 浮动方向（只会是左或右）。
    pub(crate) side: HtmlImageAlign,
    /// 显示宽度（已乘 `style` 缩放）。
    pub(crate) width: f32,
}

impl Block {
    /// 取图片运行时。
    pub(crate) fn image_runtime(&self) -> Option<&ImageRuntime> {
        self.image_runtime.as_ref()
    }

    /// 判断块是否为「独立浮动图片」：整块内容就是一张带 `align` 的 `<img>`。
    ///
    /// 只有整块都是这张图片时才能把后继段落并排到另一侧——块内还有其它
    /// 内容时无法拆分，只能退回普通块渲染。缺少显式 `width` 时也无法在行
    /// 计划阶段为浮动列定宽，同样退回块渲染。
    pub(crate) fn floating_html_image(&self) -> Option<FloatingHtmlImage> {
        if self.kind() != BlockKind::HtmlBlock {
            return None;
        }

        let document = self.record.html.as_ref()?;
        // 折叠结构性空白后必须只剩一个根节点，且该节点是 `img`。
        let mut image_node = None;
        for node in &document.nodes {
            if node.tag_name == "#text" && node.raw_source.chars().all(char::is_whitespace) {
                continue;
            }
            if image_node.is_some() {
                return None;
            }
            image_node = Some(node);
        }
        let image_node = image_node?;
        if image_node.tag_name != "img" {
            return None;
        }

        let parsed = parse_html_image_block(&image_node.raw_source)?;
        let side = match parsed.align {
            HtmlImageAlign::Left | HtmlImageAlign::Right => parsed.align,
            // 居中的图片本来就不浮动，保持整块渲染。
            HtmlImageAlign::Center => return None,
        };
        let width = parsed.width? * parsed.zoom_factor();
        (width > 1.0).then_some(FloatingHtmlImage { side, width })
    }

    /// 判断块能否呈现为图片。
    pub(super) fn can_present_as_image(&self) -> bool {
        self.is_table_cell()
            || matches!(
                self.kind(),
                BlockKind::Paragraph
                    | BlockKind::BulletedListItem
                    | BlockKind::NumberedListItem
                    | BlockKind::TaskListItem { .. }
            )
    }

    /// 块文本是否为渲染为独立图片部件的孤立图片。与 `showing_rendered_image` 不同，此处由标题文本推导而非计算后运行时得出，故在图片运行时重建前依然有效。
    pub(crate) fn renders_as_standalone_image(&self) -> bool {
        self.can_present_as_image() && self.standalone_image_markdown_for_runtime().is_some()
    }

    /// 计算图片运行时。
    pub(super) fn compute_image_runtime(
        &self,
        base_dir: Option<&Path>,
        syntax: ImageSyntax,
    ) -> Option<ImageRuntime> {
        let resolved_target = syntax.resolve_target(&self.image_reference_definitions)?;
        self.can_present_as_image().then(|| ImageRuntime {
            alt: syntax.alt.clone(),
            src: resolved_target.src.clone(),
            title: resolved_target.title.clone(),
            resolved_source: resolve_image_source(&resolved_target.src, base_dir),
        })
    }

    /// 按语法取图片运行时。
    pub(crate) fn image_runtime_for_syntax(&self, syntax: ImageSyntax) -> Option<ImageRuntime> {
        self.compute_image_runtime(self.image_base_dir.as_deref(), syntax)
    }

    /// 取「徽章行」里每张图片的运行时。
    ///
    /// README 顶部常见 `[![CI](徽章)](链接)` 这样一排徽章：它们既不是单张
    /// 独立图片，也不该按普通文本渲染成原始 Markdown。整行都由图片组成时
    /// 返回按顺序排好的运行时，由渲染层排成一行图片。
    pub(crate) fn badge_row_runtimes(&self) -> Option<Vec<ImageRuntime>> {
        if self.kind() != BlockKind::Paragraph || !self.record.title.has_image_marker() {
            return None;
        }

        let markdown = self.record.title.serialize_markdown();
        let images = parse_image_sequence(&markdown)?;
        // 单张图片交给独立图片渲染路径（支持点击编辑源码），这里只处理多图。
        if images.len() < 2 {
            return None;
        }

        let base_dir = self.image_base_dir.as_deref();
        let mut runtimes = Vec::with_capacity(images.len());
        for syntax in images {
            let resolved = syntax.resolve_target(&self.image_reference_definitions)?;
            runtimes.push(ImageRuntime {
                alt: syntax.alt,
                src: resolved.src.clone(),
                title: resolved.title,
                resolved_source: resolve_image_source(&resolved.src, base_dir),
            });
        }
        Some(runtimes)
    }

    /// 取图片基准目录。
    pub(crate) fn image_base_dir(&self) -> Option<&Path> {
        self.image_base_dir.as_deref()
    }

    /// 同步图片运行时。
    pub(super) fn sync_image_runtime(&mut self) {
        let next_runtime = if self.can_present_as_image() {
            self.standalone_image_markdown_for_runtime()
                .and_then(|markdown| parse_standalone_image(&markdown))
                .and_then(|syntax| {
                    self.compute_image_runtime(self.image_base_dir.as_deref(), syntax)
                })
        } else {
            None
        };

        if next_runtime.is_none() {
            self.image_edit_expanded = false;
            self.image_expand_requested = false;
        }
        self.image_runtime = next_runtime;
    }

    /// 取用于运行时的独立图片标记。
    fn standalone_image_markdown_for_runtime(&self) -> Option<String> {
        // `parse_standalone_image` 要求文本以 `![` 开头；先按片段检查两个
        // 候选来源的起始标记，绝大多数块都可直接返回，省下可见文本与
        // Markdown 两份字符串分配（大文档每块都会走到这里）。
        if !self.record.title.has_image_marker() {
            return None;
        }

        let visible = self.record.title.plain_text();
        if parse_standalone_image(&visible).is_some() {
            return Some(visible);
        }

        let serialized = self.record.title.serialize_markdown();
        parse_standalone_image(&serialized)
            .is_some()
            .then_some(serialized)
    }

    /// 请求展开图片编辑态。
    pub(crate) fn request_image_edit_expansion(&mut self) {
        if self.image_runtime.is_some() {
            self.image_expand_requested = true;
        }
    }

    /// 消费已请求的图片编辑展开。
    pub(super) fn consume_requested_image_edit_expansion(&mut self) -> bool {
        if self.image_runtime.is_some() && self.image_expand_requested && !self.image_edit_expanded
        {
            self.image_expand_requested = false;
            self.image_edit_expanded = true;
            self.reset_inline_projection();
            self.assign_collapsed_selection_offset(self.plain_len(), CaretAffinity::Default, None);
            self.cursor_blink_epoch = Instant::now();
            self.clear_vertical_motion();
            return true;
        }

        false
    }

    /// 同步图片聚焦状态。
    pub(crate) fn sync_image_focus_state(&mut self, focused: bool) -> bool {
        if self.image_runtime.is_none() {
            if self.image_edit_expanded || self.image_expand_requested {
                self.image_edit_expanded = false;
                self.image_expand_requested = false;
                self.reset_inline_projection();
                return true;
            }
            return false;
        }

        if focused {
            return self.consume_requested_image_edit_expansion();
        }

        if self.image_edit_expanded {
            self.image_edit_expanded = false;
            self.reset_inline_projection();
            return true;
        }

        false
    }

    /// 判断是否正在展示渲染图片。
    pub(crate) fn showing_rendered_image(&self) -> bool {
        self.image_runtime.is_some() && !self.is_source_raw_mode() && !self.image_edit_expanded
    }

    /// 是否为内嵌 `data:` URI 图片。
    ///
    /// 这类图片的源码是超长 base64 串，点击时不展开源码编辑（展开会把
    /// 上万字符的串摊进正文），需要编辑时从右键菜单显式进入。
    pub(crate) fn renders_embedded_image(&self) -> bool {
        self.image_runtime.as_ref().is_some_and(|runtime| {
            matches!(
                runtime.resolved_source,
                ImageResolvedSource::Embedded { .. }
            )
        })
    }

    /// 是否处于「源码行与渲染图同屏」的图片编辑态。
    ///
    /// 点击图片进入该状态：源码行叠加在渲染图上方，图片保持可见（对齐 Typora）。
    pub(crate) fn showing_image_source_with_render(&self) -> bool {
        self.image_runtime.is_some() && !self.is_source_raw_mode() && self.image_edit_expanded
    }
}
