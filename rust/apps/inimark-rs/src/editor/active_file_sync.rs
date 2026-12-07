//! 当前打开文件的外部变更检测（对齐 Web `active-file-sync.ts`）。
//!
//! 只盯活动文件，不扫整库。watch 事件与窗口获焦共用 `check_now`；
//! 自身写盘后短时忽略，避免把原子写当成外部修改。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rgpui::{AsyncApp, ClickEvent, Context, Task, WeakEntity, Window};

use super::disk_revision::{
    DiskProbeResult, DiskRevision, build_disk_revision, classify_disk_probe,
};
use super::Editor;
use crate::config::{auto_save_delay_ms, auto_save_enabled};

const OWN_WRITE_GUARD: Duration = Duration::from_millis(1_200);
const WATCH_DEBOUNCE: Duration = Duration::from_millis(350);
const WATCH_POLL: Duration = Duration::from_millis(200);

/// 活动文件磁盘事件（交给 Editor 做静默重载 / 横幅）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ActiveFileDiskEvent {
    Modified {
        text: String,
        revision: DiskRevision,
    },
    Deleted,
    SameContent {
        revision: DiskRevision,
    },
}

/// 编辑区顶部的磁盘冲突横幅。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(super) enum DiskBanner {
    #[default]
    None,
    Modified {
        revision: DiskRevision,
        /// 探测时读到的正文；重载时若磁盘再变则优先读最新，否则回退。
        text: String,
    },
    Deleted,
}

impl DiskBanner {
    pub(super) fn is_pending(&self) -> bool {
        !matches!(self, Self::None)
    }
}

/// 绑定在 Editor 上的活动文件同步状态。
pub(super) struct ActiveFileSync {
    path: Option<PathBuf>,
    baseline: Option<DiskRevision>,
    dismissed_fingerprint: Option<u32>,
    pending_conflict: bool,
    ignore_until: Option<Instant>,
    generation: u64,
    /// 保持 watcher 存活；丢弃即停止监听。
    _watcher: Option<RecommendedWatcher>,
    watch_task: Option<Task<()>>,
    debounce_task: Option<Task<()>>,
}

impl Default for ActiveFileSync {
    fn default() -> Self {
        Self {
            path: None,
            baseline: None,
            dismissed_fingerprint: None,
            pending_conflict: false,
            ignore_until: None,
            generation: 0,
            _watcher: None,
            watch_task: None,
            debounce_task: None,
        }
    }
}

impl ActiveFileSync {
    pub(super) fn has_pending_conflict(&self) -> bool {
        self.pending_conflict
    }

    pub(super) fn clear_dismissal(&mut self) {
        self.dismissed_fingerprint = None;
    }

    pub(super) fn dismiss_revision(&mut self, revision: &DiskRevision) {
        self.dismissed_fingerprint = Some(revision.fingerprint);
        self.pending_conflict = false;
    }

    /// 自身写盘后抑制短暂窗口内的 watch/获焦误报。
    pub(super) fn mark_own_write(&mut self) {
        self.ignore_until = Some(Instant::now() + OWN_WRITE_GUARD);
        self.pending_conflict = false;
    }

    pub(super) fn unbind(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.debounce_task = None;
        self.watch_task = None;
        self._watcher = None;
        self.path = None;
        self.baseline = None;
        self.dismissed_fingerprint = None;
        self.pending_conflict = false;
        self.ignore_until = None;
    }

    /// 绑定（或重绑）当前打开路径，并以给定正文建立基线。
    pub(super) fn bind(
        &mut self,
        path: PathBuf,
        text: &str,
        editor: WeakEntity<Editor>,
        cx: &mut Context<Editor>,
    ) {
        self.unbind();
        let generation = self.generation;
        self.path = Some(path.clone());
        self.baseline = Some(capture_baseline(&path, text));
        self.start_watch(path, generation, editor, cx);
    }

