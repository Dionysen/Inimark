//! 知识层面板：把 `inimark-core` 的库、双链、标签、书签接进工作区侧栏。
//!
//! 分工很明确：索引与解析全在 `inimark-core` 里，GUI 只负责
//! 「什么时候重建索引」与「怎么把结果画出来」。这样切文件、保存、改名
//! 都只触及几条同步调用，面板本身没有自建缓存可失效。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use inimark_core::bookmark::{Bookmark, BookmarkStore};
use inimark_core::graph::Graph;
use inimark_core::session::VaultSession;
use inimark_core::tag::{TagIndex, TagSort};
use inimark_core::vault::Vault;
use inimark_core::wikilink::LinkIndex;
use rgpui::*;

use super::Editor;
use super::workspace::WorkspaceSelection;
use crate::components::tool_button;
use crate::i18n::I18nSnapshot;

/// 侧栏可切换的视图。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum KnowledgeTab {
    /// 文件树（原有能力）。
    #[default]
    Files,
    /// 跨文件搜索（原有能力）。
    Search,
    /// 标签面板。
    Tags,
    /// 书签面板。
    Bookmarks,
    /// 当前笔记的出链 / 回链（保留渲染与枚举；左栏 Tab 条暂不挂入口）。
    #[allow(dead_code)]
    Links,
}

impl KnowledgeTab {
    /// 全量枚举（含已退出左栏 Tab 条的 Links，供内部/测试使用）。
    #[allow(dead_code)]
    pub(super) const ALL: [Self; 5] = [
        Self::Files,
        Self::Search,
        Self::Tags,
        Self::Bookmarks,
        Self::Links,
    ];

    /// 左栏可见 Tab：文件 / 搜索 / 书签 / 标签（顺序对齐 Web）。
    pub(super) const LEFT_TABS: [Self; 4] = [
        Self::Files,
        Self::Search,
        Self::Bookmarks,
        Self::Tags,
    ];

    /// 文案键。
    fn label_key(self) -> &'static str {
        match self {
            Self::Files => "workspace_tab_files",
            Self::Search => "workspace_search_open",
            Self::Tags => "knowledge_tab_tags",
            Self::Bookmarks => "knowledge_tab_bookmarks",
            Self::Links => "knowledge_tab_links",
        }
    }

    /// 左栏图标；Tags 用价签 SVG（对齐 Web `tagsTabIcon`），其余用框架 IconName。
    fn icon(self) -> Icon {
        match self {
            Self::Tags => Icon::default()
                .path("icons/tag.svg")
                .data(include_bytes!("../../assets/icons/tag.svg")),
            Self::Files => Icon::new(IconName::Folder),
            Self::Search => Icon::new(IconName::Search),
            Self::Bookmarks => Icon::new(IconName::Star),
            Self::Links => Icon::new(IconName::ExternalLink),
        }
    }
}

/// 工作区侧栏的知识层状态。
#[derive(Default)]
pub(super) struct KnowledgeState {
    /// 已打开的库；`None` 表示当前没有可索引的目录。
    pub(super) vault: Option<Vault>,
    /// 双链索引（出链 / 回链 / 未解析链接）。
    links: LinkIndex,
    /// 标签索引。
    tags: TagIndex,
    /// 书签（含分组）。
    bookmarks: BookmarkStore,
    /// 库会话：当前文件、展开目录、最近打开。
    session: VaultSession,
    /// 当前侧栏视图。
    pub(super) tab: KnowledgeTab,
    /// 标签排序。
    tag_sort: TagSort,
    /// 折叠的标签（值为标签名）；默认全展开。
    collapsed_tags: BTreeSet<String>,
    /// 索引是否已建立（首次打开库时为假）。
    indexed: bool,
    /// 上次建立索引时的库根目录，用于判断要不要重建。
    indexed_root: Option<PathBuf>,
    /// 索引失败原因（读目录失败等），面板上直接显示。
    pub(super) error: Option<String>,
}

impl KnowledgeState {
    /// 切换侧栏视图。
    pub(super) fn set_tab(&mut self, tab: KnowledgeTab) {
        self.tab = tab;
    }

