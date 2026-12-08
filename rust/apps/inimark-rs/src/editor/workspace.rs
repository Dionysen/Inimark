//! 轻量工作区面板状态、文件树扫描与大纲解析。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::StreamExt as _;
use rgpui::input_ui::{Input, InputEvent, InputState};
use rgpui::list::ListItem;
use rgpui::prelude::FluentBuilder as _;
use rgpui::tree::{Tree, TreeEntry, TreeEvent, TreeItem, TreeState};
use rgpui::*;

use super::{BlockKind, Editor, PendingReveal, SelectionUndoSnapshot};
use crate::components::tool_button;
use crate::i18n::I18nSnapshot;
use crate::theme::{ThemeDimensions, ThemeTypography};

const WORKSPACE_TARGET_RATIO: f32 = 0.15;
const WORKSPACE_MIN_WIDTH: f32 = 240.0;
const WORKSPACE_MAX_WIDTH: f32 = 360.0;
/// 用户拖拽时允许的宽度范围（比自动档更宽，窄屏/宽屏都可用）。
pub(super) const WORKSPACE_PANEL_RESIZE_MIN_WIDTH: f32 = 180.0;
pub(super) const WORKSPACE_PANEL_RESIZE_MAX_WIDTH: f32 = 560.0;

/// 侧栏顶栏空白区拖窗状态（对齐 rgpui `TitleBar` 的 should_move 状态机）。
struct SidebarTitlebarDrag {
    should_move: bool,
}
/// 左侧拖拽分隔条宽度（与渲染处的热区保持一致）。
const WORKSPACE_RESIZE_HANDLE_WIDTH: f32 = 8.0;
/// 左右两块面板同时打开时，正文至少要留出的宽度。
const CONTENT_MIN_WIDTH_WITH_BOTH_PANELS: f32 = 360.0;
/// 同上场景下每块面板的最小宽度：宁可正文略窄，也不把面板压成一条缝。
const SIDE_PANEL_MIN_WIDTH_WITH_BOTH: f32 = 140.0;
const WORKSPACE_ROW_HEIGHT: f32 = 28.0;
const WORKSPACE_ROW_INDENT: f32 = 18.0;
/// 工作区扫描的最大递归深度：深层目录不再展开，避免卡住 UI。
const WORKSPACE_SCAN_MAX_DEPTH: usize = 12;
/// 单个目录最多读取的条目数，超大目录只取前一批。
const WORKSPACE_SCAN_MAX_ENTRIES: usize = 2000;
/// 工作区搜索：连续输入时的防抖间隔，避免逐字触发全盘扫描。
const WORKSPACE_SEARCH_DEBOUNCE: Duration = Duration::from_millis(200);
/// 工作区搜索最多保留的命中数，超出时明确提示结果被截断。
const WORKSPACE_SEARCH_MAX_HITS: usize = 500;
/// 命中预览在匹配文本前后保留的字符数。
const WORKSPACE_SEARCH_PREVIEW_BEFORE: usize = 32;
const WORKSPACE_SEARCH_PREVIEW_AFTER: usize = 120;
/// 版本控制 / 依赖 / 构建产物目录：文件树里没有 Markdown 内容价值，直接跳过。
const WORKSPACE_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".idea",
    ".vscode",
    ".next",
    ".cache",
];

#[derive(Clone)]
pub(super) struct WorkspaceSearchHit {
    pub(super) path: PathBuf,
    pub(super) line: usize,
    /// 围绕匹配截取的上下文，避免长行使命中不可见。
    pub(super) preview: String,
    /// 匹配在 `preview` 中的字符位置（不是字节位置，便于按字符切片）。
    pub(super) match_start: usize,
    pub(super) match_len: usize,
}

#[derive(Clone, Copy, Default)]
struct WorkspaceSearchOptions {
    match_case: bool,
    whole_word: bool,
}

struct WorkspaceSearchOutcome {
    truncated: bool,
}

enum WorkspaceSearchMessage {
    Batch(Vec<WorkspaceSearchHit>),
    Finished(std::result::Result<WorkspaceSearchOutcome, String>),
}

/// 工作区侧栏里的跨文件搜索结果视图。
///
/// 早先它是独立窗口：点开命中会新开一个编辑器窗口，既没有关闭按钮，
/// 也无法把光标定位到匹配处。改成侧栏内视图后，命中点击复用文件树同一条
/// 打开路径（当前窗口换文档 + 定位到匹配），不再派生窗口。
pub(super) struct WorkspaceSearchView {
    pub(super) query: Entity<InputState>,
    hits: Vec<WorkspaceSearchHit>,
    status: String,
    options: WorkspaceSearchOptions,
    truncated: bool,
    searching: bool,
    /// 搜索代数：查询变化后丢弃上一轮仍在排队的批次结果。
    generation: u64,
    /// 输入变化后的防抖任务；drop 即取消上一轮排队。
    debounce_task: Option<Task<()>>,
    search_task: Option<Task<()>>,
}

/// 在源码文本中定位「最接近第 `line` 行」的查询匹配。
///
/// 工作区搜索按原始文件行号记录命中，而文档内源码经过规范化，行号可能小幅
/// 漂移，因此优先取同行匹配，退化时取行号最接近的一个。返回的区间可直接交给
/// 选区快照做高亮与滚动。
pub(super) fn locate_source_match(
    source: &str,
    query: &str,
    line: usize,
    match_case: bool,
    whole_word: bool,
) -> Option<std::ops::Range<usize>> {
    let matches = Editor::compute_find_matches(source, query, match_case, whole_word);
    if matches.is_empty() {
        return None;
    }
    // 行首偏移表：用二分把匹配的字节偏移换算成 1 基行号。
    let mut line_starts = vec![0usize];
    for (index, ch) in source.char_indices() {
        if ch == '\n' {
            line_starts.push(index + 1);
        }
    }
    let line_of = |offset: usize| line_starts.partition_point(|start| *start <= offset);
    let target = line.max(1);
    matches
        .into_iter()
        .min_by_key(|range| line_of(range.start).abs_diff(target))
}

fn search_workspace(
    root: &Path,
    query: &str,
    options: WorkspaceSearchOptions,
    mut on_hit: impl FnMut(WorkspaceSearchHit),
) -> anyhow::Result<WorkspaceSearchOutcome> {
    if !fs::metadata(root)?.is_dir() {
        anyhow::bail!("workspace root is not a directory");
    }
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|entry| {
            !entry.file_type().is_some_and(|kind| kind.is_dir())
                || !is_ignored_workspace_dir(entry.path())
        })
        .build();
    let mut count = 0usize;
    for entry in walker {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if !entry.file_type().is_some_and(|kind| kind.is_file()) || !is_markdown_file(path) {
            continue;
        }
        let Ok(text) = crate::editor::read_markdown_file(path) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            // 与查找栏共用匹配逻辑，支持不区分大小写与全词匹配；每行记一次命中。
            let Some(range) =
                Editor::compute_find_matches(line, query, options.match_case, options.whole_word)
                    .into_iter()
                    .next()
            else {
                continue;
            };
            let chars: Vec<char> = line.chars().collect();
            let match_char = line[..range.start].chars().count();
            let match_len = line[range.start..range.end].chars().count();
            let start = match_char.saturating_sub(WORKSPACE_SEARCH_PREVIEW_BEFORE);
            let end = (match_char + match_len + WORKSPACE_SEARCH_PREVIEW_AFTER).min(chars.len());
            on_hit(WorkspaceSearchHit {
                path: path.to_path_buf(),
                line: index + 1,
                preview: chars[start..end].iter().collect(),
                match_start: match_char - start,
                match_len,
            });
            count += 1;
            if count >= WORKSPACE_SEARCH_MAX_HITS {
                return Ok(WorkspaceSearchOutcome { truncated: true });
            }
        }
    }
    Ok(WorkspaceSearchOutcome { truncated: false })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceTreeKind {
    Directory(PathBuf),
    MarkdownFile(PathBuf),
    Heading { line: usize, level: u8 },
}

/// 文件树排序模式（对齐 Web `FilesSortMode`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FilesSortMode {
    #[default]
    NameAsc,
    NameDesc,
    MtimeDesc,
    MtimeAsc,
    BirthtimeDesc,
    BirthtimeAsc,
}