    /// 成功保存或静默重载后刷新基线。
    pub(super) fn record_baseline(&mut self, text: &str) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        self.baseline = Some(capture_baseline(path, text));
        self.pending_conflict = false;
    }

    /// 同步探测磁盘相对基线的状态（保存前 / 获焦 / watch）。
    pub(super) fn probe(&self, respect_dismissal: bool) -> DiskProbeResult {
        let Some(path) = self.path.as_ref() else {
            return DiskProbeResult::Unavailable {
                message: "No active file bound.".into(),
            };
        };
        if self
            .ignore_until
            .is_some_and(|until| Instant::now() < until)
        {
            return DiskProbeResult::Unchanged;
        }

        match std::fs::metadata(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => classify_disk_probe(
                self.baseline.as_ref(),
                self.dismissed_fingerprint,
                false,
                None,
                None,
                None,
                respect_dismissal,
            ),
            Err(err) => DiskProbeResult::Unavailable {
                message: err.to_string(),
            },
            Ok(meta) => {
                let mtime_ms = system_time_to_ms(meta.modified().ok());
                let size = meta.len();
                match std::fs::read_to_string(path) {
                    Ok(text) => classify_disk_probe(
                        self.baseline.as_ref(),
                        self.dismissed_fingerprint,
                        true,
                        Some((mtime_ms, size)),
                        Some(&text),
                        None,
                        respect_dismissal,
                    ),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => classify_disk_probe(
                        self.baseline.as_ref(),
                        self.dismissed_fingerprint,
                        false,
                        None,
                        None,
                        None,
                        respect_dismissal,
                    ),
                    Err(err) => DiskProbeResult::Unavailable {
                        message: err.to_string(),
                    },
                }
            }
        }
    }

    /// watch / 获焦入口：有分歧则标记冲突并返回事件。
    pub(super) fn check_now(&mut self) -> Option<ActiveFileDiskEvent> {
        match self.probe(true) {
            DiskProbeResult::Unchanged | DiskProbeResult::Dismissed => None,
            DiskProbeResult::Unavailable { .. } => None,
            DiskProbeResult::SameContent { revision } => {
                self.baseline = Some(revision.clone());
                Some(ActiveFileDiskEvent::SameContent { revision })
            }
            DiskProbeResult::Modified { text, revision } => {
                self.pending_conflict = true;
                Some(ActiveFileDiskEvent::Modified { text, revision })
            }
            DiskProbeResult::Deleted => {
                self.pending_conflict = true;
                Some(ActiveFileDiskEvent::Deleted)
            }
        }
    }

    fn start_watch(
        &mut self,
        path: PathBuf,
        generation: u64,
        editor: WeakEntity<Editor>,
        cx: &mut Context<Editor>,
    ) {
        let (tx, rx) = mpsc::channel();
        let mut watcher = match RecommendedWatcher::new(
            move |result: Result<notify::Event, notify::Error>| {
                if let Ok(event) = result {
                    let _ = tx.send(event);
                }
            },
            notify::Config::default(),
        ) {
            Ok(watcher) => watcher,
            Err(err) => {
                eprintln!("Failed to watch active file: {err}");
                return;
            }
        };

        if let Err(err) = watcher.watch(&path, RecursiveMode::NonRecursive) {
            eprintln!("Failed to watch {}: {err}", path.display());
            return;
        }

        self._watcher = Some(watcher);
        let rx = Arc::new(Mutex::new(rx));
        let weak = editor;
        self.watch_task = Some(cx.spawn(async move |_: WeakEntity<Editor>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(WATCH_POLL).await;
                let alive = weak
                    .update(cx, |this, _| this.active_file_sync.generation == generation)
                    .unwrap_or(false);
                if !alive {
                    break;
                }

                let interesting = drain_interesting_events(&rx);
                if !interesting {
                    continue;
                }
                let Ok(()) = weak.update(cx, |this, cx| {
                    if this.active_file_sync.generation != generation {
                        return;
                    }
                    this.schedule_active_file_check(cx);
                }) else {
                    break;
                };
            }
        }));
    }
}

fn drain_interesting_events(rx: &Arc<Mutex<Receiver<notify::Event>>>) -> bool {
    let Ok(rx) = rx.lock() else {
        return false;
    };
    let mut interesting = false;
    while let Ok(event) = rx.try_recv() {
        if is_interesting_event(&event.kind) {
            interesting = true;
        }
    }
    interesting
}

fn capture_baseline(path: &Path, text: &str) -> DiskRevision {
    match std::fs::metadata(path) {
        Ok(meta) => build_disk_revision(
            text,
            system_time_to_ms(meta.modified().ok()),
            meta.len(),
        ),
        Err(_) => build_disk_revision(text, system_time_to_ms(None), text.len() as u64),
    }
}

fn system_time_to_ms(time: Option<SystemTime>) -> u64 {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        })
}

fn is_interesting_event(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Create(_) | EventKind::Any
    )
}