    /// 库根目录。
    pub(super) fn root(&self) -> Option<&Path> {
        self.vault.as_ref().map(Vault::root)
    }

    /// 当前笔记的出链、回链与未解析出链。
    pub(super) fn links_for(&self, relative: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
        let out = self
            .links
            .outlinks_of(relative)
            .iter()
            .map(|target| target.path.clone().unwrap_or_else(|| target.name.clone()))
            .collect::<Vec<_>>();
        let back = self.links.backlinks_of(relative);
        let unresolved = self.links.unresolved_outlinks(relative);
        (out, back, unresolved)
    }

    /// 打开（或切换）库根目录，并重建全部索引。
    ///
    /// 返回是否真的换了库，供调用方决定要不要重置展开状态。
    pub(super) fn open_root(&mut self, root: &Path) -> bool {
        if self.indexed_root.as_deref() == Some(root) && self.vault.is_some() {
            return false;
        }
        match Vault::open(root) {
            Ok(vault) => {
                self.session = VaultSession::load(&vault).unwrap_or_default();
                self.bookmarks = BookmarkStore::load(&vault).unwrap_or_default();
                self.vault = Some(vault);
                self.indexed_root = Some(root.to_path_buf());
                self.error = None;
                self.rebuild_index();
                true
            }
            Err(err) => {
                self.vault = None;
                self.indexed_root = None;
                self.indexed = false;
                self.error = Some(err.to_string());
                false
            }
        }
    }

    /// 重新扫描目录并重建链接 / 标签索引。
    pub(super) fn rebuild_index(&mut self) {
        let Some(vault) = self.vault.as_mut() else {
            self.indexed = false;
            return;
        };
        if let Err(err) = vault.rescan() {
            self.error = Some(err.to_string());
            self.indexed = false;
            return;
        }

        let mut links = LinkIndex::default();
        let mut tags = TagIndex::default();
        for file in vault.notes() {
            links.register_file(&file.path);
        }
        for file in vault.notes() {
            let Ok(text) = vault.read_text(&file.path) else {
                continue;
            };
            links.set_file_links(&file.path, &text);
            tags.set_file_content(&file.path, &text);
        }
        self.links = links;
        self.tags = tags;
        self.indexed = true;
        self.error = None;
    }

    /// 单篇笔记保存后增量更新它的出链与标签（不重扫整库）。
    pub(super) fn index_document(&mut self, relative: &str, text: &str) {
        if !self.indexed {
            return;
        }
        self.links.set_file_links(relative, text);
        self.tags.set_file_content(relative, text);
    }

    /// 树内新建笔记后登记到双链索引（空文亦可）。
    pub(super) fn register_new_document(&mut self, relative: &str, text: &str) {
        if !self.indexed {
            return;
        }
        self.links.register_file(relative);
        self.index_document(relative, text);
    }

    /// 文件改名 / 移动后同步索引、会话与书签。
    pub(super) fn rename_document(&mut self, from: &str, to: &str) {
        self.links.rename_file(from, to);
        self.tags.rename_file(from, to);
        self.session.rename(from, to);
        self.bookmarks.rename(from, to);
    }

    /// 文件删除后清掉索引、会话与书签痕迹。
    pub(super) fn remove_document(&mut self, relative: &str) {
        self.links.remove_file(relative);
        self.tags.remove_file(relative);
        self.bookmarks.remove(relative);
        self.session.forget_file(relative);
        self.persist_session();
        self.persist_bookmarks();
    }

    /// 只读访问链接索引（改链计划用）。
    pub(super) fn link_index(&self) -> &LinkIndex {
        &self.links
    }

    /// 按正文刷新某文件的出链（改链写回后调用）。
    pub(super) fn reindex_document_text(&mut self, relative: &str, text: &str) {
        self.index_document(relative, text);
    }

    /// 记下当前打开的笔记（写入会话）。
    pub(super) fn note_opened(&mut self, relative: &str) {
        self.session.open(relative);
        self.persist_session();
    }