impl FilesSortMode {
    /// 文案键。
    fn label_key(self) -> &'static str {
        match self {
            Self::NameAsc => "workspace_sort_name_asc",
            Self::NameDesc => "workspace_sort_name_desc",
            Self::MtimeDesc => "workspace_sort_mtime_desc",
            Self::MtimeAsc => "workspace_sort_mtime_asc",
            Self::BirthtimeDesc => "workspace_sort_birthtime_desc",
            Self::BirthtimeAsc => "workspace_sort_birthtime_asc",
        }
    }

    /// 排序菜单选项顺序（对齐 Web）。
    const MENU_OPTIONS: [Self; 6] = [
        Self::NameAsc,
        Self::NameDesc,
        Self::MtimeDesc,
        Self::MtimeAsc,
        Self::BirthtimeDesc,
        Self::BirthtimeAsc,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkspaceTreeNode {
    id: String,
    label: String,
    kind: WorkspaceTreeKind,
    children: Vec<WorkspaceTreeNode>,
    loaded: bool,
    /// 修改时间（毫秒）；扫描失败时为 `None`。
    mtime_ms: Option<u64>,
    /// 创建时间（毫秒）；平台不支持或读取失败时为 `None`。
    birthtime_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceSelection {
    File(PathBuf),
    Directory(PathBuf),
    Outline(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceCreateKind {
    Note,
    Folder,
}

/// Files 树内联改名（新建后命名；通用 F2 留给 MIG-V-05 复用）。
pub(super) struct WorkspaceInlineRename {
    path: PathBuf,
    kind: WorkspaceCreateKind,
    input: Entity<InputState>,
    /// 笔记改名结束（或取消）后在当前窗口打开。
    open_after: bool,
    /// 已提交或取消，避免 Blur/Enter 双触发。
    finished: bool,
}

/// ask 模式下等待用户确认是否改链的挂起移动。
struct PendingLinkUpdateMove {
    from: PathBuf,
    to: PathBuf,
    kind: WorkspaceCreateKind,
    open_after: bool,
    plan: inimark_core::LinkRewritePlan,
}

/// 文件树内部拖拽载荷（同时也是拖影 Render）。
#[derive(Clone)]
struct WorkspaceEntryDrag {
    path: PathBuf,
    label: SharedString,
}

impl Render for WorkspaceEntryDrag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::global(cx);
        let radius = crate::theme::chrome_px(cx, "--radius", 6.0);
        let pad_x = crate::theme::chrome_px(cx, "--control-padding-x", 10.0);
        div()
            .px(px(pad_x))
            .py(px(4.0))
            .rounded(px(radius))
            .bg(theme.popover.opacity(0.92))
            .border_1()
            .border_color(theme.border)
            .text_color(theme.popover_foreground)
            .text_size(px(crate::theme::chrome_px(cx, "--control-font-size", 12.0)))
            .child(self.label.clone())
    }
}

#[derive(Default)]
pub(super) struct WorkspaceState {
    pub(super) is_open: bool,
    pub(super) outline_panel_open: bool,
    pub(super) root: Option<PathBuf>,
    /// 用户显式「打开文件夹为库」钉住的根；为真时不被当前文件父目录冲掉。
    pub(super) vault_root_pinned: bool,
    file_tree: Option<WorkspaceTreeNode>,
    file_error: Option<String>,
    /// 文件树是否因条目过多被截断（仅显示前 `WORKSPACE_SCAN_MAX_ENTRIES` 项）。
    file_tree_truncated: bool,
    /// 文件节点标识到种类的映射（框架树行渲染时查图标与点击行为）。
    outline_tree: Vec<WorkspaceTreeNode>,
    /// 大纲对应的（内容指纹, 是否源码模式），未变时跳过重建。
    outline_key: Option<(u64, bool)>,
    /// 大纲首次打开时是否已展开所有有子项的标题。
    outline_initialized: bool,
    expanded: HashSet<String>,
    pub(super) selected: Option<WorkspaceSelection>,
    /// 侧栏内的跨文件搜索视图；`None` 时面板显示文件树。
    pub(super) search: Option<WorkspaceSearchView>,
    /// 上次搜索用的查询词：重开搜索视图时回填并立即重搜。
    search_query_memory: String,
    /// 用户拖拽后的侧边栏宽度（`None` 表示跟随视口自动计算）。
    pub(super) panel_width: Option<f32>,
    /// 侧边栏拖拽会话（按下时的指针横坐标与起始宽度）。
    pub(super) resize_drag: Option<WorkspacePanelResizeDrag>,
    /// 文件树内联改名（新建笔记/文件夹后）。
    inline_rename: Option<WorkspaceInlineRename>,
    /// 改链 ask 对话框挂起的移动（确认前尚未 `fs::rename`）。
    pending_link_update: Option<PendingLinkUpdateMove>,
    /// 删除确认挂起的路径。
    pending_delete_path: Option<PathBuf>,
    /// 文件树焦点（F2 / Delete 绑定在 `WorkspaceFileTree` 上下文）。
    pub(super) file_tree_focus: Option<FocusHandle>,
    /// 文件树排序（会话内记忆）。
    files_sort: FilesSortMode,
    /// 文件列表滚动句柄（定位当前文件时滚入视口）。
    file_list_scroll: ScrollHandle,
}

#[cfg(test)]
impl WorkspaceState {
    /// 当前选中的大纲节点标识（形如 `outline:12`），供回归测试断言。
    pub(super) fn selected_outline_id(&self) -> Option<&str> {
        match self.selected.as_ref() {
            Some(WorkspaceSelection::Outline(id)) => Some(id.as_str()),
            _ => None,
        }
    }
}

/// 侧边栏宽度拖拽会话。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WorkspacePanelResizeDrag {
    start_x: f32,
    start_width: f32,
}

impl Editor {
    /// 打开侧栏搜索视图：输入即搜，命中点击在当前窗口打开并定位。
    pub(super) fn open_workspace_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.search.is_some() {
            // 已经打开：只把焦点送回搜索框，别重建视图丢掉现有结果。
            if let Some(view) = self.workspace.search.as_ref() {
                let query = view.query.clone();
                query.update(cx, |state, cx| {
                    let len = state.value().len();
                    state.set_selected_range(0..len, cx);
                    state.focus(window, cx);
                });
            }
            return;
        }
        // 根目录由文件树同步维护；没有根目录（未关联文件）时搜索无从谈起。
        let Some(_root) = self.workspace.root.clone() else {
            return;
        };
        let remembered = self.workspace.search_query_memory.clone();
        let query = cx.new(|cx| {
            let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
            InputState::new(window, cx)
                .submit_on_enter(true)
                .default_value(remembered.as_str())
                .placeholder(i18n.t("workspace_search_query_placeholder", &[]))
        });
        cx.subscribe(&query, Self::on_workspace_search_input)
            .detach();
        self.workspace.search = Some(WorkspaceSearchView {
            query: query.clone(),
            hits: Vec::new(),
            status: String::new(),
            options: WorkspaceSearchOptions::default(),
            truncated: false,
            searching: false,
            generation: 0,
            debounce_task: None,
            search_task: None,
        });
        query.update(cx, |state, cx| {
            let len = state.value().len();
            state.set_selected_range(0..len, cx);
            state.focus(window, cx);
        });
        // 回填了上次的词就立刻重搜，省掉一次回车。
        if !remembered.trim().is_empty() {
            self.run_workspace_search(cx);
        }
        cx.notify();
    }

    /// 关闭侧栏搜索视图，回到文件树（记住本次查询词供下次回填）。
    pub(super) fn close_workspace_search(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.workspace.search.take() {
            self.workspace.search_query_memory = view.query.read(cx).value().to_string();
            cx.notify();
        }
    }

    /// 搜索输入框事件：回车立即搜，输入变化走防抖。
    fn on_workspace_search_input(
        &mut self,
        _input: Entity<InputState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { .. } => {
                if let Some(view) = self.workspace.search.as_mut() {
                    view.debounce_task = None;
                }
                self.run_workspace_search(cx);
            }
            InputEvent::Change => self.schedule_workspace_search(cx),
            _ => {}
        }
    }

    /// 输入变化后延迟重搜：连续逐字输入只在停手后扫一次工作区。
    fn schedule_workspace_search(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.workspace.search.as_mut() else {
            return;
        };
        // drop 上一个 Task 即取消，保证只有最后一次输入会触发搜索。
        view.debounce_task = None;
        let weak = cx.entity().downgrade();
        view.debounce_task = Some(cx.spawn(async move |_this, cx| {
            cx.background_executor()
                .timer(WORKSPACE_SEARCH_DEBOUNCE)
                .await;
            let _ = weak.update(cx, |this, cx| this.run_workspace_search(cx));
        }));
    }

    /// 切换大小写 / 全词选项后立即重搜。
    fn toggle_workspace_search_option(
        &mut self,
        whole_word: bool,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.workspace.search.as_mut() {
            if whole_word {
                view.options.whole_word = !view.options.whole_word;
            } else {
                view.options.match_case = !view.options.match_case;
            }
        }
        self.run_workspace_search(cx);
    }

    /// 扫描工作区并把命中分批灌入侧栏结果列表。
    fn run_workspace_search(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.workspace.root.clone() else {
            return;
        };
        let Some(view) = self.workspace.search.as_mut() else {
            return;
        };
        // 手动搜索、防抖到期与选项切换都会走到这里，收掉排队中的任务。
        view.debounce_task = None;
        view.search_task = None;
        view.searching = false;
        view.truncated = false;
        view.generation = view.generation.wrapping_add(1);
        let generation = view.generation;
        let query = view.query.read(cx).value().trim().to_string();
        if query.is_empty() {
            view.hits.clear();
            view.status.clear();
            cx.notify();
            return;
        }
        let options = view.options;
        view.hits.clear();
        view.status = cx
            .global::<crate::i18n::I18nManager>()
            .snapshot()
            .t("workspace_searching", &[]);
        view.searching = true;
        let (batch_sender, mut batch_receiver) = futures::channel::mpsc::unbounded();
        let scan_task = cx.background_executor().spawn(async move {
            let mut batch = Vec::new();
            let mut last_batch = Instant::now();
            let result = search_workspace(&root, &query, options, |hit| {
                batch.push(hit);
                if batch.len() >= 50 || last_batch.elapsed() >= Duration::from_millis(50) {
                    let _ = batch_sender
                        .unbounded_send(WorkspaceSearchMessage::Batch(std::mem::take(&mut batch)));
                    last_batch = Instant::now();
                }
            })
            .map_err(|error| error.to_string());
            if !batch.is_empty() {
                let _ = batch_sender.unbounded_send(WorkspaceSearchMessage::Batch(batch));
            }
            let _ = batch_sender.unbounded_send(WorkspaceSearchMessage::Finished(result));
        });
        let weak = cx.entity().downgrade();
        view.search_task = Some(cx.spawn(async move |_this, cx| {
            while let Some(message) = batch_receiver.next().await {
                let is_finished = matches!(&message, WorkspaceSearchMessage::Finished(_));
                let _ = weak.update(cx, |this, cx| {
                    let Some(view) = this.workspace.search.as_mut() else {
                        return;
                    };
                    // 查询已经换了：丢弃上一轮的批次，避免结果串台。
                    if view.generation != generation {
                        return;
                    }
                    let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
                    match message {
                        WorkspaceSearchMessage::Batch(batch) => view.hits.extend(batch),
                        WorkspaceSearchMessage::Finished(Ok(outcome)) => {
                            view.searching = false;
                            view.truncated = outcome.truncated;
                            let count = view.hits.len().to_string();
                            let mut status =
                                i18n.t("workspace_search_matches", &[("count", count.as_str())]);
                            if view.truncated {
                                status.push(' ');
                                status.push_str(&i18n.t("workspace_search_truncated", &[]));
                            }
                            view.status = status;
                        }
                        WorkspaceSearchMessage::Finished(Err(error)) => {
                            view.searching = false;
                            view.truncated = false;
                            let path = this
                                .workspace
                                .root
                                .as_ref()
                                .map(|root| root.display().to_string())
                                .unwrap_or_default();
                            view.status = i18n.t(
                                "workspace_search_failed",
                                &[("path", path.as_str()), ("error", error.as_str())],
                            );
                        }
                    }
                    cx.notify();
                });
                if is_finished {
                    break;
                }
            }
            scan_task.await;
        }));
        cx.notify();
    }

    /// 点击一条命中：在当前窗口打开该文档并定位到匹配（不再新开窗口）。
    pub(super) fn open_workspace_search_hit(
        &mut self,
        hit: WorkspaceSearchHit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((query, options)) = self
            .workspace
            .search
            .as_ref()
            .map(|view| (view.query.read(cx).value().trim().to_string(), view.options))
        else {
            return;
        };
        if query.is_empty() {
            return;
        }
        let reveal = PendingReveal {
            path: hit.path.clone(),
            query,
            line: hit.line,
            match_case: options.match_case,
            whole_word: options.whole_word,
        };
        // 命中就是当前文档时不要重读磁盘：那会丢掉内存里未保存的修改。
        let same_file = self
            .file_path
            .as_deref()
            .is_some_and(|path| path == hit.path);
        // 保留搜索结果：用户通常要顺着列表点下一条命中，收起列表等于每次重搜。
        // 想回文件树点侧栏头部的「关闭搜索」即可。
        self.workspace.search_query_memory = reveal.query.clone();
        self.pending_reveal = Some(reveal);
        if same_file {
            self.apply_pending_reveal(cx);
        } else {
            self.open_workspace_file(hit.path, window, cx);
        }
        cx.notify();
    }

    /// 文档就绪后把待定位的匹配选中并滚动到视口（大文档载入中则等下一帧）。
    pub(super) fn apply_pending_reveal(&mut self, cx: &mut Context<Self>) {
        if self.document_loading || self.pending_document_load.is_some() {
            return;
        }
        // 目标文档尚未就绪（替换确认框还开着、异步载入未完成）：保留请求等下一帧，
        // 否则会拿旧查询在当前文档上误定位。
        if self
            .pending_reveal
            .as_ref()
            .is_some_and(|target| self.file_path.as_deref() != Some(target.path.as_path()))
        {
            return;
        }
        let Some(target) = self.pending_reveal.take() else {
            return;
        };
        let source = self.serialized_document_text(cx);
        let Some(range) = locate_source_match(
            &source,
            &target.query,
            target.line,
            target.match_case,
            target.whole_word,
        ) else {
            return;
        };
        self.apply_selection_snapshot_in_current_mode(
            &SelectionUndoSnapshot {
                range,
                reversed: false,
            },
            false,
            cx,
        );
        // 焦点留在侧栏之外即可：选区高亮不依赖聚焦，滚动由下面的请求统一处理。
        self.pending_focus = None;
        self.request_active_block_scroll_into_view(cx);
        cx.notify();
    }

    /// 统一写入两块侧栏面板的可见性。
    ///
    /// 面板可见性只由用户显式的开关动作决定（左侧工作区抽屉 / 右侧大纲面板）；
    /// 树展开折叠等派生事件绝不能反向改写，否则会出现「折叠大纲却把工作区拉出来」
    /// 「开着工作区又被大纲事件顶掉」这类互相打架的现象。
    ///
    /// 两块面板分居窗口左右，互不遮挡，因此允许同时打开；早先二者共用左侧同一块
    /// 区域，才需要互斥，位置拆开后这条约束已无依据。
    fn set_side_panels(&mut self, workspace_open: bool, outline_open: bool) {
        self.workspace.is_open = workspace_open;
        self.workspace.outline_panel_open = outline_open;
    }

    /// 开关固定在窗口右侧的大纲面板。
    pub(crate) fn toggle_outline_panel(&mut self, cx: &mut Context<Self>) {
        // 只翻转大纲自身：左侧工作区独立开关，不受影响。
        let open = !self.workspace.outline_panel_open;
        let workspace_open = self.workspace.is_open;
        self.set_side_panels(workspace_open, open);
        if self.workspace.outline_panel_open {
            self.sync_workspace_outline(cx);
            if !self.workspace.outline_initialized && !self.workspace.outline_tree.is_empty() {
                expand_outline_nodes(&self.workspace.outline_tree, &mut self.workspace.expanded);
                self.workspace.outline_initialized = true;
                self.sync_outline_tree_state(cx);
            }
        }
        cx.notify();
    }

    /// 开关工作区抽屉（打开时同步文件树与大纲）。
    pub(crate) fn toggle_workspace_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let outline_open = self.workspace.outline_panel_open;
        if self.workspace.is_open {
            self.set_side_panels(false, outline_open);
        } else {
            self.dismiss_contextual_overlays(cx);
            // 只开工作区：右侧大纲面板是独立开关，保持它原有的开关状态。
            self.set_side_panels(true, outline_open);
            self.sync_workspace_models(cx);
            window.activate_window();
        }
        let _ = crate::config::record_sidebar_open(self.workspace.is_open);
        cx.notify();
    }

    /// 响应开关工作区动作。
    pub(crate) fn on_toggle_workspace_action(
        &mut self,
        _: &crate::components::ToggleWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_workspace_drawer(window, cx);
    }

    /// F2：重命名当前选中的库条目。
    pub(crate) fn on_rename_workspace_entry_action(
        &mut self,
        _: &crate::components::RenameWorkspaceEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.inline_rename.is_some() {
            return;
        }
        self.rename_workspace_selection(window, cx);
    }

    /// Delete / Backspace：删除当前选中的库条目。
    pub(crate) fn on_delete_workspace_entry_action(
        &mut self,
        _: &crate::components::DeleteWorkspaceEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.inline_rename.is_some() {
            return;
        }
        self.request_delete_workspace_selection(window, cx);
    }

    /// 文档路径变化后同步工作区模型（打开时即时同步）。
    ///
    /// 文件树不在这里清空：交由 `sync_workspace_file_tree` 按根目录是否变化决定，
    /// 同一目录内切换文档时走“仅更新选中项”的快速路径，避免同步全量重扫目录卡 UI。
    pub(super) fn sync_workspace_after_document_path_change(&mut self, cx: &mut Context<Self>) {
        self.workspace.outline_key = None;
        if self.workspace.is_open {
            self.sync_workspace_models(cx);
        }
    }

    /// 同步工作区文件树与大纲模型。
    fn sync_workspace_models(&mut self, cx: &mut Context<Self>) {
        self.sync_workspace_file_tree(cx);
        self.sync_workspace_outline(cx);
        self.sync_knowledge_index(cx);
    }

    /// 获取工作区根目录。
    ///
    /// 显式打开过库时优先返回钉住的根；否则沿用「当前文件父目录」启发式。
    fn workspace_root_for_current_file(&self) -> Option<PathBuf> {
        if self.workspace.vault_root_pinned {
            return self.workspace.root.clone();
        }
        let file_path = self.file_path.as_ref()?;
        if self.workspace.is_open
            && let Some(root) = self.workspace.root.as_ref()
            && file_path.starts_with(root)
        {
            return Some(root.clone());
        }
        file_path.parent().map(Path::to_path_buf)
    }

    /// 取消钉住库并清空文件树 / 搜索视图（知识层由调用方重置）。
    pub(super) fn clear_pinned_vault_workspace(&mut self, cx: &mut Context<Self>) {
        self.workspace.vault_root_pinned = false;
        self.workspace.root = None;
        self.workspace.file_tree = None;
        self.workspace.file_error = None;
        self.workspace.file_tree_truncated = false;
        self.workspace.selected = None;
        self.workspace.expanded.clear();
        if self.workspace.search.is_some() {
            self.close_workspace_search(cx);
        }
    }

    /// 把目录打开为库：钉住根、打开左侧工作区、刷新索引；不改动正文。
    pub(crate) fn open_vault_folder(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = std::fs::canonicalize(&path).unwrap_or(path);
        match std::fs::metadata(&root) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
                let path_text = root.display().to_string();
                self.show_open_vault_failed_prompt(
                    i18n.t("message_open_vault_not_directory", &[("path", &path_text)]),
                    window,
                    cx,
                );
                return;
            }
            Err(err) => {
                self.show_open_vault_failed_prompt(err.to_string(), window, cx);
                return;
            }
        }

        self.dismiss_contextual_overlays(cx);
        self.workspace.vault_root_pinned = true;
        self.workspace.root = Some(root.clone());
        self.workspace.file_tree = None;
        self.workspace.file_error = None;
        self.workspace.file_tree_truncated = false;
        let outline_open = self.workspace.outline_panel_open;
        self.set_side_panels(true, outline_open);
        self.sync_workspace_models(cx);
        if let Some(detail) = self.knowledge.error.clone() {
            self.show_open_vault_failed_prompt(detail, window, cx);
        }
        let _ = crate::config::upsert_library(&root);
        window.activate_window();
        cx.notify();
    }

    /// 打开库失败提示。
    fn show_open_vault_failed_prompt(
        &mut self,
        detail: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
        let ok = i18n.t("dialog_ok", &[]);
        let title = i18n.t("message_open_vault_failed", &[]);
        let buttons = [ok.as_str()];
        let prompt = window.prompt(PromptLevel::Warning, &title, Some(&detail), &buttons, cx);
        cx.spawn(async move |_, _| {
            let _ = prompt.await;
        })
        .detach();
    }

    /// 同步工作区文件树（根目录不变时只跟随当前文档更新选中项）。
    fn sync_workspace_file_tree(&mut self, cx: &mut Context<Self>) {
        let next_root = self.workspace_root_for_current_file();
        if self.workspace.root == next_root && self.workspace.file_tree.is_some() {
            self.workspace.selected = self
                .file_path
                .as_ref()
                .map(|path| WorkspaceSelection::File(path.clone()));
            return;
        }

        self.workspace.root = next_root.clone();
        self.workspace.file_tree = None;
        self.workspace.file_error = None;
        self.workspace.file_tree_truncated = false;

        let Some(root) = next_root else {
            self.workspace.selected = None;
            cx.notify();
            return;
        };

        // 校验根路径是否有效。
        if root.as_os_str().is_empty() {
            self.workspace.file_error = Some("Invalid workspace path: empty path".to_string());
            self.workspace.selected = None;
            cx.notify();
            return;
        }

        match scan_workspace_dir(&root) {
            Ok((mut tree, truncated)) => {
                sort_file_tree_recursive(&mut tree, self.workspace.files_sort);
                self.workspace.expanded.insert(tree.id.clone());
                self.workspace.file_tree = Some(tree);
                self.workspace.file_tree_truncated = truncated;
                self.workspace.selected = self
                    .file_path
                    .as_ref()
                    .map(|path| WorkspaceSelection::File(path.clone()));
            }
            Err(err) => {
                self.workspace.file_tree_truncated = false;
                self.workspace.file_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// 按当前文档源码同步大纲树（内容指纹与视图模式未变时跳过）。
    fn sync_workspace_outline(&mut self, cx: &mut Context<Self>) {
        let derived = self.derived_document(cx);
        let is_source = self.view_mode == super::ViewMode::Source;
        let key = (derived.fingerprint(), is_source);
        if self.workspace.outline_key == Some(key) {
            return;
        }

        let source = if is_source {
            &derived.raw_source
        } else {
            &derived.markdown
        };
        let outline = build_outline_tree(source);
        prune_outline_state(&mut self.workspace, &outline);
        self.workspace.outline_tree = outline;
        self.workspace.outline_key = Some(key);
        self.sync_outline_tree_state(cx);
    }

    /// 由大纲模型重建框架树（含恢复展开与选中）。
    fn sync_outline_tree_state(&mut self, cx: &mut Context<Self>) {
        let items = self
            .workspace
            .outline_tree
            .iter()
            .map(|node| outline_tree_item(node, &self.workspace.expanded))
            .collect::<Vec<_>>();
        let selected_id = match &self.workspace.selected {
            Some(WorkspaceSelection::Outline(id)) => Some(id.clone()),
            _ => None,
        };
        self.outline_tree_state.update(cx, |state, cx| {
            state.set_items(items, cx);
            match selected_id {
                Some(id) => state.set_selected_item(Some(&TreeItem::new(id, "")), cx),
                None => state.set_selected_index(None, cx),
            }
        });
    }

    /// 同步框架大纲树选中（与 `workspace.selected` 对齐，不一致时才写）。
    fn sync_outline_tree_selection(&mut self, cx: &mut Context<Self>) {
        let expected = match &self.workspace.selected {
            Some(WorkspaceSelection::Outline(id)) => Some(id.clone()),
            _ => None,
        };
        let current = self
            .outline_tree_state
            .read(cx)
            .selected_item()
            .map(|item| item.id.to_string());
        if current == expected {
            return;
        }
        match expected {
            Some(id) => self.outline_tree_state.update(cx, |state, cx| {
                state.set_selected_item(Some(&TreeItem::new(id, "")), cx);
            }),
            None => self.outline_tree_state.update(cx, |state, cx| {
                state.set_selected_index(None, cx);
            }),
        }
    }

    /// 框架大纲树事件：展开/折叠回写 `expanded`，点击/回车确认标题选中并跳转到正文。
    ///
    /// 这里只维护「展开集合」与「选中」这类派生状态，**不碰面板可见性**：
    /// 可见性由状态栏按钮 / 快捷键显式控制（见 `set_side_panels`）。
    /// 早先在折叠分支里顺手写 `outline_panel_open = true; is_open = false`，
    /// 会让一次折叠把工作区抽屉顶掉、或让延迟送达的树事件在面板关闭后把它重新拉开。
    pub(super) fn on_outline_tree_event(
        &mut self,
        _state: Entity<TreeState>,
        event: &TreeEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TreeEvent::Expanded(id) => {
                self.workspace.expanded.insert(id.to_string());
            }
            TreeEvent::Collapsed(id) => {
                self.workspace.expanded.remove(id.as_str());
            }
            TreeEvent::Selected(id) | TreeEvent::Confirmed(id) => {
                self.select_outline_node(id.to_string(), cx);
            }
        }
        cx.notify();
    }

    /// 选中大纲节点（同时清空两棵框架树的对方选中，保持旧“单选”语义），并跳转到对应标题。
    fn select_outline_node(&mut self, id: String, cx: &mut Context<Self>) {
        let line = find_outline_line(&self.workspace.outline_tree, &id);
        self.workspace.selected = Some(WorkspaceSelection::Outline(id));
        self.sync_outline_tree_selection(cx);
        // 点击即跳转：把源码行换算为偏移，经当前视图快照定位并滚动到视口。
        if let Some(line) = line {
            let source = self.serialized_document_text(cx);
            let mut offset = 0usize;
            for (index, text) in source.split_inclusive('\n').enumerate() {
                if index == line {
                    break;
                }
                offset += text.len();
            }
            offset = offset.min(source.len());
            self.apply_selection_snapshot_in_current_mode(
                &super::SelectionUndoSnapshot {
                    range: offset..offset,
                    reversed: false,
                },
                true,
                cx,
            );
            self.request_active_block_scroll_into_view(cx);
        }
        cx.notify();
    }

    /// 点击文件树一行：目录切换展开（首次展开时读子项），文件在当前窗口打开。
    fn on_workspace_row_click(
        &mut self,
        id: String,
        kind: WorkspaceTreeKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            WorkspaceTreeKind::Directory(path) => {
                self.workspace.selected = Some(WorkspaceSelection::Directory(path.clone()));
                if let Some(focus) = self.workspace.file_tree_focus.as_ref() {
                    window.focus(focus, cx);
                }
                // `remove` 返回 true 表示原本是展开态，即这次是折叠。
                if !self.workspace.expanded.remove(&id) {
                    self.workspace.expanded.insert(id.clone());
                    let depth = self
                        .workspace
                        .root
                        .as_deref()
                        .map(|root| {
                            path.strip_prefix(root)
                                .map(|relative| relative.components().count())
                                .unwrap_or(WORKSPACE_SCAN_MAX_DEPTH)
                        })
                        .unwrap_or(WORKSPACE_SCAN_MAX_DEPTH);
                    if let Some(tree) = self.workspace.file_tree.as_mut()
                        && let Some(truncated) = load_workspace_directory(tree, &id, &path, depth)
                    {
                        self.workspace.file_tree_truncated |= truncated;
                    }
                    self.resort_workspace_file_tree();
                }
                cx.notify();
            }
            WorkspaceTreeKind::MarkdownFile(path) => {
                self.workspace.selected = Some(WorkspaceSelection::File(path.clone()));
                // 先把焦点给树，便于紧接着按 F2；随后 open 会把焦点交回正文。
                if let Some(focus) = self.workspace.file_tree_focus.as_ref() {
                    window.focus(focus, cx);
                }
                self.open_workspace_file(path, window, cx);
                cx.notify();
            }
            // 标题只在右侧大纲里出现，文件树不会有。
            WorkspaceTreeKind::Heading { .. } => {}
        }
    }

    /// 打开工作区中的文件（脏文档先弹窗确认）。
    pub(super) fn open_workspace_file(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.selected = Some(WorkspaceSelection::File(path.clone()));
        // 选中文件即清掉大纲高亮（两块面板可能同屏）。
        self.sync_outline_tree_selection(cx);
        self.request_dropped_markdown_replace(path, window, cx);
    }

    /// 获取侧边栏当前生效宽度（用户拖过用拖拽值，否则跟随视口自动计算）。
    pub(super) fn workspace_effective_panel_width(&self, viewport_width: f32) -> f32 {
        let base = match self.workspace.panel_width {
            Some(width) => clamp_workspace_panel_resize_width(width),
            None => workspace_panel_width_for_viewport(viewport_width),
        };
        // 两块面板同屏时各自最多占一半可用宽度：用户把左侧侧栏拖到最宽后
        // 再打开大纲，正文会被挤到零宽，必须在这里兜底。
        if self.workspace.outline_panel_open {
            clamp_side_panel_width_with_both(viewport_width, base)
        } else {
            base
        }
    }

    /// 开始侧边栏拖拽（记录按下时的指针横坐标与起始宽度）。
    pub(super) fn start_workspace_panel_resize(
        &mut self,
        start_x: f32,
        start_width: f32,
        cx: &mut Context<Self>,
    ) {
        self.workspace.resize_drag = Some(WorkspacePanelResizeDrag {
            start_x,
            start_width,
        });
        cx.notify();
    }

    /// 更新侧边栏拖拽宽度（超出范围时夹取）。
    pub(super) fn update_workspace_panel_resize(&mut self, current_x: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.workspace.resize_drag else {
            return;
        };
        self.workspace.panel_width = Some(clamp_workspace_panel_resize_width(
            drag.start_width + (current_x - drag.start_x),
        ));
        cx.notify();
    }

    /// 结束侧边栏拖拽会话。
    pub(super) fn end_workspace_panel_resize(&mut self, cx: &mut Context<Self>) {
        if self.workspace.resize_drag.take().is_some() {
            cx.notify();
        }
    }

    /// 重置侧边栏宽度为跟随视口自动计算（双击分隔条时调用）。
    pub(super) fn reset_workspace_panel_width(&mut self, cx: &mut Context<Self>) {
        self.workspace.panel_width = None;
        self.workspace.resize_drag = None;
        cx.notify();
    }

    /// 按下分隔条开始拖拽（记录指针横坐标与当前生效宽度）。
    pub(super) fn on_workspace_panel_resize_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewport_width = f32::from(window.viewport_size().width);
        let start_width = self.workspace_effective_panel_width(viewport_width);
        self.start_workspace_panel_resize(f32::from(event.position.x), start_width, cx);
        cx.stop_propagation();
    }

    /// 拖拽中更新侧边栏宽度（非拖拽移动直接忽略）。
    pub(super) fn on_workspace_panel_resize_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.resize_drag.is_none() || !event.dragging() {
            return;
        }
        self.update_workspace_panel_resize(f32::from(event.position.x), cx);
    }

    /// 松开鼠标结束侧边栏拖拽。
    pub(super) fn on_workspace_panel_resize_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_workspace_panel_resize(cx);
    }

    /// 双击分隔条恢复自动宽度。
    pub(super) fn on_workspace_panel_resize_reset(
        &mut self,
        _event: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_workspace_panel_width(cx);
    }

    /// 工具栏新建：按当前树选中项推断父目录（对齐 Web `getCreateTargetDirectory`）。
    fn workspace_create_parent_dir(&self) -> Option<PathBuf> {
        let root = self.workspace.root.as_ref()?;
        Some(create_target_directory(
            self.workspace.selected.as_ref(),
            root,
        ))
    }

    /// Files 工具栏 / 右键：在 `parent` 下新建空笔记并进入内联改名。
    pub(super) fn create_workspace_note(
        &mut self,
        parent: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_workspace_entry(parent, WorkspaceCreateKind::Note, window, cx);
    }

    /// Files 工具栏 / 右键：在 `parent` 下新建文件夹并进入内联改名。
    pub(super) fn create_workspace_folder(
        &mut self,
        parent: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_workspace_entry(parent, WorkspaceCreateKind::Folder, window, cx);
    }

    fn create_workspace_entry(
        &mut self,
        parent: PathBuf,
        kind: WorkspaceCreateKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.workspace.root.clone() else {
            return;
        };
        if !is_path_inside_root(&parent, &root) {
            return;
        }

        // 进行中的内联改名先提交，避免叠两个输入框。
        if self.workspace.inline_rename.is_some() {
            self.commit_inline_rename(Some(window), cx);
        }

        let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
        let (base, ext) = match kind {
            WorkspaceCreateKind::Note => (i18n.t("workspace_untitled", &[]), ".md"),
            WorkspaceCreateKind::Folder => (i18n.t("workspace_new_folder", &[]), ""),
        };
        let siblings = sibling_entry_names(&parent);
        let name = unique_child_name(&siblings, base.as_str(), ext);
        let path = parent.join(&name);

        let create_result = match kind {
            WorkspaceCreateKind::Note => crate::atomic_file::write_text(&path, ""),
            WorkspaceCreateKind::Folder => std::fs::create_dir_all(&path),
        };
        if let Err(err) = create_result {
            self.show_workspace_create_failed_prompt(err.to_string(), window, cx);
            return;
        }

        let parent_id = file_node_id(&parent);
        self.workspace.expanded.insert(parent_id);
        if matches!(kind, WorkspaceCreateKind::Folder) {
            self.workspace.expanded.insert(file_node_id(&path));
        }
        self.ensure_directory_loaded(&parent);
        self.reload_directory_children(&parent);

        match kind {
            WorkspaceCreateKind::Note => {
                self.workspace.selected = Some(WorkspaceSelection::File(path.clone()));
                if let Some(vault) = self.knowledge.vault.as_ref()
                    && let Some(relative) = vault.relative(&path)
                {
                    self.knowledge.register_new_document(&relative, "");
                }
            }
            WorkspaceCreateKind::Folder => {
                self.workspace.selected = Some(WorkspaceSelection::Directory(path.clone()));
            }
        }

        self.begin_inline_rename(path, kind, window, cx);
        cx.notify();
    }

    fn show_workspace_create_failed_prompt(
        &mut self,
        detail: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
        let ok = i18n.t("dialog_ok", &[]);
        let title = i18n.t("workspace_create_failed", &[]);
        let buttons = [ok.as_str()];
        let prompt = window.prompt(PromptLevel::Warning, &title, Some(&detail), &buttons, cx);
        cx.spawn(async move |_, _| {
            let _ = prompt.await;
        })
        .detach();
    }

    /// 自库根向下展开并加载 `dir` 路径上的目录节点。
    fn ensure_directory_loaded(&mut self, dir: &Path) {
        let Some(root) = self.workspace.root.clone() else {
            return;
        };
        if dir == root.as_path() {
            return;
        }
        let Ok(relative) = dir.strip_prefix(&root) else {
            return;
        };
        let mut current = root.clone();
        for component in relative.components() {
            current.push(component);
            let id = file_node_id(&current);
            self.workspace.expanded.insert(id.clone());
            let depth = current
                .strip_prefix(&root)
                .map(|rel| rel.components().count())
                .unwrap_or(1);
            if let Some(tree) = self.workspace.file_tree.as_mut() {
                let _ = load_workspace_directory(tree, &id, &current, depth);
            }
        }
    }

    /// 强制重扫目录直接子项（已加载也覆盖）。
    fn reload_directory_children(&mut self, dir: &Path) {
        let Some(root) = self.workspace.root.as_ref() else {
            return;
        };
        let depth = if dir == root.as_path() {
            0
        } else {
            dir.strip_prefix(root)
                .map(|rel| rel.components().count())
                .unwrap_or(1)
        };
        let id = file_node_id(dir);
        if let Some(tree) = self.workspace.file_tree.as_mut()
            && let Some(truncated) = reload_workspace_directory(tree, &id, dir, depth)
        {
            self.workspace.file_tree_truncated |= truncated;
        }
        self.resort_workspace_file_tree();
    }

    /// 按当前 `files_sort` 重排整棵文件树。
    fn resort_workspace_file_tree(&mut self) {
        let mode = self.workspace.files_sort;
        if let Some(tree) = self.workspace.file_tree.as_mut() {
            sort_file_tree_recursive(tree, mode);
        }
    }

    /// 切换文件树排序模式并重排。
    fn set_files_sort_mode(&mut self, mode: FilesSortMode, cx: &mut Context<Self>) {
        if self.workspace.files_sort == mode {
            return;
        }
        self.workspace.files_sort = mode;
        self.resort_workspace_file_tree();
        cx.notify();
    }

    /// 在文件树中定位当前打开的文件：展开祖先、选中并滚入视口。
    fn locate_current_file_in_tree(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        let Some(root) = self.workspace.root.clone() else {
            return;
        };
        if !is_path_inside_root(&path, &root) {
            return;
        }
        // 全部折叠后根目录也不在 `expanded` 里；定位时必须先展开根。
        self.workspace.expanded.insert(file_node_id(&root));
        if let Some(parent) = path.parent() {
            self.ensure_directory_loaded(parent);
            self.resort_workspace_file_tree();
        }
        self.workspace.selected = Some(WorkspaceSelection::File(path.clone()));

        if let Some(tree) = self.workspace.file_tree.as_ref() {
            let mut rows = Vec::new();
            flatten_file_tree(tree, &self.workspace.expanded, 0, &mut rows);
            if let Some(ix) = rows.iter().position(|row| match &row.node.kind {
                WorkspaceTreeKind::MarkdownFile(p) | WorkspaceTreeKind::Directory(p) => p == &path,
                WorkspaceTreeKind::Heading { .. } => false,
            }) {
                self.workspace.file_list_scroll.scroll_to_item(ix);
            }
        }
        cx.notify();
    }

    /// 文件树全部折叠 / 展开切换（只动 `file:` 展开态，不动大纲）。
    fn toggle_collapse_expand_file_tree(&mut self, cx: &mut Context<Self>) {
        let any_file_expanded = self
            .workspace
            .expanded
            .iter()
            .any(|id| id.starts_with("file:"));
        if any_file_expanded {
            self.workspace
                .expanded
                .retain(|id| !id.starts_with("file:"));
        } else if let Some(tree) = self.workspace.file_tree.as_ref() {
            let mut ids = Vec::new();
            collect_directory_ids(tree, &mut ids);
            for id in ids {
                self.workspace.expanded.insert(id);
            }
        }
        cx.notify();
    }

    /// 当前文件树是否有任意目录展开（用于折叠/展开按钮文案与图标）。
    fn file_tree_has_expanded_dirs(&self) -> bool {
        self.workspace
            .expanded
            .iter()
            .any(|id| id.starts_with("file:"))
    }

    fn begin_inline_rename(
        &mut self,
        path: PathBuf,
        kind: WorkspaceCreateKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_label = file_label(&path);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(default_label.as_str())
                .submit_on_enter(true)
        });
        input.update(cx, |state, cx| {
            let value = state.value().to_string();
            let end = if matches!(kind, WorkspaceCreateKind::Note) {
                value
                    .rfind('.')
                    .filter(|&idx| idx > 0)
                    .unwrap_or(value.len())
            } else {
                value.len()
            };
            state.set_selected_range(0..end, cx);
            state.focus(window, cx);
        });
        // 用 subscribe_in 拿 Window；禁止在回调里再 entity.update(Self)。
        cx.subscribe_in(&input, window, Self::on_workspace_inline_rename_input)
            .detach();
        self.workspace.inline_rename = Some(WorkspaceInlineRename {
            path,
            kind,
            input,
            open_after: matches!(kind, WorkspaceCreateKind::Note),
            finished: false,
        });
    }

    fn on_workspace_inline_rename_input(
        &mut self,
        _input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { .. } | InputEvent::Blur => {
                self.commit_inline_rename(Some(window), cx);
            }
            _ => {}
        }
    }

    /// Esc：取消内联改名但保留默认名；笔记仍打开（对齐 Web settle + onDone）。
    pub(super) fn cancel_workspace_inline_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rename) = self.workspace.inline_rename.as_mut() else {
            return;
        };
        if rename.finished {
            return;
        }
        rename.finished = true;
        let path = rename.path.clone();
        let open_after = rename.open_after;
        self.workspace.inline_rename = None;
        if open_after {
            self.open_workspace_file(path, window, cx);
        }
        cx.notify();
    }

    pub(super) fn has_workspace_inline_rename(&self) -> bool {
        self.workspace.inline_rename.is_some()
    }

    fn commit_inline_rename(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(rename) = self.workspace.inline_rename.as_mut() else {
            return;
        };
        if rename.finished {
            return;
        }
        rename.finished = true;

        let path = rename.path.clone();
        let kind = rename.kind;
        let open_after = rename.open_after;
        let input = rename.input.clone();
        let trimmed = input.read(cx).value().trim().to_string();
        let original_name = file_label(&path);

        let settle_path = path.clone();
        let has_separator = trimmed.contains('/') || trimmed.contains(std::path::MAIN_SEPARATOR);
        if trimmed.is_empty() || trimmed == original_name || has_separator {
            self.workspace.inline_rename = None;
            self.open_after_rename_if_needed(settle_path, open_after, window, cx);
            cx.notify();
            return;
        }

        let next_name = match kind {
            WorkspaceCreateKind::Note => normalize_note_rename(&trimmed, &original_name),
            WorkspaceCreateKind::Folder => trimmed.clone(),
        };
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            self.workspace.inline_rename = None;
            self.open_after_rename_if_needed(settle_path, open_after, window, cx);
            cx.notify();
            return;
        };
        let dest = parent.join(&next_name);
        if dest == path {
            self.workspace.inline_rename = None;
            self.open_after_rename_if_needed(settle_path, open_after, window, cx);
            cx.notify();
            return;
        }
        if dest.exists() {
            self.workspace.inline_rename = None;
            let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
            let detail = i18n.t("workspace_rename_conflict", &[("name", next_name.as_str())]);
            if let Some(window) = window {
                self.show_workspace_create_failed_prompt(detail, window, cx);
            } else {
                self.defer_show_create_failed(detail, cx);
            }
            cx.notify();
            return;
        }

        // 新建后的首次命名（open_after）：尚无他人链接，直接落盘即可。
        // 通用 F2 改名：按 preferences 先处理改链（ask 时可能弹出对话框并 defer）。
        if !open_after
            && let Some(win) = window.as_deref_mut()
            && self.begin_vault_move_with_link_policy(
                path.clone(),
                dest.clone(),
                kind,
                open_after,
                win,
                cx,
            )
        {
            self.workspace.inline_rename = None;
            cx.notify();
            return;
        }

        if let Err(err) = std::fs::rename(&path, &dest) {
            self.workspace.inline_rename = None;
            self.reload_directory_children(&parent);
            if let Some(window) = window {
                self.show_workspace_create_failed_prompt(err.to_string(), window, cx);
            } else {
                self.defer_show_create_failed(err.to_string(), cx);
            }
            cx.notify();
            return;
        }

        self.finish_vault_path_move(&path, &dest, kind, open_after, window, cx);
    }

    /// 完成一次已落盘的路径移动：刷新索引/树/选中，并按需打开文件。
    fn finish_vault_path_move(
        &mut self,
        from: &Path,
        dest: &Path,
        kind: WorkspaceCreateKind,
        open_after: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let parent = dest
            .parent()
            .map(Path::to_path_buf)
            .or_else(|| from.parent().map(Path::to_path_buf));

        if let Some(vault) = self.knowledge.vault.as_ref()
            && let (Some(from_rel), Some(to_rel)) = (vault.relative(from), vault.relative(dest))
        {
            match kind {
                WorkspaceCreateKind::Note => self.knowledge.rename_document(&from_rel, &to_rel),
                WorkspaceCreateKind::Folder => {
                    if let Ok(pairs) =
                        super::vault_entries::collect_rename_pairs(vault.root(), from, dest)
                    {
                        for pair in pairs {
                            self.knowledge.rename_document(&pair.from, &pair.to);
                        }
                    }
                }
            }
        }

        if matches!(kind, WorkspaceCreateKind::Folder) {
            let from_id = file_node_id(from);
            let to_id = file_node_id(dest);
            if self.workspace.expanded.remove(&from_id) {
                self.workspace.expanded.insert(to_id);
            }
        }

        if let Some(open) = self.file_path.clone() {
            let mut path_changed = false;
            if open == from {
                self.file_path = Some(dest.to_path_buf());
                path_changed = true;
            } else if matches!(kind, WorkspaceCreateKind::Folder)
                && open.starts_with(from)
                && let Ok(suffix) = open.strip_prefix(from)
            {
                self.file_path = Some(dest.join(suffix));
                path_changed = true;
            }
            if path_changed {
                self.sync_active_file_binding(cx);
            }
        }

        self.workspace.inline_rename = None;
        if let Some(parent) = parent.as_ref() {
            self.workspace.expanded.insert(file_node_id(parent));
            self.reload_directory_children(parent);
            if let Some(grand) = from.parent().filter(|p| *p != parent.as_path()) {
                self.reload_directory_children(grand);
            }
        }
        match kind {
            WorkspaceCreateKind::Note => {
                self.workspace.selected = Some(WorkspaceSelection::File(dest.to_path_buf()));
            }
            WorkspaceCreateKind::Folder => {
                self.workspace.selected = Some(WorkspaceSelection::Directory(dest.to_path_buf()));
            }
        }
        self.open_after_rename_if_needed(dest.to_path_buf(), open_after, window, cx);
        cx.notify();
    }

    /// 按 linkUpdateOnMove 处理改链；返回 true 表示已弹出 ask 对话框、调用方应 defer `fs::rename`。
    fn begin_vault_move_with_link_policy(
        &mut self,
        from: PathBuf,
        to: PathBuf,
        kind: WorkspaceCreateKind,
        open_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::config::{LinkUpdateMode, link_update_on_move};

        let Some(vault_root) = self.knowledge.root().map(Path::to_path_buf) else {
            return false;
        };
        let pairs = super::vault_entries::collect_rename_pairs(&vault_root, &from, &to)
            .unwrap_or_default();
        let plan = super::vault_entries::plan_rewrites(self.knowledge.link_index(), &pairs);
        match link_update_on_move() {
            LinkUpdateMode::Never => false,
            LinkUpdateMode::Always => {
                self.apply_pending_link_rewrites(&vault_root, &plan);
                false
            }
            LinkUpdateMode::Ask if plan.is_empty() => false,
            LinkUpdateMode::Ask => {
                self.workspace.pending_link_update = Some(PendingLinkUpdateMove {
                    from,
                    to,
                    kind,
                    open_after,
                    plan,
                });
                self.open_link_update_dialog(window, cx);
                true
            }
        }
    }

    fn apply_pending_link_rewrites(
        &mut self,
        vault_root: &Path,
        plan: &inimark_core::LinkRewritePlan,
    ) {
        if plan.is_empty() {
            return;
        }
        match super::vault_entries::apply_link_rewrite_plan(vault_root, plan) {
            Ok((_, _, rewritten)) => {
                for (relative, text) in rewritten {
                    self.knowledge.reindex_document_text(&relative, &text);
                }
            }
            Err(err) => {
                self.knowledge.error = Some(format!("更新链接失败：{err}"));
            }
        }
    }

    fn open_link_update_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.workspace.pending_link_update.as_ref() else {
            return;
        };
        let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
        let title = i18n.t("dialog_link_update_title", &[]);
        let links = pending.plan.links_count.to_string();
        let files = pending.plan.files_count.to_string();
        let message = i18n.t(
            "dialog_link_update_message",
            &[("links", links.as_str()), ("files", files.as_str())],
        );
        let update = i18n.t("dialog_link_update_confirm", &[]);
        let skip = i18n.t("dialog_link_update_skip", &[]);
        let always = i18n.t("dialog_link_update_always", &[]);
        let dims = ThemeDimensions::get(cx);
        let width = dims.dialog_width;
        let gap = dims.dialog_button_gap;
        let editor = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let message = message.clone();
            let always_label = always.clone();
            let update_editor = editor.clone();
            let skip_editor = editor.clone();
            let always_editor = editor.clone();
            dialog
                .width(px(width))
                .title(title.clone())
                .keyboard(false)
                .overlay_closable(false)
                .close_button(false)
                .content(move |content, _, cx| {
                    let theme = cx.theme().clone();
                    let t = &crate::theme::ThemeTypography::DEFAULT;
                    content.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_size(px(t.dialog_body_size))
                                    .text_color(theme.foreground)
                                    .child(message.clone()),
                            )
                            .child(
                                Button::new("link-update-always")
                                    .label(always_label.clone())
                                    .secondary()
                                    .on_click(Self::dialog_button_click(
                                        always_editor.clone(),
                                        Self::on_link_update_remember_always,
                                    )),
                            ),
                    )
                })
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(gap))
                        .child(
                            Button::new("link-update-skip")
                                .label(skip.clone())
                                .secondary()
                                .on_click(Self::dialog_button_click(
                                    skip_editor,
                                    Self::on_link_update_skip,
                                )),
                        )
                        .child(
                            Button::new("link-update-confirm")
                                .label(update.clone())
                                .primary()
                                .on_click(Self::dialog_button_click(
                                    update_editor,
                                    Self::on_link_update_confirm,
                                )),
                        ),
                )
        });
    }

    pub(crate) fn on_link_update_remember_always(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = crate::config::set_link_update_on_move(crate::config::LinkUpdateMode::Always);
        self.on_link_update_confirm(&ClickEvent::default(), window, cx);
    }

    pub(crate) fn on_link_update_confirm(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        let Some(pending) = self.workspace.pending_link_update.take() else {
            return;
        };
        if let Some(root) = self.knowledge.root().map(Path::to_path_buf) {
            self.apply_pending_link_rewrites(&root, &pending.plan);
        }
        self.commit_pending_vault_move(pending, window, cx);
    }

    pub(crate) fn on_link_update_skip(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        let Some(pending) = self.workspace.pending_link_update.take() else {
            return;
        };
        self.commit_pending_vault_move(pending, window, cx);
    }

    fn commit_pending_vault_move(
        &mut self,
        pending: PendingLinkUpdateMove,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = std::fs::rename(&pending.from, &pending.to) {
            if let Some(parent) = pending.from.parent() {
                self.reload_directory_children(parent);
            }
            self.show_workspace_create_failed_prompt(err.to_string(), window, cx);
            cx.notify();
            return;
        }
        self.finish_vault_path_move(
            &pending.from,
            &pending.to,
            pending.kind,
            pending.open_after,
            Some(window),
            cx,
        );
    }

    /// 右键 / F2：对指定（或当前选中）文件或文件夹开始内联重命名。
    pub(super) fn rename_workspace_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rename_workspace_path(None, window, cx);
    }

    pub(super) fn rename_workspace_path(
        &mut self,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = path
            .map(|path| {
                if path.is_dir() {
                    WorkspaceSelection::Directory(path)
                } else {
                    WorkspaceSelection::File(path)
                }
            })
            .or_else(|| self.workspace.selected.clone());
        let Some(selection) = selection else {
            return;
        };
        let (path, kind) = match selection {
            WorkspaceSelection::File(path) => (path, WorkspaceCreateKind::Note),
            WorkspaceSelection::Directory(path) => (path, WorkspaceCreateKind::Folder),
            WorkspaceSelection::Outline(_) => return,
        };
        self.workspace.selected = Some(match kind {
            WorkspaceCreateKind::Note => WorkspaceSelection::File(path.clone()),
            WorkspaceCreateKind::Folder => WorkspaceSelection::Directory(path.clone()),
        });
        if self.workspace.inline_rename.is_some() {
            self.commit_inline_rename(Some(window), cx);
        }
        self.begin_inline_rename(path, kind, window, cx);
        if let Some(rename) = self.workspace.inline_rename.as_mut() {
            rename.open_after = false;
        }
        cx.notify();
    }

    /// Delete：确认后删除指定（或当前选中）项（优先废纸篓）。
    pub(super) fn request_delete_workspace_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_delete_workspace_path(None, window, cx);
    }

    pub(super) fn request_delete_workspace_path(
        &mut self,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = path.or_else(|| match self.workspace.selected.clone() {
            Some(WorkspaceSelection::File(path) | WorkspaceSelection::Directory(path)) => {
                Some(path)
            }
            _ => None,
        });
        let Some(path) = path else {
            return;
        };
        self.workspace.selected = Some(if path.is_dir() {
            WorkspaceSelection::Directory(path.clone())
        } else {
            WorkspaceSelection::File(path.clone())
        });
        self.workspace.pending_delete_path = Some(path);
        self.open_delete_workspace_dialog(window, cx);
    }

    fn open_delete_workspace_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.workspace.pending_delete_path.as_ref() else {
            return;
        };
        let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
        let name = file_label(path);
        let title = i18n.t("dialog_delete_title", &[]);
        let message = i18n.t("dialog_delete_message", &[("name", name.as_str())]);
        let cancel = i18n.t("dialog_delete_cancel", &[]);
        let confirm = i18n.t("dialog_delete_confirm", &[]);
        let dims = ThemeDimensions::get(cx);
        let width = dims.dialog_width;
        let gap = dims.dialog_button_gap;
        let editor = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let message = message.clone();
            let cancel_editor = editor.clone();
            let confirm_editor = editor.clone();
            dialog
                .width(px(width))
                .title(title.clone())
                .keyboard(false)
                .overlay_closable(false)
                .close_button(false)
                .content(move |content, _, cx| {
                    let theme = cx.theme().clone();
                    let t = &crate::theme::ThemeTypography::DEFAULT;
                    content.child(
                        div()
                            .text_size(px(t.dialog_body_size))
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
                            Button::new("workspace-delete-cancel")
                                .label(cancel.clone())
                                .secondary()
                                .on_click(Self::dialog_button_click(
                                    cancel_editor,
                                    Self::on_cancel_workspace_delete,
                                )),
                        )
                        .child(
                            Button::new("workspace-delete-confirm")
                                .label(confirm.clone())
                                .danger()
                                .on_click(Self::dialog_button_click(
                                    confirm_editor,
                                    Self::on_confirm_workspace_delete,
                                )),
                        ),
                )
        });
    }

    pub(crate) fn on_cancel_workspace_delete(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        self.workspace.pending_delete_path = None;
        cx.notify();
    }

    pub(crate) fn on_confirm_workspace_delete(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        let Some(path) = self.workspace.pending_delete_path.take() else {
            return;
        };

        let was_dir = path.is_dir();
        let open_path = self.file_path.clone();
        let deleting_open = open_path
            .as_ref()
            .is_some_and(|open| open == &path || (was_dir && open.starts_with(&path)));

        // 脏缓冲且正是被删文件（或落在被删目录下）：先保存；失败则中止。
        if self.document_dirty && deleting_open {
            let Some(open) = open_path.as_ref() else {
                return;
            };
            if !self.save_to_existing_path(open, window, cx) {
                return;
            }
        }

        // 删除前收集索引清理名单（删后无法再扫目录）。
        let victims = self.collect_delete_index_victims(&path, was_dir);
        let parent = path.parent().map(Path::to_path_buf);
        match super::vault_entries::delete_path(&path) {
            Ok(_) => {
                for rel in victims {
                    self.knowledge.remove_document(&rel);
                }
                if deleting_open {
                    self.file_path = None;
                    self.document_dirty = false;
                    self.sync_active_file_binding(cx);
                }
                self.workspace.selected = None;
                let from_id = file_node_id(&path);
                self.workspace.expanded.remove(&from_id);
                if let Some(parent) = parent {
                    self.reload_directory_children(&parent);
                }
            }
            Err(err) => {
                self.show_workspace_create_failed_prompt(err.to_string(), window, cx);
            }
        }
        cx.notify();
    }

    /// 把 `source` 拖进 `dest_dir`（同名冲突 / 自树非法则拒绝并提示）。
    pub(super) fn move_workspace_entry_into(
        &mut self,
        source: PathBuf,
        dest_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.inline_rename.is_some() {
            return;
        }
        let Some(name) = source.file_name().map(|n| n.to_os_string()) else {
            return;
        };
        let dest = dest_dir.join(&name);
        if dest == source {
            return;
        }
        if source
            .parent()
            .is_some_and(|parent| parent == dest_dir.as_path())
        {
            return;
        }
        if super::vault_entries::is_invalid_move_target(&source, &dest_dir) {
            let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
            self.show_workspace_create_failed_prompt(
                i18n.t("workspace_move_into_self", &[]),
                window,
                cx,
            );
            return;
        }
        if dest.exists() {
            let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
            let detail = i18n.t(
                "workspace_rename_conflict",
                &[("name", &name.to_string_lossy())],
            );
            self.show_workspace_create_failed_prompt(detail, window, cx);
            return;
        }

        let kind = if source.is_dir() {
            WorkspaceCreateKind::Folder
        } else {
            WorkspaceCreateKind::Note
        };

        if self.begin_vault_move_with_link_policy(
            source.clone(),
            dest.clone(),
            kind,
            false,
            window,
            cx,
        ) {
            return;
        }

        if let Err(err) = std::fs::rename(&source, &dest) {
            self.show_workspace_create_failed_prompt(err.to_string(), window, cx);
            cx.notify();
            return;
        }

        self.finish_vault_path_move(&source, &dest, kind, false, Some(window), cx);
    }

    /// 删除前收集需要从知识索引抹掉的相对路径。
    fn collect_delete_index_victims(&self, path: &Path, was_dir: bool) -> Vec<String> {
        let Some(vault) = self.knowledge.vault.as_ref() else {
            return Vec::new();
        };
        let Some(rel) = vault.relative(path) else {
            return Vec::new();
        };
        if !was_dir {
            return vec![rel];
        }
        let prefix = format!("{rel}/");
        let mut victims: Vec<String> = self
            .knowledge
            .link_index()
            .by_name
            .values()
            .filter(|p| *p == &rel || p.starts_with(&prefix))
            .cloned()
            .collect();
        for file in vault.files() {
            if (file.path == rel || file.path.starts_with(&prefix))
                && !victims.iter().any(|p| p == &file.path)
            {
                victims.push(file.path.clone());
            }
        }
        victims
    }

    fn open_after_rename_if_needed(
        &mut self,
        path: PathBuf,
        open_after: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !open_after {
            return;
        }
        if let Some(window) = window {
            self.open_workspace_file(path, window, cx);
            return;
        }
        // 无 Window 时延后到当前 update 结束后再开，避免重入 Editor。
        self.defer_open_workspace_file(path, cx);
    }

    fn defer_open_workspace_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let Some(window) = cx.update(|cx| cx.active_window()) else {
                return;
            };
            let _ = cx.update_window(window, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.open_workspace_file(path, window, cx);
                });
            });
        })
        .detach();
    }

    fn defer_show_create_failed(&mut self, detail: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let Some(window) = cx.update(|cx| cx.active_window()) else {
                return;
            };
            let _ = cx.update_window(window, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.show_workspace_create_failed_prompt(detail, window, cx);
                });
            });
        })
        .detach();
    }

    /// 渲染 Files 面板图标工具栏（新建 / 排序 / 定位 / 折叠展开）。
    fn render_files_toolbar(
        &self,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> Div {
        let new_file = i18n.t("workspace_new_file", &[]);
        let new_folder = i18n.t("workspace_new_folder", &[]);
        let sort_label = i18n.t("workspace_sort", &[]);
        let locate = i18n.t("workspace_locate_file", &[]);
        let any_expanded = self.file_tree_has_expanded_dirs();
        let collapse_expand = if any_expanded {
            i18n.t("workspace_collapse_all", &[])
        } else {
            i18n.t("workspace_expand_all", &[])
        };
        let collapse_icon = if any_expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let current_sort = self.workspace.files_sort;
        let editor = cx.entity();
        let sort_items: Vec<(FilesSortMode, SharedString)> = FilesSortMode::MENU_OPTIONS
            .into_iter()
            .map(|mode| (mode, SharedString::from(i18n.t(mode.label_key(), &[]))))
            .collect();

        h_flex()
            .w_full()
            .items_center()
            .justify_center()
            .gap(px(2.0))
            .child(
                tool_button("workspace-new-file", IconName::File, cx)
                    .tooltip(new_file.clone())
                    .aria_label(new_file)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(parent) = this.workspace_create_parent_dir() {
                            this.create_workspace_note(parent, window, cx);
                        }
                    })),
            )
            .child(
                tool_button("workspace-new-folder", IconName::Folder, cx)
                    .tooltip(new_folder.clone())
                    .aria_label(new_folder)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(parent) = this.workspace_create_parent_dir() {
                            this.create_workspace_folder(parent, window, cx);
                        }
                    })),
            )
            .child(
                tool_button("workspace-sort", IconName::SortAscending, cx)
                    .tooltip(sort_label.clone())
                    .aria_label(sort_label)
                    .dropdown_menu(move |menu, _, _| {
                        let mut menu = menu;
                        for (mode, label) in sort_items.clone() {
                            let editor = editor.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(mode == current_sort)
                                    .on_click(move |_, _, cx| {
                                        editor.update(cx, |this, cx| {
                                            this.set_files_sort_mode(mode, cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                tool_button("workspace-locate-file", IconName::Map, cx)
                    .tooltip(locate.clone())
                    .aria_label(locate)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.locate_current_file_in_tree(cx);
                    })),
            )
            .child(
                tool_button("workspace-collapse-expand", collapse_icon, cx)
                    .tooltip(collapse_expand.clone())
                    .aria_label(collapse_expand)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_collapse_expand_file_tree(cx);
                    })),
            )
    }

    /// 渲染书签面板工具栏：接通现有收藏切换；分组/排序/定位/折叠暂禁用。
    fn render_bookmarks_toolbar(
        &self,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> Div {
        let can_toggle = self.knowledge_relative_path().is_some();
        let bookmarked = self
            .knowledge_relative_path()
            .as_deref()
            .is_some_and(|relative| self.knowledge.is_bookmarked(relative));
        let toggle_label = if bookmarked {
            i18n.t("knowledge_bookmark_remove", &[])
        } else {
            i18n.t("knowledge_bookmark_add", &[])
        };
        let unavailable = i18n.t("workspace_toolbar_unavailable", &[]);
        let star = tool_button(
            "knowledge-bookmark-toggle",
            if bookmarked {
                IconName::StarFill
            } else {
                IconName::Star
            }, cx)
        .tooltip(toggle_label.clone())
        .aria_label(toggle_label)
        .disabled(!can_toggle)
        .on_click(cx.listener(|this, _, _, cx| {
            if let Some(relative) = this.knowledge_relative_path() {
                this.knowledge.toggle_bookmark(&relative);
                cx.notify();
            }
        }));

        h_flex()
            .w_full()
            .items_center()
            .justify_center()
            .gap(px(2.0))
            .child(star)
            .child(
                tool_button("knowledge-bookmark-new-group", IconName::Folder, cx)
                    .tooltip(unavailable.clone())
                    .aria_label(unavailable.clone())
                    .disabled(true),
            )
            .child(
                tool_button("knowledge-bookmark-sort", IconName::SortAscending, cx)
                    .tooltip(unavailable.clone())
                    .aria_label(unavailable.clone())
                    .disabled(true),
            )
            .child(
                tool_button("knowledge-bookmark-locate", IconName::Map, cx)
                    .tooltip(unavailable.clone())
                    .aria_label(unavailable.clone())
                    .disabled(true),
            )
            .child(
                tool_button("knowledge-bookmark-collapse", IconName::ChevronDown, cx)
                    .tooltip(unavailable.clone())
                    .aria_label(unavailable)
                    .disabled(true),
            )
    }

    /// 渲染工作区文件面板。
    pub(super) fn render_workspace_panel(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.workspace.is_open {
            return None;
        }

        let search_open = self.workspace.search.is_some();
        let body = if search_open {
            self.render_workspace_search_view(theme, i18n, cx)
        } else {
            match self.knowledge.tab {
                crate::editor::knowledge::KnowledgeTab::Files => {
                    self.render_workspace_files_tree(theme, i18n, cx)
                }
                crate::editor::knowledge::KnowledgeTab::Tags => {
                    self.render_knowledge_tags(theme, i18n, cx)
                }
                crate::editor::knowledge::KnowledgeTab::Bookmarks => {
                    self.render_knowledge_bookmarks(theme, i18n, cx)
                }
                crate::editor::knowledge::KnowledgeTab::Links => {
                    self.render_knowledge_links(theme, i18n, cx)
                }
                // 搜索视图由 `workspace.search` 承载，上面已经单独分支。
                crate::editor::knowledge::KnowledgeTab::Search => {
                    self.render_workspace_files_tree(theme, i18n, cx)
                }
            }
        };
        // 侧栏顶栏：图标 Tab + 收起；高度与编辑区 TitleBar 对齐。
        let header_tabs = self.render_knowledge_tabs(theme, i18n, cx);
        let files_tab = !search_open
            && matches!(
                self.knowledge.tab,
                crate::editor::knowledge::KnowledgeTab::Files
            );
        let bookmarks_tab = !search_open
            && matches!(
                self.knowledge.tab,
                crate::editor::knowledge::KnowledgeTab::Bookmarks
            );
        let toolbar = if search_open {
            // 搜索视图只保留关闭；其余控件在搜索面板体内。
            h_flex().w_full().items_center().justify_end().child(
                tool_button("workspace-search-close", IconName::Close, cx)
                    .tooltip(i18n.t("workspace_search_close", &[]))
                    .aria_label(i18n.t("workspace_search_close", &[]))
                    .on_click(cx.listener(|this, _, _, cx| this.close_workspace_search(cx))),
            )
        } else if files_tab {
            self.render_files_toolbar(i18n, cx)
        } else if bookmarks_tab {
            self.render_bookmarks_toolbar(i18n, cx)
        } else {
            // 标签等面板：工具栏可空（刷新索引暂隐）。
            h_flex().w_full().items_center().justify_end()
        };

        let library_dock = self.render_library_dock(theme, i18n, cx);

        // 空白区可拖窗 / 双击缩放；Tab 等子 hitbox 在最上层时不抢成 Drag（同 TitleBar）。
        let title_drag = window.use_state(cx, |_, _| SidebarTitlebarDrag {
            should_move: false,
        });
        let is_windows = cfg!(target_os = "windows");
        let is_linux = cfg!(target_os = "linux");
        let is_macos = cfg!(target_os = "macos");

        Some(
            div()
                .id("workspace-panel")
                .debug_selector(|| "workspace-panel".to_string())
                .h_full()
                .w(px(panel_width))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .bg(theme.popover)
                // 右侧分隔线由拖拽手柄的 1px 线承担，此处不再画边框，避免出现双竖线。
                .child(
                    h_flex()
                        .id("workspace-titlebar")
                        .w_full()
                        .h(rgpui::title_bar::TITLE_BAR_HEIGHT)
                        .flex_shrink_0()
                        .items_center()
                        .px(px(8.0))
                        .when(is_macos, |this| {
                            this.pl(rgpui::title_bar::TITLE_BAR_LEFT_PADDING)
                        })
                        .when(is_windows, |this| {
                            this.window_control_area(WindowControlArea::Drag)
                        })
                        .on_mouse_down_out(window.listener_for(&title_drag, |state, _, _, _| {
                            state.should_move = false;
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            window.listener_for(&title_drag, |state, _, _, _| {
                                state.should_move = true;
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            window.listener_for(&title_drag, |state, _, _, _| {
                                state.should_move = false;
                            }),
                        )
                        .on_mouse_move(window.listener_for(&title_drag, |state, _, window, _| {
                            if state.should_move {
                                state.should_move = false;
                                window.start_window_move();
                            }
                        }))
                        .when(is_linux, |this| {
                            this.on_double_click(|_, window, _| window.zoom_window())
                        })
                        .when(is_macos, |this| {
                            this.on_double_click(|_, window, _| window.titlebar_double_click())
                        })
                        .child(header_tabs),
                )
                .child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .pt(px(6.0))
                        .pb(px(6.0))
                        .child(toolbar),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.0))
                        .w_full()
                        .flex()
                        .flex_col()
                        .child(body),
                )
                .child(library_dock)
                .into_any_element(),
        )
    }

    /// 渲染侧栏搜索视图：查询框 + 选项 + 状态 + 结果列表。
    fn render_workspace_search_view(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = self.workspace.search.as_ref() else {
            return div().into_any_element();
        };
        let radius = crate::theme::chrome_px(cx, "--radius", 4.0);
        let query = view.query.clone();
        let case_button = if view.options.match_case {
            Button::new("workspace-search-case")
                .label(i18n.t("find_match_case", &[]))
                .primary()
        } else {
            Button::new("workspace-search-case")
                .label(i18n.t("find_match_case", &[]))
                .secondary()
        }
        .compact()
        .on_click(cx.listener(|this, event, window, cx| {
            this.toggle_workspace_search_option(false, event, window, cx)
        }));
        let word_button = if view.options.whole_word {
            Button::new("workspace-search-word")
                .label(i18n.t("find_whole_word", &[]))
                .primary()
        } else {
            Button::new("workspace-search-word")
                .label(i18n.t("find_whole_word", &[]))
                .secondary()
        }
        .compact()
        .on_click(cx.listener(|this, event, window, cx| {
            this.toggle_workspace_search_option(true, event, window, cx)
        }));

        let results: Vec<AnyElement> = if view.hits.is_empty() {
            vec![
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("workspace_search_hint", &[]))
                    .into_any_element(),
            ]
        } else {
            view.hits
                .iter()
                .map(|hit| {
                    let relative = hit
                        .path
                        .strip_prefix(self.workspace.root.as_deref().unwrap_or(hit.path.as_path()))
                        .unwrap_or(&hit.path)
                        .display()
                        .to_string();
                    // 长行只显示匹配附近上下文，并把命中片段单独高亮。
                    let chars: Vec<char> = hit.preview.chars().collect();
                    let start = hit.match_start.min(chars.len());
                    let end = (start + hit.match_len).min(chars.len());
                    let head: String = chars[..start].iter().collect();
                    let matched: String = chars[start..end].iter().collect();
                    let tail: String = chars[end..].iter().collect();
                    let hit = hit.clone();
                    div()
                        .id(SharedString::from(format!(
                            "workspace-search-hit-{}-{}",
                            hit.path.display(),
                            hit.line
                        )))
                        .w_full()
                        .px(px(6.0))
                        .py(px(5.0))
                        .rounded(px(radius))
                        .cursor_pointer()
                        .hover(|this| this.bg(theme.border))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(12.0))
                                        .text_color(theme.accent)
                                        .truncate()
                                        .child(relative),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.0))
                                        .text_color(theme.muted_foreground)
                                        .child(format!("L{}", hit.line)),
                                ),
                        )
                        .child(
                            div()
                                .mt(px(2.0))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .child(div().text_size(px(12.0)).child(head))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .bg(theme.accent)
                                        .text_color(theme.accent_foreground)
                                        .rounded(px(2.0))
                                        .child(matched),
                                )
                                .child(div().text_size(px(12.0)).child(tail)),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_workspace_search_hit(hit.clone(), window, cx)
                        }))
                        .into_any_element()
                })
                .collect()
        };

        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(8.0))
            // 输入框独占一行：侧栏只有 200 多像素，和两个选项按钮挤同一行
            // 会把输入区压成一条缝。选项挪到下一行，搜索词才有地方显示。
            .child(div().w_full().min_w(px(0.0)).child(Input::new(&query)))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.0))
                    .items_center()
                    .child(case_button)
                    .child(word_button),
            )
            .child(
                div()
                    .h(px(18.0))
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(view.status.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(results),
            )
            .into_any_element()
    }

    /// 渲染独立的右侧大纲面板。
    pub(super) fn render_outline_sidebar(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        panel_width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.workspace.outline_panel_open {
            return None;
        }

        self.sync_workspace_outline(cx);
        let theme_dimensions = ThemeDimensions::get(cx);
        let d = &theme_dimensions;
        let header = div()
            .px(px(12.0))
            .pt(px(12.0))
            .pb(px(8.0))
            .flex()
            .border_b(px(d.dialog_border_width))
            .border_color(theme.border)
            .child(
                div()
                    .text_color(theme.foreground)
                    .child(i18n.t("workspace_tab_outline", &[])),
            );

        Some(
            div()
                .id("outline-sidebar")
                .debug_selector(|| "outline-sidebar".to_string())
                .h_full()
                .w(px(panel_width))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .bg(theme.popover)
                .border_l(px(d.dialog_border_width))
                .border_color(theme.border)
                .child(header)
                .child(self.render_workspace_outline_tree(theme, i18n))
                .into_any_element(),
        )
    }

    /// 渲染工作区文件树（含空状态与报错状态）。
    ///
    /// 这里刻意不用框架 `Tree`：它是子视图，命中框 id 只保证帧内唯一，面板一旦
    /// 与其它元素混着复用，树就会「看得见却点不动、鼠标停在文本光标上」。改成
    /// 自己摊平渲染后，行属于编辑器本帧的元素树，点击直接用 `on_click` 打开文件。
    fn render_workspace_files_tree(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.workspace.root.is_none() {
            let title = i18n.t("workspace_no_file_title", &[]);
            let message = i18n.t("workspace_no_file_message", &[]);
            return self.render_workspace_empty_state(title.as_str(), message.as_str(), theme);
        }

        if let Some(error) = self.workspace.file_error.as_ref() {
            let title = i18n.t("workspace_scan_failed", &[]);
            return self.render_workspace_empty_state(title.as_str(), error, theme);
        }

        let Some(root) = self.workspace.file_tree.as_ref() else {
            let message = i18n.t("workspace_empty_files", &[]);
            return self.render_workspace_empty_state("", message.as_str(), theme);
        };

        let mut rows = Vec::new();
        flatten_file_tree(root, &self.workspace.expanded, 0, &mut rows);
        let selected_path = match &self.workspace.selected {
            Some(WorkspaceSelection::File(path) | WorkspaceSelection::Directory(path)) => {
                Some(path.as_path())
            }
            _ => None,
        };
        let renaming_path = self
            .workspace
            .inline_rename
            .as_ref()
            .map(|rename| rename.path.as_path());
        let rename_input = self
            .workspace
            .inline_rename
            .as_ref()
            .map(|rename| rename.input.clone());
        let row_elements =
            rows.iter()
                .enumerate()
                .map(|(ix, row)| {
                    let row_path = match &row.node.kind {
                        WorkspaceTreeKind::Directory(path)
                        | WorkspaceTreeKind::MarkdownFile(path) => Some(path.as_path()),
                        WorkspaceTreeKind::Heading { .. } => None,
                    };
                    let rename_for_row = if renaming_path == row_path {
                        rename_input.clone()
                    } else {
                        None
                    };
                    render_workspace_file_row(ix, row, selected_path, rename_for_row, theme, cx)
                })
                .collect::<Vec<_>>();

        let focus = self.workspace.file_tree_focus.clone();
        let panel = div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .px(px(8.0))
            .py(px(10.0))
            .when_some(focus, |el, handle| {
                el.key_context("WorkspaceFileTree").track_focus(&handle)
            })
            .child(
                div()
                    .id("workspace-file-list")
                    .w_full()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.workspace.file_list_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .children(row_elements),
            );

        if self.workspace.file_tree_truncated {
            // 数字走参数，避免常量调整后文案与实际截断值脱节。
            let limit = WORKSPACE_SCAN_MAX_ENTRIES.to_string();
            let hint = i18n.t("workspace_files_truncated", &[("limit", limit.as_str())]);
            panel.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(4.0))
                    .pt(px(6.0))
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(hint)),
            )
        } else {
            panel
        }
        .into_any_element()
    }

    /// 渲染工作区大纲树（为空时显示空状态；列表由框架树承载）。
    fn render_workspace_outline_tree(&self, theme: &Theme, i18n: &I18nSnapshot) -> AnyElement {
        if self.workspace.outline_tree.is_empty() {
            let message = i18n.t("workspace_empty_outline", &[]);
            return self.render_workspace_empty_state("", message.as_str(), theme);
        }

        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .px(px(8.0))
            .py(px(10.0))
            .child(Tree::new(
                &self.outline_tree_state,
                move |ix, entry, selected, _, cx| render_outline_tree_row(ix, entry, selected, cx),
            ))
            .into_any_element()
    }

    /// 渲染工作区空状态（窄栏内居中换行，不再用框架 `EmptyState` 以免定宽内边距撑出横向溢出）。
    pub(super) fn render_workspace_empty_state(
        &self,
        title: &str,
        message: &str,
        theme: &Theme,
    ) -> AnyElement {
        // 无标题的调用点把说明文字提升为标题。
        let (title, description) = if title.is_empty() {
            (message.to_string(), None)
        } else {
            (title.to_string(), Some(message.to_string()))
        };
        let t = &ThemeTypography::DEFAULT;
        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .px(px(16.0))
            .py(px(24.0))
            .child(
                div()
                    .w_full()
                    .max_w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .max_w_full()
                            .text_align(TextAlign::Center)
                            .text_size(px(14.0))
                            .line_height(px(t.text_size * t.text_line_height))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .when_some(description, |this, description| {
                        this.child(
                            div()
                                .w_full()
                                .max_w_full()
                                .text_align(TextAlign::Center)
                                .text_size(px(12.0))
                                .line_height(px(12.0 * 1.6))
                                .text_color(theme.muted_foreground)
                                .child(description),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// 由大纲模型构造框架树节点（展开态取自工作区 `expanded` 集合）。
fn outline_tree_item(node: &WorkspaceTreeNode, expanded: &HashSet<String>) -> TreeItem {
    let has_children = !node.children.is_empty();
    TreeItem::new(node.id.clone(), node.label.clone())
        .expanded(has_children && expanded.contains(&node.id))
        .children(
            node.children
                .iter()
                .map(|child| outline_tree_item(child, expanded)),
        )
}

/// 渲染框架大纲树的一行（箭头 + 标签；标题节点无图标，选中走框架 `list` 样式）。
fn render_outline_tree_row(ix: usize, entry: &TreeEntry, selected: bool, cx: &mut App) -> ListItem {
    let theme = Theme::global(cx).clone();
    let t = &ThemeTypography::DEFAULT;
    let arrow = if entry.is_folder() {
        if entry.is_expanded() { "v" } else { ">" }
    } else {
        ""
    };
    ListItem::new(ix)
        .debug_selector(move || format!("ws-outline-row-{ix}"))
        .h(px(WORKSPACE_ROW_HEIGHT))
        .pl(px(8.0 + entry.depth() as f32 * WORKSPACE_ROW_INDENT))
        .rounded(px(6.0))
        .cursor_pointer()
        .selected(selected)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(14.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(theme.muted_foreground)
                        .child(arrow),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .truncate()
                        .text_size(px(t.text_size * 0.9))
                        .line_height(px(t.text_size * t.text_line_height))
                        .text_color(if selected {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .child(entry.item().label.clone()),
                ),
        )
}
/// 文件树里可见的一行：节点、缩进层级、是否已展开。
struct FileTreeRow<'a> {
    node: &'a WorkspaceTreeNode,
    depth: usize,
    expanded: bool,
}

/// 按 `expanded` 把文件树模型摊平成可见行（自己渲染的核心，替掉框架 `Tree`）。
fn flatten_file_tree<'a>(
    node: &'a WorkspaceTreeNode,
    expanded: &HashSet<String>,
    depth: usize,
    out: &mut Vec<FileTreeRow<'a>>,
) {
    let is_expanded =
        matches!(node.kind, WorkspaceTreeKind::Directory(_)) && expanded.contains(&node.id);
    out.push(FileTreeRow {
        node,
        depth,
        expanded: is_expanded,
    });
    if is_expanded {
        for child in &node.children {
            flatten_file_tree(child, expanded, depth + 1, out);
        }
    }
}

/// 渲染文件树的一行（箭头 + 图标 + 标签；目录点开合，文件点开文档）。
fn render_workspace_file_row(
    ix: usize,
    row: &FileTreeRow<'_>,
    selected_path: Option<&Path>,
    rename_input: Option<Entity<InputState>>,
    theme: &Theme,
    cx: &mut Context<Editor>,
) -> AnyElement {
    let t = &ThemeTypography::DEFAULT;
    let is_folder = matches!(row.node.kind, WorkspaceTreeKind::Directory(_));
    let arrow = if is_folder && row.expanded {
        "v"
    } else if is_folder {
        ">"
    } else {
        ""
    };
    let (icon_path, icon_data, icon_color) = if is_folder {
        (
            IconName::Folder.path(),
            Some(IconName::Folder.bytes()),
            Hsla::from(rgba(0xf59e0bff)),
        )
    } else {
        (
            IconName::File.path(),
            Some(IconName::File.bytes()),
            Hsla::from(rgba(0x2563ebff)),
        )
    };
    let selected = match &row.node.kind {
        WorkspaceTreeKind::MarkdownFile(path) | WorkspaceTreeKind::Directory(path) => {
            selected_path == Some(path.as_path())
        }
        WorkspaceTreeKind::Heading { .. } => false,
    };
    let node_id = row.node.id.clone();
    let kind = row.node.kind.clone();
    let label = row.node.label.clone();
    let drag_label = SharedString::from(label.clone());
    let folder_path = match &row.node.kind {
        WorkspaceTreeKind::Directory(path) => Some(path.clone()),
        _ => None,
    };
    let entry_path = match &row.node.kind {
        WorkspaceTreeKind::MarkdownFile(path) | WorkspaceTreeKind::Directory(path) => {
            Some(path.clone())
        }
        WorkspaceTreeKind::Heading { .. } => None,
    };
    let drop_dest_dir = match &row.node.kind {
        WorkspaceTreeKind::Directory(path) => Some(path.clone()),
        WorkspaceTreeKind::MarkdownFile(path) => path.parent().map(Path::to_path_buf),
        WorkspaceTreeKind::Heading { .. } => None,
    };
    let row_bg = if selected {
        theme.border
    } else {
        theme.popover
    };
    let hover_bg = theme.border;
    let drop_bg = theme.accent;
    let row_depth = row.depth;
    let editor = cx.entity();
    let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
    let add_file_label = i18n.t("workspace_ctx_add_file", &[]);
    let add_folder_label = i18n.t("workspace_ctx_add_folder", &[]);
    let rename_label = i18n.t("workspace_ctx_rename", &[]);
    let delete_label = i18n.t("workspace_ctx_delete", &[]);
    let renaming = rename_input.is_some();

    let label_el: AnyElement = if let Some(input) = rename_input {
        div()
            .flex_1()
            .min_w(px(0.0))
            .child(Input::new(&input))
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .truncate()
            .text_size(px(t.text_size * 0.9))
            .line_height(px(t.text_size * t.text_line_height))
            .text_color(if selected {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .child(label)
            .into_any_element()
    };

    let mut row_el = div()
        .id(("ws-file-row", ix))
        .debug_selector(move || format!("ws-tree-row-{ix}"))
        .h(px(WORKSPACE_ROW_HEIGHT))
        .pl(px(8.0 + row_depth as f32 * WORKSPACE_ROW_INDENT))
        .pr(px(6.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(row_bg)
        .hover(move |this| this.bg(hover_bg))
        .on_click(cx.listener(move |this, _, window, cx| {
            if this.workspace.inline_rename.is_some() {
                return;
            }
            this.on_workspace_row_click(node_id.clone(), kind.clone(), window, cx);
        }))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(14.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(theme.muted_foreground)
                        .child(arrow),
                )
                .child(
                    svg()
                        .path(icon_path)
                        .when_some(icon_data, |svg, data| svg.data(data))
                        .size(px(16.0))
                        .flex_shrink_0()
                        .text_color(icon_color)
                        .into_any_element(),
                )
                .child(label_el),
        );

    if !renaming {
        if let Some(entry_path) = entry_path.clone() {
            let payload = WorkspaceEntryDrag {
                path: entry_path,
                label: drag_label,
            };
            row_el = row_el.on_drag(payload, |data, _pos, _window, cx| cx.new(|_| data.clone()));
        }
        if let Some(dest_dir) = drop_dest_dir.clone() {
            let editor_for_drop = editor.clone();
            row_el = row_el
                .can_drop(|dragged, _window, _cx| dragged.is::<WorkspaceEntryDrag>())
                .drag_over::<WorkspaceEntryDrag>(move |style, _, _, _| style.bg(drop_bg))
                .on_drop(move |dragged: &WorkspaceEntryDrag, window, cx| {
                    let source = dragged.path.clone();
                    let dest_dir = dest_dir.clone();
                    editor_for_drop.update(cx, |this, cx| {
                        this.move_workspace_entry_into(source, dest_dir, window, cx);
                    });
                });
        }
    }

    if entry_path.is_none() && folder_path.is_none() {
        return row_el.into_any_element();
    }

    row_el
        .context_menu(move |menu, _window, _cx| {
            let editor = editor.clone();
            let mut menu = menu;
            if let Some(folder_path) = folder_path.clone() {
                let folder_for_file = folder_path.clone();
                let folder_for_folder = folder_path;
                menu = menu
                    .item(PopupMenuItem::new(add_file_label.clone()).on_click({
                        let editor = editor.clone();
                        move |_, window, cx| {
                            editor.update(cx, |this, cx| {
                                this.create_workspace_note(folder_for_file.clone(), window, cx);
                            });
                        }
                    }))
                    .item(PopupMenuItem::new(add_folder_label.clone()).on_click({
                        let editor = editor.clone();
                        move |_, window, cx| {
                            editor.update(cx, |this, cx| {
                                this.create_workspace_folder(folder_for_folder.clone(), window, cx);
                            });
                        }
                    }));
            }
            if let Some(entry_path) = entry_path.clone() {
                let rename_path = entry_path.clone();
                let delete_path = entry_path;
                menu = menu
                    .item(PopupMenuItem::new(rename_label.clone()).on_click({
                        let editor = editor.clone();
                        move |_, window, cx| {
                            editor.update(cx, |this, cx| {
                                this.rename_workspace_path(Some(rename_path.clone()), window, cx);
                            });
                        }
                    }))
                    .item(PopupMenuItem::new(delete_label.clone()).on_click({
                        let editor = editor.clone();
                        move |_, window, cx| {
                            editor.update(cx, |this, cx| {
                                this.request_delete_workspace_path(
                                    Some(delete_path.clone()),
                                    window,
                                    cx,
                                );
                            });
                        }
                    }));
            }
            menu
        })
        .into_any_element()
}

/// 判断路径是否为 Markdown 文件（`md` 后缀）。
fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("md"))
}

/// 判断目录是否属于跳过名单（大小写不敏感，兼容 Windows）。
fn is_ignored_workspace_dir(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    WORKSPACE_IGNORED_DIRS
        .iter()
        .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

/// 扫描目录生成工作区文件树（仅目录与 Markdown 文件）。
fn scan_workspace_dir(path: &Path) -> Result<(WorkspaceTreeNode, bool)> {
    scan_workspace_dir_at(path, 0, true, WORKSPACE_SCAN_MAX_ENTRIES)
}

/// 只读取当前目录的直接子项，子目录内容等展开时再扫描。
///
/// 根目录不可读仍是错误（交给 UI 提示）；子目录不可读或单条 entry 失败只
/// 降级成空节点 / 跳过，不让整棵树消失。深度与条目上限防止大目录卡 UI。
///
/// 返回 `(节点, 是否截断)`：当前目录的条目超过 `max_entries` 时为 true，调用方据此向用户提示文件树不完整。`max_entries` 仅供
/// 测试传入较小上限，生产路径固定用 `WORKSPACE_SCAN_MAX_ENTRIES`。
fn scan_workspace_dir_at(
    path: &Path,
    depth: usize,
    is_root: bool,
    max_entries: usize,
) -> Result<(WorkspaceTreeNode, bool)> {
    let empty_node = || {
        let (mtime_ms, birthtime_ms) = read_path_times(path);
        WorkspaceTreeNode {
            id: file_node_id(path),
            label: file_label(path),
            kind: WorkspaceTreeKind::Directory(path.to_path_buf()),
            children: Vec::new(),
            loaded: true,
            mtime_ms,
            birthtime_ms,
        }
    };

    if depth >= WORKSPACE_SCAN_MAX_DEPTH {
        return Ok((empty_node(), false));
    }

    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(err) if is_root => {
            return Err(
                anyhow::Error::new(err).context(format!("failed to read '{}'", path.display()))
            );
        }
        Err(_) => return Ok((empty_node(), false)),
    };

    // 收到上限即停，只多看一条用于判断是否还有更多：避免大目录全量入内存。
    let mut all_children = Vec::new();
    let mut truncated = false;
    for entry in entries {
        let Ok(entry) = entry else { continue };
        if all_children.len() >= max_entries {
            truncated = true;
            break;
        }
        all_children.push(entry);
    }

    let mut children = Vec::new();
    for entry in all_children {
        let entry_path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let (mtime_ms, birthtime_ms) = entry
            .metadata()
            .ok()
            .map(|meta| times_from_metadata(&meta))
            .unwrap_or((None, None));
        if file_type.is_dir() {
            if is_ignored_workspace_dir(&entry_path) {
                continue;
            }
            children.push(WorkspaceTreeNode {
                id: file_node_id(&entry_path),
                label: file_label(&entry_path),
                kind: WorkspaceTreeKind::Directory(entry_path),
                children: Vec::new(),
                loaded: depth + 1 >= WORKSPACE_SCAN_MAX_DEPTH,
                mtime_ms,
                birthtime_ms,
            });
        } else if file_type.is_file() && is_markdown_file(&entry_path) {
            children.push(WorkspaceTreeNode {
                id: file_node_id(&entry_path),
                label: file_label(&entry_path),
                kind: WorkspaceTreeKind::MarkdownFile(entry_path),
                children: Vec::new(),
                loaded: true,
                mtime_ms,
                birthtime_ms,
            });
        }
    }

    // 扫描阶段先按名称升序；真正模式在挂到 WorkspaceState 后再 `resort`。
    sort_file_tree_children(&mut children, FilesSortMode::NameAsc);

    let (mtime_ms, birthtime_ms) = read_path_times(path);
    Ok((
        WorkspaceTreeNode {
            id: file_node_id(path),
            label: file_label(path),
            kind: WorkspaceTreeKind::Directory(path.to_path_buf()),
            children,
            loaded: true,
            mtime_ms,
            birthtime_ms,
        },
        truncated,
    ))
}

/// 同级唯一名：`base` / `base 1` / `base 2`…（大小写不敏感，对齐 Web）。
fn unique_child_name(existing: &HashSet<String>, base: &str, ext: &str) -> String {
    let full = format!("{base}{ext}");
    if !existing.contains(&full.to_ascii_lowercase()) {
        return full;
    }
    for i in 1..1000 {
        let candidate = format!("{base} {i}{ext}");
        if !existing.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    format!("{base} {}{ext}", uuid::Uuid::new_v4())
}

/// 工具栏新建目标目录：单选文件夹→其下；单选文件→父目录；否则库根。
fn create_target_directory(selected: Option<&WorkspaceSelection>, root: &Path) -> PathBuf {
    match selected {
        Some(WorkspaceSelection::Directory(path)) => path.clone(),
        Some(WorkspaceSelection::File(path)) => path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf()),
        Some(WorkspaceSelection::Outline(_)) | None => root.to_path_buf(),
    }
}

fn sibling_entry_names(parent: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    let Ok(entries) = std::fs::read_dir(parent) else {
        return names;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            names.insert(name.to_ascii_lowercase());
        }
    }
    names
}

fn is_path_inside_root(path: &Path, root: &Path) -> bool {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // 目标可能尚未存在（即将创建）：尽量规范化已有父目录再拼接文件名。
    let path = match std::fs::canonicalize(path) {
        Ok(path) => path,
        Err(_) => {
            let parent = path
                .parent()
                .and_then(|parent| std::fs::canonicalize(parent).ok())
                .unwrap_or_else(|| {
                    path.parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| path.to_path_buf())
                });
            match path.file_name() {
                Some(name) => parent.join(name),
                None => parent,
            }
        }
    };
    path == root || path.starts_with(&root)
}

fn normalize_note_rename(trimmed: &str, original_name: &str) -> String {
    let original_ext = Path::new(original_name)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_else(|| ".md".to_string());
    if Path::new(trimmed).extension().is_some() {
        trimmed.to_string()
    } else {
        format!("{trimmed}{original_ext}")
    }
}

/// 强制重读目录子项（已加载也覆盖），供新建后刷新。
fn reload_workspace_directory(
    node: &mut WorkspaceTreeNode,
    target_id: &str,
    path: &Path,
    depth: usize,
) -> Option<bool> {
    if node.id == target_id {
        match scan_workspace_dir_at(path, depth, depth == 0, WORKSPACE_SCAN_MAX_ENTRIES) {
            Ok((scanned, truncated)) => {
                node.children = scanned.children;
                node.loaded = true;
                return Some(truncated);
            }
            Err(_) => return None,
        }
    }
    for child in &mut node.children {
        if let Some(truncated) = reload_workspace_directory(child, target_id, path, depth) {
            return Some(truncated);
        }
    }
    None
}

/// 延迟读取展开目录的直接子项，并更新原树节点。
fn load_workspace_directory(
    node: &mut WorkspaceTreeNode,
    target_id: &str,
    path: &Path,
    depth: usize,
) -> Option<bool> {
    if node.id == target_id {
        if node.loaded {
            return None;
        }
        match scan_workspace_dir_at(path, depth, false, WORKSPACE_SCAN_MAX_ENTRIES) {
            Ok((scanned, truncated)) => {
                node.children = scanned.children;
                node.loaded = true;
                return Some(truncated);
            }
            Err(_) => return None,
        }
    }
    for child in &mut node.children {
        if let Some(truncated) = load_workspace_directory(child, target_id, path, depth) {
            return Some(truncated);
        }
    }
    None
}

/// 取路径的文件名作为节点展示标签。
fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// 按路径生成文件节点的稳定标识。
fn file_node_id(path: &Path) -> String {
    format!("file:{}", path.to_string_lossy())
}

/// 从元数据提取修改/创建时间（毫秒）。
fn times_from_metadata(meta: &fs::Metadata) -> (Option<u64>, Option<u64>) {
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(system_time_to_epoch_ms);
    let birthtime_ms = meta
        .created()
        .ok()
        .and_then(system_time_to_epoch_ms);
    (mtime_ms, birthtime_ms)
}

/// 读取路径的修改/创建时间。
fn read_path_times(path: &Path) -> (Option<u64>, Option<u64>) {
    fs::metadata(path)
        .ok()
        .map(|meta| times_from_metadata(&meta))
        .unwrap_or((None, None))
}

fn system_time_to_epoch_ms(time: std::time::SystemTime) -> Option<u64> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_millis() as u64)
}

/// 同级排序：目录优先，再按 `FilesSortMode`（对齐 Web）。
fn sort_file_tree_children(children: &mut [WorkspaceTreeNode], mode: FilesSortMode) {
    children.sort_by(|left, right| {
        let left_dir = matches!(left.kind, WorkspaceTreeKind::Directory(_));
        let right_dir = matches!(right.kind, WorkspaceTreeKind::Directory(_));
        right_dir.cmp(&left_dir).then_with(|| match mode {
            FilesSortMode::NameAsc => cmp_label_ci(left, right),
            FilesSortMode::NameDesc => cmp_label_ci(right, left),
            FilesSortMode::MtimeAsc => cmp_time(left.mtime_ms, right.mtime_ms)
                .then_with(|| cmp_label_ci(left, right)),
            FilesSortMode::MtimeDesc => cmp_time(right.mtime_ms, left.mtime_ms)
                .then_with(|| cmp_label_ci(left, right)),
            FilesSortMode::BirthtimeAsc => cmp_time(left.birthtime_ms, right.birthtime_ms)
                .then_with(|| cmp_label_ci(left, right)),
            FilesSortMode::BirthtimeDesc => cmp_time(right.birthtime_ms, left.birthtime_ms)
                .then_with(|| cmp_label_ci(left, right)),
        })
    });
}

fn cmp_label_ci(left: &WorkspaceTreeNode, right: &WorkspaceTreeNode) -> std::cmp::Ordering {
    left.label.to_lowercase().cmp(&right.label.to_lowercase())
}

fn cmp_time(left: Option<u64>, right: Option<u64>) -> std::cmp::Ordering {
    left.unwrap_or(0).cmp(&right.unwrap_or(0))
}

/// 递归按模式重排整棵文件树。
fn sort_file_tree_recursive(node: &mut WorkspaceTreeNode, mode: FilesSortMode) {
    sort_file_tree_children(&mut node.children, mode);
    for child in &mut node.children {
        sort_file_tree_recursive(child, mode);
    }
}

/// 收集文件树中已出现的目录节点 id（用于全部展开）。
fn collect_directory_ids(node: &WorkspaceTreeNode, out: &mut Vec<String>) {
    if matches!(node.kind, WorkspaceTreeKind::Directory(_)) {
        out.push(node.id.clone());
        for child in &node.children {
            collect_directory_ids(child, out);
        }
    }
}

/// 按视口宽度计算工作区面板宽度（含上下限夹取）。
pub(super) fn workspace_panel_width_for_viewport(viewport_width: f32) -> f32 {
    let target = viewport_width * WORKSPACE_TARGET_RATIO;
    target.clamp(WORKSPACE_MIN_WIDTH, WORKSPACE_MAX_WIDTH)
}

/// 左右两块面板同屏时的单块宽度：给正文留够 `CONTENT_MIN_WIDTH_WITH_BOTH_PANELS`，
/// 两块面板平分剩余空间，但不低于 `SIDE_PANEL_MIN_WIDTH_WITH_BOTH`。
pub(super) fn clamp_side_panel_width_with_both(viewport_width: f32, base: f32) -> f32 {
    let available =
        (viewport_width - CONTENT_MIN_WIDTH_WITH_BOTH_PANELS - WORKSPACE_RESIZE_HANDLE_WIDTH)
            .max(0.0);
    base.min(available / 2.0)
        .max(SIDE_PANEL_MIN_WIDTH_WITH_BOTH)
}

/// 把用户拖拽宽度夹取到允许的手动范围内。
pub(super) fn clamp_workspace_panel_resize_width(width: f32) -> f32 {
    width.clamp(
        WORKSPACE_PANEL_RESIZE_MIN_WIDTH,
        WORKSPACE_PANEL_RESIZE_MAX_WIDTH,
    )
}

/// 裁剪大纲中已不存在节点的展开与选中状态。
fn prune_outline_state(workspace: &mut WorkspaceState, outline: &[WorkspaceTreeNode]) {
    let mut current_ids = HashSet::new();
    collect_node_ids(outline, &mut current_ids);
    workspace
        .expanded
        .retain(|id| !is_outline_node_id(id) || current_ids.contains(id));

    if matches!(
        &workspace.selected,
        Some(WorkspaceSelection::Outline(id)) if !current_ids.contains(id)
    ) {
        workspace.selected = None;
    }
}

/// 收集大纲树中全部节点的标识。
fn collect_node_ids(nodes: &[WorkspaceTreeNode], ids: &mut HashSet<String>) {
    for node in nodes {
        ids.insert(node.id.clone());
        collect_node_ids(&node.children, ids);
    }
}

/// 首次打开大纲时展开所有含子标题的节点。
fn expand_outline_nodes(nodes: &[WorkspaceTreeNode], expanded: &mut HashSet<String>) {
    for node in nodes {
        if !node.children.is_empty() {
            expanded.insert(node.id.clone());
            expand_outline_nodes(&node.children, expanded);
        }
    }
}

/// 判断标识是否为大纲节点标识。
fn is_outline_node_id(id: &str) -> bool {
    id.starts_with("outline:")
}

/// 在大纲树中按标识查找标题源码行号。
fn find_outline_line(nodes: &[WorkspaceTreeNode], id: &str) -> Option<usize> {
    for node in nodes {
        if node.id == id {
            if let WorkspaceTreeKind::Heading { line, .. } = node.kind {
                return Some(line);
            }
            return None;
        }
        if let Some(line) = find_outline_line(&node.children, id) {
            return Some(line);
        }
    }
    None
}

/// 从 Markdown 源码解析标题大纲树（跳过围栏代码块内标题）。
fn build_outline_tree(markdown: &str) -> Vec<WorkspaceTreeNode> {
    let mut roots = Vec::new();
    let mut stack: Vec<(u8, Vec<usize>)> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let lines = markdown.lines().collect::<Vec<_>>();

    for (line_index, line) in lines.iter().copied().enumerate() {
        let trimmed = line.trim_start();
        if let Some((marker, len)) = fence {
            if is_closing_fence(trimmed, marker, len) {
                fence = None;
            }
            continue;
        }

        if let Some(next_fence) = opening_fence(trimmed) {
            fence = Some(next_fence);
            continue;
        }

        if let Some((level, title)) = BlockKind::parse_heading_line(line) {
            push_outline_heading(&mut roots, &mut stack, line_index, level, title);
            continue;
        }

        // Setext 标题的锚点是标题文字行；下划线行本身不进入大纲。
        if let Some(level) = BlockKind::parse_setext_rule(trimmed)
            && let Some(title_line) = line_index
                .checked_sub(1)
                .and_then(|previous| lines.get(previous).copied())
                .filter(|previous| is_setext_title_line(previous))
        {
            push_outline_heading(
                &mut roots,
                &mut stack,
                line_index - 1,
                level,
                title_line.trim().to_string(),
            );
        }
    }

    roots
}

/// Setext 下划线只能修饰普通段落文字，不能把标题、围栏或分隔线误作标题。
fn is_setext_title_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    !trimmed.is_empty()
        && BlockKind::parse_heading_line(line).is_none()
        && BlockKind::parse_setext_rule(trimmed).is_none()
        && opening_fence(trimmed).is_none()
}

