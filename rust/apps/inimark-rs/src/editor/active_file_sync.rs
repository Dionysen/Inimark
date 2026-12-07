//! 当前打开文件的外部变更检测（对齐 Web `active-file-sync.ts`）。
//!
//! 只盯活动文件，不扫整库。watch 事件与窗口获焦共用 `check_now`；
//! 自身写盘后短时忽略，避免把原子写当成外部修改。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rgpui::{AsyncApp, Context, Task, WeakEntity};

use super::disk_revision::{
    DiskProbeResult, DiskRevision, build_disk_revision, classify_disk_probe,
};
use super::Editor;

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

    pub(super) fn on_active_file_disk_event(
        &mut self,
        event: ActiveFileDiskEvent,
        cx: &mut Context<Self>,
    ) {
        // 横幅 / 静默重载由后续步骤接到 UI。
        let _ = (event, cx);
    }
}