    /// 落盘会话（失败不阻断编辑，只在面板上留一条提示）。
    pub(super) fn persist_session(&mut self) {
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        if let Err(err) = self.session.save(vault) {
            self.error = Some(err.to_string());
        }
    }

    /// 落盘书签。
    fn persist_bookmarks(&mut self) {
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        if let Err(err) = self.bookmarks.save(vault) {
            self.error = Some(err.to_string());
        }
    }

    /// 是否已收藏某篇笔记。
    pub(super) fn is_bookmarked(&self, relative: &str) -> bool {
        self.bookmarks
            .bookmarks
            .iter()
            .any(|bookmark| bookmark.path == relative)
    }

    /// 收藏 / 取消收藏某篇笔记。
    pub(super) fn toggle_bookmark(&mut self, relative: &str) {
        if self.is_bookmarked(relative) {
            self.bookmarks.remove(relative);
        } else {
            self.bookmarks.add(Bookmark {
                path: relative.to_string(),
                label: None,
                group: None,
                created_at: now_millis(),
            });
        }
        self.persist_bookmarks();
    }

    /// 标签面板的行：标签 + 其下笔记（折叠时省略子树）。
    fn tag_rows(&self) -> Vec<TagRow> {
        let entries = self.tags.entries(self.tag_sort);
        let names: BTreeSet<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        let mut rows = Vec::new();

        for entry in &entries {
            // 祖先标签被折叠时，整段子树都不出行。
            if self.ancestor_collapsed(&entry.name) {
                continue;
            }
            let depth = entry.name.matches('/').count();
            let leaf = entry
                .name
                .rsplit('/')
                .next()
                .unwrap_or(entry.name.as_str())
                .to_string();
            let has_children = names.iter().any(|name| entry.is_nested(name));
            rows.push(TagRow {
                name: entry.name.clone(),
                label: leaf,
                count: entry.count(),
                depth,
                has_children,
                expanded: !self.collapsed_tags.contains(&entry.name),
            });
            if self.collapsed_tags.contains(&entry.name) {
                continue;
            }
            for file in &entry.files {
                rows.push(TagRow {
                    name: file.clone(),
                    label: note_label(file),
                    count: 0,
                    depth: depth + 1,
                    has_children: false,
                    expanded: false,
                });
            }
        }
        rows
    }

