//! 侧栏底部多库坞：切换 / 添加 / 关闭 / 移除，以及脏文档拦截。

use std::path::{Path, PathBuf};

use rgpui::menu::PopupMenuItem;
use rgpui::*;

use super::{Editor, PendingLibraryAction};
use crate::components::OpenFolder;
use crate::config::library_id_from_path;
use crate::i18n::I18nSnapshot;

impl Editor {
    /// 当前钉住库的显示名（无库时返回 `None`）。
    fn current_library_label(&self) -> Option<String> {
        let root = self.workspace.root.as_ref()?;
        if !self.workspace.vault_root_pinned {
            return None;
        }
        let id = library_id_from_path(root);
        if let Ok(Some(rec)) = crate::config::find_library(&id) {
            return Some(rec.root_name);
        }
        root.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
    }

    /// 渲染侧栏底部库坞（库名下拉 + 齿轮）。
    pub(super) fn render_library_dock(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current_label = self
            .current_library_label()
            .unwrap_or_else(|| i18n.t("workspace_no_library", &[]));
        let current_id = self
            .workspace
            .root
            .as_ref()
            .filter(|_| self.workspace.vault_root_pinned)
            .map(|root| library_id_from_path(root));
        let libraries = crate::config::list_libraries().unwrap_or_default();
        let editor = cx.entity();
        let add_label = SharedString::from(i18n.t("workspace_library_add", &[]));
        let close_label = SharedString::from(i18n.t("workspace_library_close", &[]));
        let remove_label = SharedString::from(i18n.t("workspace_library_remove", &[]));
        let none_saved = SharedString::from(i18n.t("workspace_library_none_saved", &[]));
        let libraries_aria = i18n.t("workspace_libraries", &[]);
        let settings_label = i18n.t("workspace_sidebar_settings", &[]);
        let has_current = current_id.is_some();

        let library_button = Button::new("workspace-library-dock")
            .label(current_label)
            .icon(IconName::ChevronUp)
            .ghost()
            .compact()
            .tooltip(libraries_aria.clone())
            .aria_label(libraries_aria)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                let mut menu = menu;
                if libraries.is_empty() {
                    menu = menu.item(PopupMenuItem::new(none_saved.clone()).disabled(true));
                } else {
                    for lib in libraries.clone() {
                        let editor = editor.clone();
                        let id = lib.id.clone();
                        let checked = current_id.as_deref() == Some(id.as_str());
                        menu = menu.item(
                            PopupMenuItem::new(SharedString::from(lib.root_name))
                                .checked(checked)
                                .on_click(move |_, window, cx| {
                                    editor.update(cx, |this, cx| {
                                        this.switch_library(&id, window, cx);
                                    });
                                }),
                        );
                    }
                }
                menu = menu.separator();
                {
                    let editor = editor.clone();
                    menu = menu.item(PopupMenuItem::new(add_label.clone()).on_click(
                        move |_, _window, cx| {
                            let _ = editor;
                            crate::app_menu::dispatch_menu_action(&OpenFolder, cx);
                        },
                    ));
                }
                if has_current {
                    let editor_close = editor.clone();
                    menu = menu.item(PopupMenuItem::new(close_label.clone()).on_click(
                        move |_, window, cx| {
                            editor_close.update(cx, |this, cx| {
                                this.close_library(window, cx);
                            });
                        },
                    ));
                    if let Some(id) = current_id.clone() {
                        let editor_remove = editor.clone();
                        menu = menu.item(PopupMenuItem::new(remove_label.clone()).on_click(
                            move |_, window, cx| {
                                editor_remove.update(cx, |this, cx| {
                                    this.remove_library_from_list(&id, window, cx);
                                });
                            },
                        ));
                    }
                }
                menu
            });

        let settings = Button::new("workspace-library-settings")
            .icon(IconName::Settings)
            .ghost()
            .compact()
            .tooltip(settings_label.clone())
            .aria_label(settings_label)
            .on_click(|_, _, cx| {
                crate::config::open_preferences_window(cx);
            });

        div()
            .id("workspace-library-dock")
            .w_full()
            .flex_shrink_0()
            .px(px(8.0))
            .pb(px(8.0))
            .pt(px(4.0))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(library_button),
                    )
                    .child(settings),
            )
            .into_any_element()
    }

    /// 切换到已保存的库；脏文档先走未保存提示。
    pub(crate) fn switch_library(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .workspace
            .root
            .as_ref()
            .filter(|_| self.workspace.vault_root_pinned)
            .is_some_and(|root| library_id_from_path(root) == id)
        {
            return;
        }
        let Some(record) = crate::config::find_library(id).ok().flatten() else {
            return;
        };
        self.request_library_action(
            PendingLibraryAction::Switch {
                id: record.id.clone(),
            },
            window,
            cx,
        );
    }

    /// 关闭当前库（取消钉住并清空知识层）。
    pub(crate) fn close_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace.vault_root_pinned && self.workspace.root.is_none() {
            return;
        }
        self.request_library_action(PendingLibraryAction::Close, window, cx);
    }

    /// 从列表移除库；若移除的是当前库则切到返回的下一库或关闭。
    pub(crate) fn remove_library_from_list(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_library_action(
            PendingLibraryAction::Remove {
                id: id.to_string(),
            },
            window,
            cx,
        );
    }

    /// 脏则弹窗；干净则立即执行。
    fn request_library_action(
        &mut self,
        action: PendingLibraryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.document_dirty {
            self.finish_library_action(action, window, cx);
            return;
        }

        let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
        let title = i18n.t("dialog_unsaved_title", &[]);
        let message = i18n.t("dialog_unsaved_message", &[]);
        let save = i18n.t("dialog_unsaved_save", &[]);
        let discard = i18n.t("dialog_unsaved_discard", &[]);
        let cancel = i18n.t("dialog_unsaved_cancel", &[]);
        let buttons = [save.as_str(), discard.as_str(), cancel.as_str()];
        let prompt = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&message),
            &buttons,
            cx,
        );
        let window_handle = window.window_handle();
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(choice) = prompt.await else {
                return;
            };
            match choice {
                0 => {
                    let _ = weak.update(cx, |this, cx| {
                        this.pending_close_after_save = false;
                        this.pending_library_action_after_save = Some(action);
                        this.pending_save = true;
                        cx.notify();
                    });
                }
                1 => {
                    let _ = cx.update_window(
                        window_handle,
                        move |_view: AnyView, window: &mut Window, cx: &mut App| {
                            let _ = weak.update(cx, |this, cx| {
                                this.document_dirty = false;
                                this.pending_window_edited = false;
                                window.set_window_edited(false);
                                this.finish_library_action(action, window, cx);
                            });
                        },
                    );
                }
                _ => {}
            }
        })
        .detach();
    }

    /// 保存成功后或丢弃后执行挂起的库动作。
    pub(super) fn finish_library_action(
        &mut self,
        action: PendingLibraryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_library_action_after_save = None;
        match action {
            PendingLibraryAction::Switch { id } => self.apply_library_switch(&id, window, cx),
            PendingLibraryAction::Close => self.apply_library_close(window, cx),
            PendingLibraryAction::Remove { id } => self.apply_library_remove(&id, window, cx),
        }
    }

    fn apply_library_switch(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = crate::config::find_library(id).ok().flatten() else {
            return;
        };
        let root = PathBuf::from(&record.root_path);
        // upsert 刷新 last_opened / last-vault。
        let _ = crate::config::upsert_library(&root);
        self.open_vault_folder(root.clone(), window, cx);

        let path_under_root = self
            .file_path
            .as_ref()
            .is_some_and(|path| path.starts_with(&root));
        if !path_under_root {
            self.replace_document_from_markdown(String::new(), None, cx);
            if let Some(recent) = first_recent_under_root(&root) {
                match self.replace_document_from_path(&recent, cx) {
                    Ok(()) => window.set_window_edited(false),
                    Err(_) => {}
                }
            }
        }
        cx.notify();
    }

    fn apply_library_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old_root = self.workspace.root.clone();
        let path_was_under = self
            .file_path
            .as_ref()
            .zip(old_root.as_ref())
            .is_some_and(|(path, root)| path.starts_with(root));

        self.clear_pinned_vault_workspace(cx);
        self.knowledge = super::knowledge::KnowledgeState::default();

        if path_was_under {
            self.replace_document_from_markdown(String::new(), None, cx);
            window.set_window_edited(false);
        }
        cx.notify();
    }

    fn apply_library_remove(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_current = self
            .workspace
            .root
            .as_ref()
            .filter(|_| self.workspace.vault_root_pinned)
            .is_some_and(|root| library_id_from_path(root) == id);

        let next = crate::config::remove_library(id).ok().flatten();
        if !was_current {
            cx.notify();
            return;
        }
        match next {
            Some(rec) => self.apply_library_switch(&rec.id, window, cx),
            None => self.apply_library_close(window, cx),
        }
    }
}

fn first_recent_under_root(root: &Path) -> Option<PathBuf> {
    let recent = crate::config::read_recent_files().ok()?;
    recent.into_iter().find(|path| path.starts_with(root) && path.is_file())
}