/// 静默自动保存前：探针是否拦写（纯决策，便于单测）。
pub(super) fn quiet_autosave_blocked(probe: &DiskProbeResult) -> bool {
    matches!(
        probe,
        DiskProbeResult::Modified { .. } | DiskProbeResult::Deleted
    )
}

impl Editor {
    /// 延迟合并 watch 回调，避免连写抖动。
    pub(super) fn schedule_active_file_check(&mut self, cx: &mut Context<Self>) {
        let generation = self.active_file_sync.generation;
        self.active_file_sync.debounce_task = Some(cx.spawn({
            let delay = WATCH_DEBOUNCE;
            async move |this: WeakEntity<Self>, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |editor, cx| {
                    if editor.active_file_sync.generation != generation {
                        return;
                    }
                    editor.handle_active_file_check(cx);
                });
            }
        }));
    }

    pub(super) fn handle_active_file_check(&mut self, cx: &mut Context<Self>) {
        let Some(event) = self.active_file_sync.check_now() else {
            return;
        };
        self.on_active_file_disk_event(event, cx);
    }

    /// 处理活动文件磁盘事件：未脏静默重载，脏则出横幅。
    pub(super) fn on_active_file_disk_event(
        &mut self,
        event: ActiveFileDiskEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ActiveFileDiskEvent::SameContent { .. } => {
                // 基线已在 check_now 更新，无需 UI。
            }
            ActiveFileDiskEvent::Deleted => {
                self.show_deleted_disk_banner(cx);
            }
            ActiveFileDiskEvent::Modified { text, revision } => {
                if !self.document_dirty {
                    self.reload_active_document_from_text(text, cx);
                } else {
                    self.show_modified_disk_banner(text, revision, cx);
                }
            }
        }
    }

    /// 文档路径就绪后绑定 watch；无路径则解绑。并清掉横幅。
    pub(super) fn sync_active_file_binding(&mut self, cx: &mut Context<Self>) {
        self.clear_disk_banner();
        self.auto_save_task = None;
        self.pending_auto_save = false;
        if let Some(path) = self.file_path.clone() {
            let text = self.last_stable_source_text.to_string();
            let weak = cx.entity().downgrade();
            self.active_file_sync.bind(path, &text, weak, cx);
        } else {
            self.active_file_sync.unbind();
        }
    }

    /// 写盘成功后抑制自身 watch，并刷新基线（路径已在 `apply_successful_save` 写入）。
    pub(super) fn note_own_disk_write(&mut self, markdown: &str, cx: &mut Context<Self>) {
        self.clear_disk_banner();
        let Some(path) = self.file_path.clone() else {
            self.active_file_sync.unbind();
            return;
        };
        // 另存为新路径时需重绑 watcher。
        let needs_rebind = self
            .active_file_sync
            .path
            .as_ref()
            .is_none_or(|bound| bound != &path);
        if needs_rebind {
            let weak = cx.entity().downgrade();
            self.active_file_sync.bind(path, markdown, weak, cx);
        }
        self.active_file_sync.mark_own_write();
        self.active_file_sync.record_baseline(markdown);
        self.active_file_sync.clear_dismissal();
    }

    /// 清除磁盘横幅（成功绑定 / 重载 / 另存 / 关闭后）。
    pub(super) fn clear_disk_banner(&mut self) {
        self.disk_banner = DiskBanner::None;
    }

    fn show_modified_disk_banner(
        &mut self,
        text: String,
        revision: DiskRevision,
        cx: &mut Context<Self>,
    ) {
        self.auto_save_task = None;
        self.pending_auto_save = false;
        self.disk_banner = DiskBanner::Modified { revision, text };
        cx.notify();
    }

    fn show_deleted_disk_banner(&mut self, cx: &mut Context<Self>) {
        self.auto_save_task = None;
        self.pending_auto_save = false;
        self.disk_banner = DiskBanner::Deleted;
        cx.notify();
    }

    /// 用给定正文替换当前活动文档（保留路径），并重新绑定基线。
    pub(super) fn reload_active_document_from_text(&mut self, text: String, cx: &mut Context<Self>) {
        let path = self.file_path.clone();
        self.replace_document_from_markdown(text, path, cx);
    }

    /// 文档变脏时调度自动保存（每次调用都重置延迟，对齐 Web）。
    pub(super) fn schedule_auto_save(&mut self, cx: &mut Context<Self>) {
        self.auto_save_task = None;
        if !auto_save_enabled() {
            return;
        }
        if self.file_path.is_none() {
            return;
        }
        if self.disk_banner.is_pending() || self.active_file_sync.has_pending_conflict() {
            return;
        }
        let delay = Duration::from_millis(auto_save_delay_ms());
        self.auto_save_task = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |editor, cx| {
                editor.pending_auto_save = true;
                cx.notify();
            });
        }));
    }

    /// 渲染阶段消费挂起的静默自动保存（需要 Window）。
    pub(super) fn sync_pending_auto_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pending_auto_save {
            return;
        }
        self.pending_auto_save = false;
        let _ = self.auto_save_now(window, cx);
    }

    /// 静默自动保存：磁盘已变则拦写并出横幅；否则原子写回。
    pub(super) fn auto_save_now(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !auto_save_enabled() {
            return false;
        }
        if !self.document_dirty || self.document_loading {
            return false;
        }
        let Some(path) = self.file_path.clone() else {
            return false;
        };
        if self.disk_banner.is_pending() || self.active_file_sync.has_pending_conflict() {
            return false;
        }

        let probe = self.active_file_sync.probe(false);
        if quiet_autosave_blocked(&probe) {
            match probe {
                DiskProbeResult::Modified { text, revision } => {
                    self.show_modified_disk_banner(text, revision, cx);
                }
                DiskProbeResult::Deleted => {
                    self.show_deleted_disk_banner(cx);
                }
                _ => {}
            }
            return false;
        }
        if matches!(probe, DiskProbeResult::Unavailable { .. }) {
            return false;
        }

        self.save_to_existing_path_quiet(&path, window, cx)
    }

    /// 自动保存用的静默写盘：失败不弹错误框。
    pub(super) fn save_to_existing_path_quiet(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let markdown = self.serialized_document_text(cx);
        match crate::atomic_file::write_text(path, &markdown) {
            Ok(_) => {
                self.apply_successful_save(path.to_path_buf(), cx);
                // 写盘期间若又发生编辑，保留脏标记。
                if self.serialized_document_text(cx) != markdown {
                    self.document_dirty = true;
                    self.pending_window_edited = true;
                } else {
                    window.set_window_edited(false);
                }
                self.refresh_knowledge_after_write(cx);
                true
            }
            Err(_) => false,
        }
    }

    /// 横幅「重新加载」：读最新磁盘正文并替换。
    pub(super) fn on_disk_banner_reload(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let DiskBanner::Modified { text, .. } = std::mem::take(&mut self.disk_banner) else {
            self.disk_banner = DiskBanner::None;
            return;
        };
        let latest = self
            .file_path
            .as_ref()
            .and_then(|path| super::read_markdown_file(path).ok())
            .unwrap_or(text);
        self.reload_active_document_from_text(latest, cx);
    }

    /// 横幅「保留本地」：忽略该次磁盘指纹。
    pub(super) fn on_disk_banner_keep(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let DiskBanner::Modified { revision, .. } = &self.disk_banner {
            self.active_file_sync.dismiss_revision(revision);
        }
        self.clear_disk_banner();
        cx.notify();
    }

    /// 横幅「关闭」：解绑并回到未命名空白文档。
    pub(super) fn on_disk_banner_close(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_disk_banner();
        self.replace_document_from_markdown(String::new(), None, cx);
    }

    /// 横幅「另存为」。
    pub(super) fn on_disk_banner_save_as(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_document_as(window, cx);
    }

    /// 安装窗口获焦时的活动文件复核（只装一次，Subscription 挂在 Editor 上保活）。
    pub(super) fn install_window_activation_sync(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.window_activation_subscription.is_some() {
            return;
        }
        self.window_activation_subscription =
            Some(cx.observe_window_activation(window, |editor, window, cx| {
                if window.is_window_active() {
                    editor.handle_active_file_check(cx);
                }
            }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::disk_revision::build_disk_revision;

    #[test]
    fn quiet_autosave_blocks_modified_and_deleted() {
        let baseline = build_disk_revision("old", 1, 3);
        let modified = DiskProbeResult::Modified {
            text: "new".into(),
            revision: build_disk_revision("new", 2, 3),
        };
        assert!(quiet_autosave_blocked(&modified));
        assert!(quiet_autosave_blocked(&DiskProbeResult::Deleted));
        assert!(!quiet_autosave_blocked(&DiskProbeResult::Unchanged));
        assert!(!quiet_autosave_blocked(&DiskProbeResult::Dismissed));
        assert!(!quiet_autosave_blocked(&DiskProbeResult::SameContent {
            revision: baseline,
        }));
    }
}