    /// 是否存在被折叠的祖先标签。
    fn ancestor_collapsed(&self, name: &str) -> bool {
        self.collapsed_tags.iter().any(|collapsed| {
            name.strip_prefix(collapsed.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// 当前笔记命中的标签。
    fn active_document_tags(&self, relative: &str) -> Vec<String> {
        self.tags.tags_of(relative)
    }

    /// 切换标签折叠状态。
    fn toggle_tag(&mut self, name: &str) {
        if !self.collapsed_tags.remove(name) {
            self.collapsed_tags.insert(name.to_string());
        }
    }
}

/// 标签面板的一行。
struct TagRow {
    /// 标签名，或（笔记行时）库内相对路径。
    name: String,
    label: String,
    count: usize,
    depth: usize,
    has_children: bool,
    expanded: bool,
}

/// 笔记展示名：去掉目录与扩展名。
fn note_label(relative: &str) -> String {
    inimark_core::util::file_stem_of(relative).to_string()
}

/// 毫秒时间戳（书签排序用）。
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

impl Editor {
    /// 侧栏内当前文档的库相对路径（不在库内或未保存时为空）。
    pub(super) fn knowledge_relative_path(&self) -> Option<String> {
        let vault = self.knowledge.vault.as_ref()?;
        let path = self.file_path.as_ref()?;
        vault.relative(path)
    }

    /// 文档路径或内容变化后同步知识层索引。
    ///
    /// 只在「已保存到库内的文件」上做增量更新；未命名文档等它落盘后再说。
    pub(super) fn sync_knowledge_index(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.workspace.root.clone() else {
            return;
        };
        let switched = self.knowledge.open_root(&root);
        if let Some(relative) = self.knowledge_relative_path() {
            if switched {
                self.knowledge.note_opened(&relative);
            }
            let text = self.serialized_document_text(cx);
            self.knowledge.index_document(&relative, &text);
        }
        if switched {
            cx.notify();
        }
    }

    /// 点击侧栏标签页。
    pub(super) fn select_knowledge_tab(
        &mut self,
        tab: KnowledgeTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 搜索视图有自己的输入框与防抖任务，走原有开关逻辑。
        match tab {
            KnowledgeTab::Search => {
                self.knowledge.set_tab(KnowledgeTab::Files);
                self.open_workspace_search(window, cx);
            }
            other => {
                if self.workspace.search.is_some() {
                    self.close_workspace_search(cx);
                }
                self.knowledge.set_tab(other);
                cx.notify();
            }
        }
    }

    /// 渲染侧栏图标 Tab 条 + 右侧收起按钮（齿轮已迁至底部库坞）。
    pub(super) fn render_knowledge_tabs(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = theme;
        let active = if self.workspace.search.is_some() {
            KnowledgeTab::Search
        } else {
            self.knowledge.tab
        };
        let tabs = KnowledgeTab::LEFT_TABS.iter().copied().map(|tab| {
            let label = i18n.t(tab.label_key(), &[]);
            let button = tool_button(
                SharedString::from(format!("knowledge-tab-{tab:?}")),
                tab.icon(), cx)
            .tooltip(label.clone())
            .aria_label(label);
            let button = if tab == active {
                button.selected(true)
            } else {
                button
            };
            button.on_click(
                cx.listener(move |this, _, window, cx| this.select_knowledge_tab(tab, window, cx)),
            )
        });

        let collapse_label = i18n.t("workspace_collapse_sidebar", &[]);
        let collapse = tool_button("knowledge-sidebar-collapse", IconName::PanelLeftClose, cx)
            .tooltip(collapse_label.clone())
            .aria_label(collapse_label)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_workspace_drawer(window, cx);
            }));

        h_flex()
            .w_full()
            .items_center()
            .gap(px(2.0))
            .child(h_flex().flex_1().items_center().gap(px(2.0)).children(tabs))
            .child(collapse)
            .into_any_element()
    }

    /// 渲染标签面板：标签树 + 每个标签下的笔记。
    pub(super) fn render_knowledge_tags(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radius = crate::theme::chrome_px(cx, "--radius", 4.0);
        let pad_x = crate::theme::chrome_px(cx, "--control-padding-x", 8.0);
        let pad_y = crate::theme::chrome_px(cx, "--tree-item-padding-y", 6.0);
        let font_size = crate::theme::chrome_px(cx, "--control-font-size", 12.0);
        if self.knowledge.vault.is_none() {
            let message = i18n.t("knowledge_no_vault", &[]);
            return self.render_workspace_empty_state("", message.as_str(), theme);
        }

        let rows = self.knowledge.tag_rows();
        let active_tags = self
            .knowledge_relative_path()
            .map(|relative| self.knowledge.active_document_tags(&relative))
            .unwrap_or_default();

        let tag_text = crate::theme::markdown_color(cx, "--tag-text");
        let tag_bg = crate::theme::markdown_color(cx, "--tag-bg");
        let mut list = div().w_full().flex().flex_col().gap(px(1.0));
        if rows.is_empty() {
            list = list.child(
                div()
                    .px(px(pad_x))
                    .py(px(pad_y))
                    .text_size(px(font_size))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("knowledge_empty_tags", &[])),
            );
        }

        let mut is_note_row = false;
        for row in rows {
            // 标签行没有 `#` 前缀以外的区分，直接用行内是否有计数判断。
            let tag_row = row.count > 0 || row.has_children;
            is_note_row = !tag_row;
            let key = row.name.clone();
            let indent = pad_x + row.depth as f32 * 12.0;

            if !tag_row {
                // 笔记行：点击打开。
                list = list.child(
                    div()
                        .id(SharedString::from(format!("knowledge-tag-note-{key}")))
                        .w_full()
                        .h(px(22.0))
                        .pl(px(indent))
                        .pr(px(pad_x))
                        .rounded(px(radius))
                        .cursor_pointer()
                        .hover(|this| this.bg(theme.border))
                        .flex()
                        .items_center()
                        .text_size(px(font_size))
                        .text_color(theme.foreground)
                        .truncate()
                        .child(row.label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_knowledge_note(&key, window, cx)
                        })),
                );
                continue;
            }