/// 把标题按层级插入大纲树，并保留标题源码行号。
fn push_outline_heading(
    roots: &mut Vec<WorkspaceTreeNode>,
    stack: &mut Vec<(u8, Vec<usize>)>,
    line: usize,
    level: u8,
    title: String,
) {
    while stack
        .last()
        .is_some_and(|(parent_level, _)| *parent_level >= level)
    {
        stack.pop();
    }

    let node = WorkspaceTreeNode {
        id: format!("outline:{line}"),
        label: title,
        kind: WorkspaceTreeKind::Heading { line, level },
        children: Vec::new(),
        loaded: true,
        mtime_ms: None,
        birthtime_ms: None,
    };

    let siblings = if let Some((_, parent_path)) = stack.last() {
        children_at_path_mut(roots, parent_path)
    } else {
        roots
    };
    siblings.push(node);

    let mut node_path = stack
        .last()
        .map(|(_, path)| path.clone())
        .unwrap_or_default();
    node_path.push(siblings.len() - 1);
    stack.push((level, node_path));
}

/// 按下标路径取大纲树中某节点的子节点列表。
fn children_at_path_mut<'a>(
    nodes: &'a mut Vec<WorkspaceTreeNode>,
    path: &[usize],
) -> &'a mut Vec<WorkspaceTreeNode> {
    let mut current = nodes;
    for &index in path {
        current = &mut current[index].children;
    }
    current
}