            let is_active = active_tags.iter().any(|tag| tag == &key);
            let arrow = if row.has_children {
                if row.expanded { "v" } else { ">" }
            } else {
                " "
            };
            let mut label = div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(font_size))
                .text_color(if is_active {
                    tag_text
                } else {
                    theme.foreground
                })
                .truncate()
                .child(format!("{arrow} #{}", row.label));
            if is_active {
                label = label.font_weight(FontWeight::SEMIBOLD);
            }
            let toggle_key = key.clone();
            let has_children = row.has_children;
            let mut tag_item = div()
                .id(SharedString::from(format!("knowledge-tag-{key}")))
                .w_full()
                .h(px(24.0))
                .pl(px(indent))
                .pr(px(pad_x))
                .flex()
                .items_center()
                .gap(px(pad_x))
                .rounded(px(radius));
            if is_active {
                tag_item = tag_item.bg(tag_bg);
            }
            list = list.child(
                tag_item
                    .cursor_pointer()
                    .hover(|this| this.bg(theme.border))
                    .child(label)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.0))
                            .text_color(theme.muted_foreground)
                            .child(row.count.to_string()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if has_children {
                            this.knowledge.toggle_tag(&toggle_key);
                        }
                        cx.notify();
                    })),
            );
        }
        let _ = is_note_row;

        let refresh = Button::new("knowledge-tag-sort")
            .label(i18n.t("knowledge_tag_sort", &[]))
            .compact()
            .secondary()
            .on_click(cx.listener(|this, _, _, cx| {
                this.knowledge.tag_sort = match this.knowledge.tag_sort {
                    TagSort::NameAsc => TagSort::CountDesc,
                    TagSort::CountDesc => TagSort::NameAsc,
                    _ => TagSort::NameAsc,
                };
                cx.notify();
            }));

        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(pad_x))
            .px(px(pad_x))
            .py(px(pad_y))
            .child(h_flex().w_full().child(refresh))
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scrollbar()
                    .child(list),
            )
            .into_any_element()
    }

    /// 渲染书签面板。
    pub(super) fn render_knowledge_bookmarks(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radius = crate::theme::chrome_px(cx, "--radius", 4.0);
        let pad_x = crate::theme::chrome_px(cx, "--control-padding-x", 8.0);
        let pad_y = crate::theme::chrome_px(cx, "--tree-item-padding-y", 6.0);
        let font_size = crate::theme::chrome_px(cx, "--control-font-size", 12.0);
        if self.knowledge.vault.is_none() {
            let message = i18n.t("knowledge_no_vault", &[]);
            return self.render_workspace_empty_state("", message.as_str(), theme);
        }

        let current = self.knowledge_relative_path();
        let entries = self.knowledge.bookmarks.bookmarks.clone();
        let mut list = div().w_full().flex().flex_col().gap(px(1.0));
        if entries.is_empty() {
            list = list.child(
                div()
                    .px(px(pad_x))
                    .py(px(pad_y))
                    .text_size(px(font_size))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("knowledge_empty_bookmarks", &[])),
            );
        }
        for bookmark in entries {
            let label = bookmark.display_name();
            let path = bookmark.path.clone();
            let is_current = current.as_deref() == Some(path.as_str());
            let row = div()
                .id(SharedString::from(format!("knowledge-bookmark-{path}")))
                .w_full()
                .px(px(pad_x))
                .py(px(pad_y))
                .rounded(px(radius))
                .cursor_pointer()
                .hover(|this| this.bg(theme.border))
                .text_size(px(font_size))
                .text_color(theme.foreground)
                .truncate()
                .child(label);
            let row = if is_current {
                row.bg(theme.border)
            } else {
                row
            };
            list =
                list.child(row.on_click(cx.listener(move |this, _, window, cx| {
                    this.open_knowledge_note(&path, window, cx)
                })));
        }

        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scrollbar()
            .px(px(pad_x))
            .py(px(pad_y))
            .child(list)
            .into_any_element()
    }

    /// 渲染出链 / 回链面板。
    pub(super) fn render_knowledge_links(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let radius = crate::theme::chrome_px(cx, "--radius", 4.0);
        let pad_x = crate::theme::chrome_px(cx, "--control-padding-x", 8.0);
        let pad_y = crate::theme::chrome_px(cx, "--tree-item-padding-y", 6.0);
        let font_size = crate::theme::chrome_px(cx, "--control-font-size", 12.0);
        let Some(relative) = self.knowledge_relative_path() else {
            let message = i18n.t("knowledge_no_vault", &[]);
            return self.render_workspace_empty_state("", message.as_str(), theme);
        };
        let (outlinks, backlinks, unresolved) = self.knowledge.links_for(&relative);

        let mut body = div().w_full().flex().flex_col().gap(px(pad_x));
        for (title, items, muted) in [
            (i18n.t("knowledge_links_outgoing", &[]), outlinks, false),
            (i18n.t("knowledge_links_backlinks", &[]), backlinks, false),
            (i18n.t("knowledge_links_unresolved", &[]), unresolved, true),
        ] {
            let mut column = div().w_full().flex().flex_col().gap(px(1.0)).child(
                div()
                    .px(px(pad_x))
                    .pb(px(2.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(format!("{} ({})", title, items.len())),
            );
            if items.is_empty() {
                column = column.child(
                    div()
                        .px(px(pad_x))
                        .text_size(px(font_size))
                        .text_color(theme.muted_foreground)
                        .child(i18n.t("knowledge_links_empty", &[])),
                );
            }
            for item in items {
                let target = item.clone();
                let path = if muted {
                    // 未解析项只有名字，点击无从打开。
                    None
                } else {
                    Some(item.clone())
                };
                let row = div()
                    .id(SharedString::from(format!(
                        "knowledge-link-{}-{target}",
                        title.len()
                    )))
                    .w_full()
                    .px(px(pad_x))
                    .py(px(3.0))
                    .rounded(px(radius))
                    .text_size(px(font_size))
                    .text_color(if muted {
                        theme.muted_foreground
                    } else {
                        theme.accent
                    })
                    .truncate()
                    .child(target);
                let row = if muted {
                    row
                } else {
                    row.cursor_pointer()
                        .hover(|this| this.bg(theme.border))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(path) = path.clone() {
                                this.open_knowledge_note(&path, window, cx);
                            }
                        }))
                };
                column = column.child(row);
            }
            body = body.child(column);
        }

        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scrollbar()
            .px(px(pad_x))
            .py(px(pad_y))
            .child(body)
            .into_any_element()
    }

    /// 打开库内某篇笔记（相对路径，缺扩展名时补 `.md`）。
    pub(super) fn open_knowledge_note(
        &mut self,
        relative: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.knowledge.root().map(Path::to_path_buf) else {
            return;
        };
        let mut path = root.join(relative);
        if path.extension().is_none() {
            path.set_extension("md");
        }
        if !path.exists() {
            return;
        }
        self.workspace.selected = Some(WorkspaceSelection::File(path.clone()));
        self.open_workspace_file(path, window, cx);
    }

    /// 整库图谱快照（面板与导出共用同一份数据源）。
    #[allow(dead_code)]
    pub(super) fn knowledge_graph(&self) -> Graph {
        Graph::from_link_index(&self.knowledge.links)
    }
}