/// 解析行首的围栏起始标记（至少三个反引号或波浪线）。
fn opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|ch| *ch == marker).count();
    (len >= 3).then_some((marker, len))
}

/// 判断该行是否为匹配的围栏结束标记。
fn is_closing_fence(trimmed: &str, marker: char, len: usize) -> bool {
    let count = trimmed.chars().take_while(|ch| *ch == marker).count();
    count >= len && trimmed[count..].trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::{
        SIDE_PANEL_MIN_WIDTH_WITH_BOTH, WORKSPACE_PANEL_RESIZE_MAX_WIDTH,
        WORKSPACE_PANEL_RESIZE_MIN_WIDTH, WORKSPACE_SCAN_MAX_DEPTH, WORKSPACE_SCAN_MAX_ENTRIES,
        WORKSPACE_SEARCH_MAX_HITS, FilesSortMode, WorkspaceSearchOptions, WorkspaceSelection,
        WorkspaceState, WorkspaceTreeKind, WorkspaceTreeNode, build_outline_tree,
        clamp_side_panel_width_with_both, clamp_workspace_panel_resize_width,
        create_target_directory, find_outline_line, flatten_file_tree, is_path_inside_root,
        load_workspace_directory, locate_source_match, normalize_note_rename, outline_tree_item,
        prune_outline_state, scan_workspace_dir, scan_workspace_dir_at, search_workspace,
        sort_file_tree_children, unique_child_name, workspace_panel_width_for_viewport,
    };
    use std::collections::HashSet;
    use std::fs;
    use std::path::PathBuf;

    use rgpui::{AppContext, TestAppContext};

    use super::super::Editor;
    use crate::components::InlineTextTree;
    use crate::i18n::I18nManager;

    #[test]
    fn workspace_scan_keeps_dirs_and_md_files_only() {
        let root =
            std::env::temp_dir().join(format!("inimark-workspace-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("nested")).expect("create dirs");
        fs::write(root.join("a.md"), "a").expect("write md");
        fs::write(root.join("a.txt"), "ignored").expect("write txt");
        fs::write(root.join("nested").join("b.md"), "b").expect("write nested md");

        let (mut tree, _truncated) = scan_workspace_dir(&root).expect("scan tree");
        let labels = tree
            .children
            .iter()
            .map(|node| node.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, vec!["nested", "a.md"]);
        assert!(matches!(
            tree.children[0].kind,
            WorkspaceTreeKind::Directory(_)
        ));
        assert!(matches!(
            tree.children[1].kind,
            WorkspaceTreeKind::MarkdownFile(_)
        ));
        assert!(!tree.children[0].loaded, "子目录首次扫描时保持未加载");
        // 未扫描的子目录仍按目录显示（能展开才会去读子项）。
        assert!(matches!(
            tree.children[0].kind,
            WorkspaceTreeKind::Directory(_)
        ));

        let nested_path = root.join("nested");
        let nested_id = super::file_node_id(&nested_path);
        assert_eq!(
            load_workspace_directory(&mut tree, &nested_id, &nested_path, 1),
            Some(false)
        );
        assert!(tree.children[0].loaded);
        assert_eq!(tree.children[0].children[0].label, "b.md");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_scan_ignores_vcs_and_build_directories() {
        let root =
            std::env::temp_dir().join(format!("inimark-ignore-test-{}", uuid::Uuid::new_v4()));
        for dir in [".git", "node_modules", "target", "dist", ".venv"] {
            fs::create_dir_all(root.join(dir)).expect("create ignored dir");
            fs::write(root.join(dir).join("hidden.md"), "x").expect("write hidden md");
        }
        fs::create_dir_all(root.join("docs")).expect("create docs");
        fs::write(root.join("docs").join("keep.md"), "x").expect("write nested md");
        fs::write(root.join("visible.md"), "x").expect("write root md");

        let (tree, _truncated) = scan_workspace_dir(&root).expect("scan tree");
        let labels = tree
            .children
            .iter()
            .map(|node| node.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, vec!["docs", "visible.md"]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_scan_stops_at_depth_limit() {
        let root =
            std::env::temp_dir().join(format!("inimark-depth-test-{}", uuid::Uuid::new_v4()));
        let mut deep = root.clone();
        for level in 0..=WORKSPACE_SCAN_MAX_DEPTH + 2 {
            deep.push(format!("d{level}"));
        }
        fs::create_dir_all(&deep).expect("create deep dirs");
        fs::write(deep.join("too-deep.md"), "x").expect("write deep md");

        let (tree, _truncated) = scan_workspace_dir(&root).expect("scan root");
        assert_eq!(tree.children.len(), 1);
        assert!(!tree.children[0].loaded, "深层目录不应在初次扫描时遍历");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_scan_degrades_on_unreadable_child_dir() {
        let root =
            std::env::temp_dir().join(format!("inimark-degrade-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create root");
        let missing = root.join("gone");

        let (node, _) = scan_workspace_dir_at(&missing, 1, false, WORKSPACE_SCAN_MAX_ENTRIES)
            .expect("子目录不可读应降级为空节点，而不是整树失败");
        assert!(node.children.is_empty());
        assert!(matches!(node.kind, WorkspaceTreeKind::Directory(_)));
        assert!(
            scan_workspace_dir_at(&missing, 0, true, WORKSPACE_SCAN_MAX_ENTRIES).is_err(),
            "根目录不可读仍应报错给 UI"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn outline_tree_skips_headings_inside_fenced_code() {
        let outline = build_outline_tree(
            "# Root\n\n```md\n# ignored\n```\n\n## Child\n\n### Grandchild\n\n# Next",
        );

        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].label, "Root");
        assert_eq!(outline[0].children[0].label, "Child");
        assert_eq!(outline[0].children[0].children[0].label, "Grandchild");
        assert_eq!(outline[1].label, "Next");
    }

    #[test]
    fn outline_expansion_state_is_not_auto_populated_and_prunes_stale_ids() {
        let outline = build_outline_tree("# Root\n\n## Child\n\n# Next");
        let mut fresh = WorkspaceState::default();
        prune_outline_state(&mut fresh, &outline);
        assert!(fresh.expanded.is_empty());

        let mut existing = WorkspaceState::default();
        existing.expanded.insert("outline:0".to_string());
        existing.expanded.insert("outline:999".to_string());
        existing
            .expanded
            .insert("workspace-dir:C:/docs".to_string());
        existing.selected = Some(WorkspaceSelection::Outline("outline:999".to_string()));

        prune_outline_state(&mut existing, &outline);

        assert!(
            existing.expanded.contains("outline:0"),
            "expanded: {:?}",
            existing.expanded
        );
        assert!(
            existing.expanded.contains("workspace-dir:C:/docs"),
            "expanded: {:?}",
            existing.expanded
        );
        assert!(
            !existing.expanded.contains("outline:999"),
            "expanded: {:?}",
            existing.expanded
        );
        assert_eq!(existing.selected, None);
    }

    #[test]
    fn outline_tree_items_carry_expanded_flags() {
        let outline = build_outline_tree("# Root\n\n## Child\n\n# Next");
        assert_eq!(outline.len(), 2);

        let mut expanded = HashSet::new();
        expanded.insert("outline:0".to_string());

        let items = outline
            .iter()
            .map(|node| outline_tree_item(node, &expanded))
            .collect::<Vec<_>>();
        assert_eq!(items.len(), 2);
        // 有子节点的标题按文件夹处理（含箭头），展开态来自工作区集合。
        assert!(items[0].is_folder());
        assert!(items[0].is_expanded());
        assert_eq!(items[0].children.len(), 1);
        // 叶子标题无箭头、未展开。
        assert!(!items[1].is_folder());
        assert!(!items[1].is_expanded());
        assert_eq!(items[0].children[0].label, "Child");
    }

    #[test]
    fn find_outline_line_resolves_nested_heading_ids() {
        let outline = build_outline_tree("# Root\n\n## Child\n\n# Next");
        assert_eq!(find_outline_line(&outline, "outline:0"), Some(0));
        assert_eq!(find_outline_line(&outline, "outline:2"), Some(2));
        assert_eq!(find_outline_line(&outline, "outline:4"), Some(4));
        assert_eq!(find_outline_line(&outline, "outline:999"), None);
    }

    #[test]
    fn workspace_panel_width_uses_ratio_with_bounds() {
        assert_eq!(workspace_panel_width_for_viewport(1000.0), 240.0);
        assert_eq!(workspace_panel_width_for_viewport(2000.0), 300.0);
        assert_eq!(workspace_panel_width_for_viewport(4000.0), 360.0);
    }

    /// 双面板同屏：宽窗口拖宽侧栏后不能再按原宽渲染，否则正文会被挤成零宽。
    #[test]
    fn side_panel_width_shrinks_when_both_panels_are_open() {
        // 1280 宽、左侧拖到 560：单块上限 = (1280 - 360 - 8) / 2 = 456。
        assert_eq!(clamp_side_panel_width_with_both(1280.0, 560.0), 456.0);
        // 窗口够宽时保持用户拖出来的宽度。
        assert_eq!(clamp_side_panel_width_with_both(2000.0, 300.0), 300.0);
        // 极窄窗口不让面板归零，保底 140。
        assert_eq!(
            clamp_side_panel_width_with_both(320.0, 240.0),
            SIDE_PANEL_MIN_WIDTH_WITH_BOTH
        );
    }

    #[test]
    fn workspace_panel_resize_width_clamps_to_manual_range() {
        assert_eq!(
            clamp_workspace_panel_resize_width(10.0),
            WORKSPACE_PANEL_RESIZE_MIN_WIDTH
        );
        assert_eq!(
            clamp_workspace_panel_resize_width(10000.0),
            WORKSPACE_PANEL_RESIZE_MAX_WIDTH
        );
        assert_eq!(clamp_workspace_panel_resize_width(300.0), 300.0);
    }

    #[test]
    fn workspace_panel_resize_drag_delta_applies_from_start() {
        // 拖拽增量 = 起始宽度 + 指针位移，再夹取到手动范围。
        let start_width = 280.0;
        let start_x = 280.0;
        let dragged = clamp_workspace_panel_resize_width(start_width + (340.0 - start_x));
        assert_eq!(dragged, 340.0);
        let dragged_left = clamp_workspace_panel_resize_width(start_width + (100.0 - start_x));
        assert_eq!(dragged_left, WORKSPACE_PANEL_RESIZE_MIN_WIDTH);
    }

    /// 文件树同级排序：目录优先 + 名称升降序。
    #[test]
    fn sort_file_tree_children_dirs_first_by_name() {
        let mut children = vec![
            WorkspaceTreeNode {
                id: "file:/docs/b.md".into(),
                label: "b.md".into(),
                kind: WorkspaceTreeKind::MarkdownFile(PathBuf::from("/docs/b.md")),
                children: Vec::new(),
                loaded: true,
                mtime_ms: Some(20),
                birthtime_ms: Some(2),
            },
            WorkspaceTreeNode {
                id: "file:/docs/z".into(),
                label: "z".into(),
                kind: WorkspaceTreeKind::Directory(PathBuf::from("/docs/z")),
                children: Vec::new(),
                loaded: true,
                mtime_ms: Some(5),
                birthtime_ms: Some(5),
            },
            WorkspaceTreeNode {
                id: "file:/docs/a.md".into(),
                label: "a.md".into(),
                kind: WorkspaceTreeKind::MarkdownFile(PathBuf::from("/docs/a.md")),
                children: Vec::new(),
                loaded: true,
                mtime_ms: Some(10),
                birthtime_ms: Some(1),
            },
        ];
        sort_file_tree_children(&mut children, FilesSortMode::NameAsc);
        assert_eq!(children[0].label, "z");
        assert_eq!(children[1].label, "a.md");
        assert_eq!(children[2].label, "b.md");

        sort_file_tree_children(&mut children, FilesSortMode::NameDesc);
        assert_eq!(children[0].label, "z");
        assert_eq!(children[1].label, "b.md");
        assert_eq!(children[2].label, "a.md");

        sort_file_tree_children(&mut children, FilesSortMode::MtimeDesc);
        assert_eq!(children[0].label, "z");
        assert_eq!(children[1].label, "b.md");
        assert_eq!(children[2].label, "a.md");
    }

    /// 摊平只走展开的目录，折叠后子项不再出现。
    #[test]
    fn flatten_file_tree_follows_expanded_state() {
        let root = WorkspaceTreeNode {
            id: "file:/docs".to_string(),
            label: "docs".to_string(),
            kind: WorkspaceTreeKind::Directory(PathBuf::from("/docs")),
            children: vec![
                WorkspaceTreeNode {
                    id: "file:/docs/empty".to_string(),
                    label: "empty".to_string(),
                    kind: WorkspaceTreeKind::Directory(PathBuf::from("/docs/empty")),
                    children: Vec::new(),
                    loaded: true,
                    mtime_ms: None,
                    birthtime_ms: None,
                },
                WorkspaceTreeNode {
                    id: "file:/docs/a.md".to_string(),
                    label: "a.md".to_string(),
                    kind: WorkspaceTreeKind::MarkdownFile(PathBuf::from("/docs/a.md")),
                    children: Vec::new(),
                    loaded: true,
                    mtime_ms: None,
                    birthtime_ms: None,
                },
            ],
            loaded: true,
            mtime_ms: None,
            birthtime_ms: None,
        };

        let mut collapsed = Vec::new();
        flatten_file_tree(&root, &HashSet::new(), 0, &mut collapsed);
        assert_eq!(collapsed.len(), 1, "未展开时只看得到根");
        assert!(!collapsed[0].expanded);

        let mut expanded_ids = HashSet::new();
        expanded_ids.insert("file:/docs".to_string());
        let mut expanded = Vec::new();
        flatten_file_tree(&root, &expanded_ids, 0, &mut expanded);
        assert_eq!(expanded.len(), 3);
        assert!(expanded[0].expanded);
        assert_eq!(expanded[1].depth, 1);
        assert_eq!(expanded[1].node.label, "empty");
        assert!(matches!(
            expanded[2].node.kind,
            WorkspaceTreeKind::MarkdownFile(_)
        ));
    }

    #[test]
    fn outline_sync_rebuilds_only_on_content_change() {
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            I18nManager::init_with_language_id(cx, "en-US");
            rgpui::theme::init(cx);
            crate::components::init(cx);
        });
        let editor = cx.new(|cx| Editor::from_markdown(cx, "# Root\n\ntext".to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            editor.sync_workspace_outline(cx);
            assert_eq!(editor.workspace.outline_tree.len(), 1);

            // 手动清空大纲树：内容未变时跳过重建，则应保持为空。
            editor.workspace.outline_tree.clear();
            editor.sync_workspace_outline(cx);
            assert!(
                editor.workspace.outline_tree.is_empty(),
                "内容未变应跳过大纲重建"
            );

            let first = editor.document.visible_blocks()[0].entity.clone();
            first.update(cx, |block, _cx| {
                block
                    .record
                    .set_title(InlineTextTree::plain("Root changed"));
            });
            editor.sync_workspace_outline(cx);
            assert_eq!(editor.workspace.outline_tree.len(), 1, "内容变更应重建大纲");
            assert_eq!(editor.workspace.outline_tree[0].label, "Root changed");
        });
        cx.quit();
    }

    #[test]
    fn workspace_scan_reports_truncation_when_exceeding_max_entries() {
        let root =
            std::env::temp_dir().join(format!("inimark-truncate-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create root");
        for i in 0..3 {
            fs::write(root.join(format!("f{i}.md")), "x").expect("write md");
        }

        // 上限 2、实际 3 个文件：截断，且 children 恰好保留 2 项。
        let (tree, truncated) = scan_workspace_dir_at(&root, 0, true, 2).expect("scan tree");
        assert!(truncated, "超出上限应标记截断");
        assert_eq!(tree.children.len(), 2, "截断后条目数应等于上限");

        // 未超上限不截断。
        let (tree, truncated) = scan_workspace_dir_at(&root, 0, true, 8).expect("scan tree");
        assert!(!truncated, "未超上限不应截断");
        assert_eq!(tree.children.len(), 3);

        // 子目录不在根扫描时遍历，其截断状态留到展开时再报告。
        let nested_root = root.join("nested-root");
        let nested = nested_root.join("nested");
        fs::create_dir_all(&nested).expect("create nested");
        for i in 0..3 {
            fs::write(nested.join(format!("n{i}.md")), "x").expect("write nested md");
        }
        let (tree, truncated) = scan_workspace_dir_at(&nested_root, 0, true, 2).expect("scan tree");
        assert!(!truncated, "未展开的子目录不应参与根目录截断统计");
        assert_eq!(tree.children.len(), 1);
        let (nested_tree, truncated) =
            scan_workspace_dir_at(&nested, 1, false, 2).expect("scan nested tree");
        assert!(truncated, "展开后应报告子目录截断");
        assert_eq!(nested_tree.children.len(), 2);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn switching_document_in_same_dir_reuses_file_tree() {
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            I18nManager::init_with_language_id(cx, "en-US");
            rgpui::theme::init(cx);
            crate::components::init(cx);
        });
        let root =
            std::env::temp_dir().join(format!("inimark-switch-tree-{}", uuid::Uuid::new_v4()));
        let nested = root.join("nested");
        fs::create_dir_all(&nested).expect("create dirs");
        let a = root.join("a.md");
        let b = root.join("b.md");
        let c = nested.join("c.md");
        fs::write(&a, "a").expect("write a");
        fs::write(&b, "b").expect("write b");
        fs::write(&c, "c").expect("write c");

        let editor = cx.new(|cx| Editor::from_markdown(cx, "x".to_string(), Some(a.clone())));
        editor.update(&mut cx, |editor, cx| {
            editor.workspace.is_open = true;
            editor.sync_workspace_after_document_path_change(cx);
            let initial_labels = editor
                .workspace
                .file_tree
                .as_ref()
                .map(|tree| {
                    tree.children
                        .iter()
                        .map(|child| child.label.clone())
                        .collect::<Vec<_>>()
                })
                .expect("文件树");
            assert_eq!(editor.workspace.root.as_deref(), Some(root.as_path()));

            // 同目录切换：根目录未变，应走快速路径复用文件树（不重新扫描）。
            editor.file_path = Some(b.clone());
            editor.sync_workspace_after_document_path_change(cx);
            assert_eq!(editor.workspace.root.as_deref(), Some(root.as_path()));
            assert_eq!(
                editor
                    .workspace
                    .file_tree
                    .as_ref()
                    .map(|tree| tree.children.len())
                    .unwrap_or(0),
                initial_labels.len(),
                "同目录切换文档不应重建文件树"
            );
            assert_eq!(
                editor.workspace.selected,
                Some(WorkspaceSelection::File(b.clone()))
            );

            // 工作区内切换到子目录文件：保留原根目录与文件树，避免面板缩进子目录。
            editor.file_path = Some(c.clone());
            editor.sync_workspace_after_document_path_change(cx);
            assert_eq!(editor.workspace.root.as_deref(), Some(root.as_path()));
            assert_eq!(
                editor.workspace.root.as_deref(),
                Some(root.as_path()),
                "工作区内切换子目录文档应复用文件树"
            );
            assert_eq!(
                editor.workspace.selected,
                Some(WorkspaceSelection::File(c.clone()))
            );

            // 打开工作区之外的文件时，再以新文件所在目录作为根目录。
            let outside_root = root.with_file_name(format!(
                "inimark-switch-tree-outside-{}",
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&outside_root).expect("create outside dir");
            let outside = outside_root.join("outside.md");
            fs::write(&outside, "outside").expect("write outside");
            editor.file_path = Some(outside.clone());
            editor.sync_workspace_after_document_path_change(cx);
            assert_eq!(
                editor.workspace.root.as_deref(),
                Some(outside_root.as_path())
            );
            assert_eq!(
                editor.workspace.root.as_deref(),
                Some(outside_root.as_path()),
                "切换到工作区外的文档应重建文件树"
            );
            let _ = fs::remove_dir_all(outside_root);
        });
        let _ = fs::remove_dir_all(&root);
        cx.quit();
    }

    #[test]
    fn pinned_vault_root_survives_opening_outside_file() {
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            I18nManager::init_with_language_id(cx, "en-US");
            rgpui::theme::init(cx);
            crate::components::init(cx);
        });

        let root =
            std::env::temp_dir().join(format!("inimark-pinned-vault-{}", uuid::Uuid::new_v4()));
        let outside_root = root.with_file_name(format!(
            "inimark-pinned-vault-outside-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).expect("vault root");
        fs::create_dir_all(&outside_root).expect("outside root");
        let inside = root.join("inside.md");
        let outside = outside_root.join("outside.md");
        fs::write(&inside, "in").expect("write inside");
        fs::write(&outside, "out").expect("write outside");

        let editor = cx.new(|cx| Editor::from_markdown(cx, "x".to_string(), Some(inside.clone())));
        editor.update(&mut cx, |editor, cx| {
            // 无 Window：直接钉住根并同步，验证启发式不会冲掉显式库根。
            editor.workspace.vault_root_pinned = true;
            editor.workspace.root = Some(root.clone());
            editor.workspace.is_open = true;
            editor.sync_workspace_after_document_path_change(cx);
            assert_eq!(editor.workspace.root.as_deref(), Some(root.as_path()));

            editor.file_path = Some(outside.clone());
            editor.sync_workspace_after_document_path_change(cx);
            assert_eq!(
                editor.workspace.root.as_deref(),
                Some(root.as_path()),
                "钉住的库根不应被库外文件父目录冲掉"
            );
            assert!(editor.workspace.vault_root_pinned);
        });

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside_root);
        cx.quit();
    }

    #[test]
    fn workspace_search_highlights_match_and_respects_options() {
        let root = std::env::temp_dir().join(format!("inimark-search-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create search root");
        fs::write(root.join("a.md"), "# Alpha\n\nkeep ALPHA and alpha123\n")
            .expect("write markdown");

        let mut hits = Vec::new();
        let outcome = search_workspace(&root, "alpha", WorkspaceSearchOptions::default(), |hit| {
            hits.push(hit)
        })
        .expect("search workspace");
        assert!(!outcome.truncated);
        assert_eq!(hits.len(), 2, "每行只记一次命中");
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].preview, "# Alpha");
        assert_eq!(hits[0].match_start, 2);
        assert_eq!(hits[0].match_len, 5);

        let mut case_hits = Vec::new();
        search_workspace(
            &root,
            "alpha",
            WorkspaceSearchOptions {
                match_case: true,
                whole_word: false,
            },
            |hit| case_hits.push(hit),
        )
        .expect("case-sensitive search");
        assert_eq!(case_hits.len(), 1, "区分大小写时只剩 alpha123");

        let mut word_hits = Vec::new();
        search_workspace(
            &root,
            "alpha",
            WorkspaceSearchOptions {
                match_case: true,
                whole_word: true,
            },
            |hit| word_hits.push(hit),
        )
        .expect("whole-word search");
        assert!(word_hits.is_empty(), "alpha123 不应算作全词命中");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_search_reports_truncation() {
        let root =
            std::env::temp_dir().join(format!("inimark-search-trunc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create search root");
        let text = "alpha\n".repeat(WORKSPACE_SEARCH_MAX_HITS + 1);
        fs::write(root.join("many.md"), text).expect("write markdown");

        let mut count = 0usize;
        let outcome = search_workspace(&root, "alpha", WorkspaceSearchOptions::default(), |_| {
            count += 1
        })
        .expect("search workspace");
        assert!(outcome.truncated);
        assert_eq!(count, WORKSPACE_SEARCH_MAX_HITS);
        let _ = fs::remove_dir_all(&root);
    }

    /// 命中定位优先取目标行，行号漂移时退化到最近的匹配，绝不越界。
    #[test]
    fn locate_source_match_prefers_target_line() {
        let source = "alpha\n\nbeta alpha\n\nwrapped\ngamma alpha tail\n";
        let range = locate_source_match(source, "alpha", 3, false, false).expect("找到匹配");
        assert_eq!(&source[range.clone()], "alpha");
        assert!(
            range.start > source.find('\n').expect("首行换行"),
            "应落在第 3 行而不是第 1 行"
        );

        // 行号远超实际行数：取最近的匹配（末行），不 panic。
        let last = locate_source_match(source, "alpha", 999, false, false).expect("末尾匹配");
        assert_eq!(&source[last.clone()], "alpha");
        assert!(last.start > range.start);

        assert!(locate_source_match(source, "missing", 1, false, false).is_none());
        assert!(locate_source_match(source, "", 1, false, false).is_none());
    }

    #[test]
    fn unique_child_name_adds_numeric_suffix_case_insensitively() {
        let mut existing = HashSet::new();
        existing.insert("untitled.md".to_string());
        existing.insert("untitled 1.md".to_string());
        assert_eq!(
            unique_child_name(&existing, "Untitled", ".md"),
            "Untitled 2.md"
        );
        assert_eq!(
            unique_child_name(&HashSet::new(), "新建文件夹", ""),
            "新建文件夹"
        );
    }

    #[test]
    fn create_target_directory_follows_web_selection_rules() {
        let root = PathBuf::from("/vault");
        let folder = PathBuf::from("/vault/docs");
        let file = PathBuf::from("/vault/docs/a.md");
        assert_eq!(
            create_target_directory(Some(&WorkspaceSelection::Directory(folder.clone())), &root),
            folder
        );
        assert_eq!(
            create_target_directory(Some(&WorkspaceSelection::File(file)), &root),
            PathBuf::from("/vault/docs")
        );
        assert_eq!(create_target_directory(None, &root), root);
    }

    #[test]
    fn normalize_note_rename_keeps_or_restores_md_extension() {
        assert_eq!(normalize_note_rename("hello", "未命名.md"), "hello.md");
        assert_eq!(normalize_note_rename("hello.md", "未命名.md"), "hello.md");
    }

    #[test]
    fn path_inside_root_rejects_escape() {
        let root =
            std::env::temp_dir().join(format!("inimark-root-bound-{}", uuid::Uuid::new_v4()));
        let outside = root.with_file_name(format!("inimark-root-outside-{}", uuid::Uuid::new_v4()));
        let child = root.join("nested");
        fs::create_dir_all(&child).unwrap();
        fs::create_dir_all(&outside).unwrap();
        assert!(is_path_inside_root(&root, &root));
        assert!(is_path_inside_root(&child, &root));
        assert!(is_path_inside_root(&child.join("new.md"), &root));
        assert!(!is_path_inside_root(&outside, &root));
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }
}