#[cfg(test)]
mod tests {
    // 不用 `use super::*`：那会把 `rgpui::*` 里的 `test` 属性宏一并带进来，
    // 把普通 `#[test]` 解析成 rgpui 的异步测试宏，展开时直接递归爆掉。
    use super::KnowledgeState;
    use std::path::PathBuf;

    /// 建一个带双链与嵌套标签的临时库。
    fn temp_vault(files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "inimark-knowledge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        for (relative, content) in files {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        root
    }

    const FIXTURE: &[(&str, &str)] = &[
        (
            "moc.md",
            "---
tags: [hub]
---

- [[alpha]]
- [[beta]]
#roadmap/quarterly
",
        ),
        (
            "alpha.md",
            "正文 [[moc|目录]]
#roadmap
",
        ),
        (
            "beta.md",
            "参考 [[moc]] 与 [[missing]]
",
        ),
    ];

    #[test]
    fn opening_a_root_indexes_links_and_tags() {
        let root = temp_vault(FIXTURE);
        let mut state = KnowledgeState::default();

        assert!(state.open_root(&root), "首次打开应报告换了库");
        assert!(!state.open_root(&root), "同一根目录不应重建");
        assert!(state.error.is_none(), "索引不应报错：{:?}", state.error);

        // 回链：alpha 与 beta 都指向 moc。
        let (out, back, unresolved) = state.links_for("moc.md");
        assert_eq!(out.len(), 2);
        assert_eq!(back, vec!["alpha.md".to_string(), "beta.md".to_string()]);
        assert!(unresolved.is_empty(), "moc 没有坏链：{unresolved:?}");

        // beta 的未解析出链只有 missing。
        let (_, _, unresolved) = state.links_for("beta.md");
        assert_eq!(unresolved, vec!["missing".to_string()]);

        // 标签：front matter 与行内嵌套标签都能取到。
        assert_eq!(
            state.active_document_tags("moc.md"),
            vec!["hub".to_string(), "roadmap/quarterly".to_string()]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tag_rows_nest_and_collapse() {
        let root = temp_vault(FIXTURE);
        let mut state = KnowledgeState::default();
        state.open_root(&root);

        let rows = state.tag_rows();
        // 顶层标签 + 其下笔记行；roadmap 是 roadmap/quarterly 的父级。
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert!(names.contains(&"hub"), "应有 hub：{names:?}");
        assert!(
            names.contains(&"roadmap"),
            "应有嵌套父级 roadmap：{names:?}"
        );
        assert!(
            names.contains(&"roadmap/quarterly"),
            "应有子标签：{names:?}"
        );

        let roadmap = rows.iter().find(|row| row.name == "roadmap").unwrap();
        assert!(roadmap.has_children, "roadmap 应有子标签");
        assert_eq!(roadmap.depth, 0);
        let child = rows
            .iter()
            .find(|row| row.name == "roadmap/quarterly")
            .unwrap();
        assert_eq!(child.depth, 1, "子标签缩进一级");

        // 折叠父级：子标签行消失，笔记行一并收起。
        state.toggle_tag("roadmap");
        let collapsed = state.tag_rows();
        assert!(
            !collapsed.iter().any(|row| row.name == "roadmap/quarterly"),
            "折叠后子标签应隐藏"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn bookmarks_toggle_and_persist() {
        let root = temp_vault(FIXTURE);
        let mut state = KnowledgeState::default();
        state.open_root(&root);

        assert!(!state.is_bookmarked("alpha.md"));
        state.toggle_bookmark("alpha.md");
        assert!(state.is_bookmarked("alpha.md"));

        // 落盘后重新打开库应能读回。
        drop(state);
        let mut reopened = KnowledgeState::default();
        reopened.open_root(&root);
        assert!(reopened.is_bookmarked("alpha.md"), "书签应持久化");

        reopened.toggle_bookmark("alpha.md");
        assert!(!reopened.is_bookmarked("alpha.md"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn renamed_document_keeps_its_backlinks() {
        let root = temp_vault(FIXTURE);
        let mut state = KnowledgeState::default();
        state.open_root(&root);

        // beta → gamma：beta 的入链（moc）应转到新路径上。
        state.rename_document("beta.md", "gamma.md");
        let (_, back, _) = state.links_for("gamma.md");
        assert_eq!(back, vec!["moc.md".to_string()]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_root_reports_error_without_panicking() {
        let mut state = KnowledgeState::default();
        let missing = std::env::temp_dir().join("inimark-not-a-vault-xyz");
        assert!(!state.open_root(&missing));
        assert!(state.vault.is_none());
        assert!(state.root().is_none());
    }
}
