//! 原生应用菜单、应用级动作与窗口关闭路由。
//!
//! 本模块负责构造菜单与操作当前编辑器窗口的动作，退出动作会路由到当前窗口，
//! 以便该窗口的未保存更改对话框保持最终决定权。

use std::path::{Path, PathBuf};

use rgpui::*;

use crate::app_identity::INIMARK_APP_ID;
use crate::components::{
    AddLanguageConfig, AddThemeConfig, CheckForUpdates, ClearRecentFiles, CloseWindow, CopyHtml,
    CopyMarkdown, ExportDocx, ExportHtml, ExportPdf, InstallCliTool, NewWindow, NoRecentFiles,
    OpenFile, OpenFolder, OpenPreferences, OpenRecentFile, QuitApplication, SaveDocument,
    SaveDocumentAs, SelectLanguage, SelectTheme, ShowAbout, ToggleWorkspace, UninstallCliTool,
};
use crate::config::{
    ConfigRecoveryReason, PendingConfigRecovery, apply_configured_language, apply_configured_theme,
    clear_recent_files, import_language_config_and_select, import_theme_config_and_select,
    open_preferences_window, read_recent_files, record_recent_file, remove_recent_file,
};
use crate::editor::{Editor, read_error_detail, read_markdown_file};
use crate::i18n::I18nManager;
#[cfg(any(target_os = "macos", test))]
use crate::i18n::I18nSnapshot;
use rgpui::title_bar::TitleBar;
use rgpui::{WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowOptions};

/// 所有窗口共用的选项基座：`TitleBar` 组件基座（透明标题栏 + 组件接管拖拽），
/// 叠加应用标识、窗口几何、不透明背景与客户端装饰。
/// 任务栏标题不在选项里带（组件基座默认无标题），运行时由各窗口经
/// `set_window_title` 设置。
/// macOS 后端忽略装饰选项，故常置 Client 全平台统一。
pub(crate) fn inimark_window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    let mut options = TitleBar::window_options();
    options.app_id = Some(INIMARK_APP_ID.to_string());
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    options.window_background = WindowBackgroundAppearance::Opaque;
    options.window_decorations = Some(WindowDecorations::Client);
    options.titlebar = Some(TitleBar::title_bar_options());
    options
}

/// 平台菜单生命周期钩子共用的应用菜单状态。
#[derive(Default)]
pub(crate) struct MenuState {
    window_closed_subscription: Option<Subscription>,
}

impl Global for MenuState {}

/// 正在逐窗处理的应用退出请求。
#[derive(Default)]
struct PendingApplicationQuit(bool);

impl Global for PendingApplicationQuit {}

/// 按给定 Markdown 内容与可选路径打开编辑器窗口。
pub(crate) fn open_editor_window(
    cx: &mut App,
    markdown: String,
    file_path: Option<PathBuf>,
) -> WindowHandle<Editor> {
    const DEFERRED_LOAD_THRESHOLD: usize = 128 * 1024;
    let (initial_markdown, deferred_markdown) = if markdown.len() >= DEFERRED_LOAD_THRESHOLD {
        (
            cx.global::<I18nManager>()
                .snapshot()
                .t("message_loading_document", &[]),
            Some(markdown),
        )
    } else {
        (markdown, None)
    };
    let deferred = deferred_markdown.is_some();
    let initial_file_path = if deferred { None } else { file_path.clone() };
    let deferred_path = file_path;
    let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
    let handle = cx
        .open_window(inimark_window_options(bounds), move |_window, cx| {
            cx.new(move |cx| Editor::from_markdown(cx, initial_markdown, initial_file_path))
        })
        .unwrap();

    handle
        .update(cx, move |editor, window, cx| {
            window.activate_window();
            editor.force_install_close_guard(cx, window);
            show_pending_config_recovery(cx, window);
            if let Some(markdown) = deferred_markdown {
                editor.defer_large_document_load(markdown, deferred_path, cx);
            }
        })
        .expect("newly opened editor window should be updateable");

    handle
}

/// 展示启动时的配置恢复提示。
///
/// 配置文件损坏或版本高于当前构建时，启动流程已备份原文件并重建默认配置，
/// 此处告知用户备份位置，否则用户只会看到键位、主题与语言"没生效"，而不知原配置已被移走。
fn show_pending_config_recovery(cx: &mut Context<Editor>, window: &mut Window) {
    let Some(recovery) = PendingConfigRecovery::take(cx) else {
        return;
    };
    let i18n = cx.global::<I18nManager>().snapshot();
    let (title_key, message_key) = match recovery.reason {
        ConfigRecoveryReason::Damaged => (
            "message_config_damaged_title",
            "message_config_damaged_message",
        ),
        ConfigRecoveryReason::FutureVersion => (
            "message_config_version_title",
            "message_config_version_message",
        ),
    };
    let title = i18n.t(title_key, &[]);
    let damaged_path = recovery.damaged_path.display().to_string();
    let backup_path = recovery.backup_path.display().to_string();
    let detail = i18n.t(
        message_key,
        &[("path", &damaged_path), ("backup", &backup_path)],
    );
    let ok = i18n.t("dialog_ok", &[]);
    let buttons = [ok.as_str()];
    let prompt = window.prompt(PromptLevel::Critical, &title, Some(&detail), &buttons, cx);
    cx.spawn(async move |_this, _cx| {
        let _ = prompt.await;
    })
    .detach();
}

/// 在新窗口中打开指定文件。
pub(crate) fn open_file_in_new_window(cx: &mut App, path: &Path) -> anyhow::Result<()> {
    let markdown = read_markdown_file(path)?;
    open_editor_window(cx, markdown, Some(path.to_path_buf()));
    record_recent_file_and_refresh(path, cx);
    Ok(())
}

/// 把文档读取失败提示到指定窗口。
pub(crate) fn show_read_failure_prompt(
    window: Option<AnyWindowHandle>,
    path: &Path,
    err: &anyhow::Error,
    cx: &mut App,
) {
    let i18n = cx.global::<I18nManager>().snapshot();
    let title = i18n.t("message_open_failed", &[]);
    let detail = read_error_detail(err, path, &i18n);
    show_window_prompt(window, &title, &detail, cx);
}

/// 若当前活动窗口是「用户尚未输入任何内容的空白编辑器」，则把文件就地载入该窗口。
///
/// 返回是否已复用当前窗口（`false` 表示调用方应改为新建窗口）。
/// 读取失败时不会改动窗口状态，交由调用方按新建窗口路径统一报错。
fn try_load_into_active_blank_window(cx: &mut App, path: &Path) -> bool {
    let Some(window) = cx
        .active_window()
        .and_then(|window| window.downcast::<Editor>())
    else {
        return false;
    };
    let blank = window
        .read_with(cx, |editor, cx| editor.is_blank_document(cx))
        .unwrap_or(false);
    if !blank {
        return false;
    }

    let path = path.to_path_buf();
    window
        .update(cx, |editor, window, cx| {
            if editor.replace_document_from_path(&path, cx).is_ok() {
                window.set_window_edited(false);
                window.activate_window();
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
}

/// 打开单个文件：优先把内容载入当前空白窗口，否则新建窗口。
///
/// 载入经 `spawn` 延后，避免菜单动作分发期间活动窗口被 take 导致同步
/// `update` 失败（与 `with_active_editor` 同款处理）；错误提示定位到
/// 调用时记录的目标窗口。
pub(crate) fn open_file_preferring_blank_window(
    cx: &mut App,
    path: PathBuf,
    error_window: Option<AnyWindowHandle>,
) {
    cx.spawn(async move |cx| {
        cx.update(move |cx| {
            if try_load_into_active_blank_window(cx, &path) {
                return;
            }
            if let Err(err) = open_file_in_new_window(cx, &path) {
                let i18n = cx.global::<I18nManager>().snapshot();
                let title = i18n.t("message_open_failed", &[]);
                let detail = read_error_detail(&err, &path, &i18n);
                show_window_prompt(error_window, &title, &detail, cx);
            }
        });
    })
    .detach();
}

/// 记录最近文件并刷新菜单与窗口。
fn record_recent_file_and_refresh(path: &Path, cx: &mut App) {
    if record_recent_file(path).is_err() {
        return;
    }
    install_menus(cx);
    cx.refresh_windows();
}

/// 清空最近文件历史并刷新菜单与窗口。
fn clear_recent_files_and_refresh(cx: &mut App) {
    if clear_recent_files().is_err() {
        return;
    }
    install_menus(cx);
    cx.refresh_windows();
}

#[cfg(target_os = "macos")]
/// 检查 `/usr/local/bin/inimark` 是否正确指向当前应用。
///
/// 仅当该符号链接存在**且**（直接或经一层规范化后）解析到
/// 当前正在运行的可执行文件时返回 `true`。
fn is_cli_symlink_current_app() -> bool {
    let link = std::path::Path::new("/usr/local/bin/inimark");
    let Ok(target) = std::fs::read_link(link) else {
        return false; // 不存在或不是符号链接
    };
    let resolved = if target.is_absolute() {
        // 规范化目标本身（悬空时可能失败）。
        std::fs::canonicalize(&target).unwrap_or(target)
    } else {
        // 相对路径——从符号链接所在父目录解析。
        link.parent()
            .unwrap_or(std::path::Path::new("/"))
            .join(&target)
            .canonicalize()
            .unwrap_or(target)
    };
    match std::env::current_exe() {
        Ok(exe) => resolved == exe,
        Err(_) => false,
    }
}

#[cfg(any(target_os = "macos", test))]
/// 将路径转义为 AppleScript 字符串字面量。
fn applescript_string_literal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            _ => escaped.push(ch),
        }
    }
    escaped.push('"');
    escaped
}

#[cfg(any(target_os = "macos", test))]
/// 安装成功提示正文：带上链接位置与终端用法示例。
fn cli_installed_detail(i18n: &I18nSnapshot, bin_link: &str) -> String {
    i18n.t("message_cli_installed_detail", &[("location", bin_link)])
}

#[cfg(any(target_os = "macos", test))]
/// 安装失败提示正文：用户在管理员密码框点了取消，与真实失败分开表述。
fn cli_install_failure_detail(i18n: &I18nSnapshot, stderr: &str) -> String {
    if stderr.contains("User canceled") || stderr.contains("(-128)") {
        i18n.t("message_cli_install_cancelled", &[])
    } else {
        i18n.t("message_cli_install_failed", &[("error", stderr)])
    }
}

#[cfg(any(target_os = "macos", test))]
/// 卸载失败提示正文：同样区分取消与失败。
fn cli_uninstall_failure_detail(i18n: &I18nSnapshot, stderr: &str) -> String {
    if stderr.contains("User canceled") || stderr.contains("(-128)") {
        i18n.t("message_cli_uninstall_cancelled", &[])
    } else {
        i18n.t("message_cli_uninstall_failed", &[("error", stderr)])
    }
}

#[cfg(target_os = "macos")]
/// 安装命令行工具符号链接。
pub(crate) fn install_cli_tool(cx: &mut App) {
    use std::process::Command;

    let bin_link = "/usr/local/bin/inimark";
    let i18n = cx.global::<I18nManager>().snapshot();

    let current_exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            let detail = i18n.t(
                "message_cli_exe_path_failed",
                &[("error", &err.to_string())],
            );
            show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
            return;
        }
    };

    // 仅允许来自便携式 .app 包（如拖入 /Applications 安装）的调用
    if !current_exe
        .to_string_lossy()
        .contains(".app/Contents/MacOS/")
    {
        let detail = i18n.t("message_cli_requires_bundle", &[]);
        show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
        return;
    }

    let exe_path = applescript_string_literal(&current_exe.to_string_lossy());
    let link_path = applescript_string_literal(bin_link);
    let script = format!(
        r#"set exePath to {exe_path}
set linkPath to {link_path}
do shell script "rm -f " & quoted form of linkPath & linefeed & "ln -s " & quoted form of exePath & space & quoted form of linkPath with administrator privileges"#
    );

    match Command::new("osascript").arg("-e").arg(&script).output() {
        Ok(output) => {
            if output.status.success() {
                let title = i18n.t("message_cli_installed_title", &[]);
                let detail = cli_installed_detail(&i18n, bin_link);
                show_window_prompt_with_level(
                    cx.active_window(),
                    PromptLevel::Info,
                    &title,
                    &detail,
                    cx,
                );
            } else {
                // 用户在管理员密码框点了取消，或链接创建因其他原因失败。
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let detail = cli_install_failure_detail(&i18n, &stderr);
                show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
            }
        }
        Err(err) => {
            let detail = i18n.t(
                "message_cli_installer_run_failed",
                &[("error", &err.to_string())],
            );
            show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
        }
    }
    // 刷新菜单，使安装/卸载标签随之切换。
    install_menus(cx);
}

#[cfg(target_os = "macos")]
/// 卸载命令行工具符号链接。
pub(crate) fn uninstall_cli_tool(cx: &mut App) {
    use std::process::Command;

    let bin_link = "/usr/local/bin/inimark";
    let i18n = cx.global::<I18nManager>().snapshot();

    if !is_cli_symlink_current_app() {
        let detail = i18n.t("message_cli_not_installed", &[]);
        show_install_cli_error(cx, "message_cli_uninstall_failed_title", &detail);
        return;
    }

    let link_path = applescript_string_literal(bin_link);
    let script = format!(
        r#"set linkPath to {link_path}
do shell script "rm -f " & quoted form of linkPath with administrator privileges"#
    );

    match Command::new("osascript").arg("-e").arg(&script).output() {
        Ok(output) => {
            if output.status.success() {
                let title = i18n.t("message_cli_uninstalled_title", &[]);
                let detail = i18n.t("message_cli_uninstalled_detail", &[]);
                show_window_prompt_with_level(
                    cx.active_window(),
                    PromptLevel::Info,
                    &title,
                    &detail,
                    cx,
                );
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let detail = cli_uninstall_failure_detail(&i18n, &stderr);
                show_install_cli_error(cx, "message_cli_uninstall_failed_title", &detail);
            }
        }
        Err(err) => {
            let detail = i18n.t(
                "message_cli_uninstaller_run_failed",
                &[("error", &err.to_string())],
            );
            show_install_cli_error(cx, "message_cli_uninstall_failed_title", &detail);
        }
    }
    // 刷新菜单，使安装/卸载标签随之切换。
    install_menus(cx);
}

#[cfg(not(target_os = "macos"))]
/// 安装命令行工具（非 macOS 下仅提示不支持）。
pub(crate) fn install_cli_tool(cx: &mut App) {
    let detail = cx
        .global::<I18nManager>()
        .snapshot()
        .t("message_cli_install_macos_only", &[]);
    show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
}

#[cfg(not(target_os = "macos"))]
/// 卸载命令行工具（非 macOS 下仅提示不支持）。
pub(crate) fn uninstall_cli_tool(cx: &mut App) {
    let detail = cx
        .global::<I18nManager>()
        .snapshot()
        .t("message_cli_uninstall_macos_only", &[]);
    show_install_cli_error(cx, "message_cli_uninstall_failed_title", &detail);
}

/// 显示命令行工具安装失败提示。
///
/// 标题按当前语言取键值，正文由调用方生成（可能是本地化的，也可能是系统错误原文）。
fn show_install_cli_error(cx: &mut App, title_key: &str, detail: &str) {
    let title = cx.global::<I18nManager>().snapshot().t(title_key, &[]);
    show_window_prompt_with_level(
        cx.active_window(),
        PromptLevel::Critical,
        &title,
        detail,
        cx,
    );
}

/// 从编辑器侧记录最近文件。
pub(crate) fn record_recent_file_from_editor(path: &Path, cx: &mut App) {
    record_recent_file_and_refresh(path, cx);
}

/// 在指定窗口弹出提示框；无窗口时输出到标准错误。
///
/// 动作分发期间活动窗口被占用，同步 `update` 必失败，故统一经 `spawn`
/// 延后到下一次循环执行（与 `with_active_editor` 同款处理）。对话框级别
/// 可指定，便于信息类对话框复用。
fn show_window_prompt_with_level(
    window: Option<AnyWindowHandle>,
    level: PromptLevel,
    title: &str,
    detail: &str,
    cx: &mut App,
) {
    let Some(window) = window else {
        return;
    };
    let ok = cx.global::<I18nManager>().snapshot().t("dialog_ok", &[]);
    let title = title.to_string();
    let detail = detail.to_string();
    cx.spawn(async move |cx| {
        let _ = window.update(cx, |_view, window, cx| {
            // 对话框 future 必须轮询才会弹出：转交后台任务等待用户响应。
            let buttons = [ok.as_str()];
            let prompt = window.prompt(level, &title, Some(&detail), &buttons, cx);
            cx.spawn(async move |_| {
                let _ = prompt.await;
            })
            .detach();
        });
    })
    .detach();
}

/// 在指定窗口显示错误提示，无窗口时输出到标准错误。
fn show_window_prompt(window: Option<AnyWindowHandle>, title: &str, detail: &str, cx: &mut App) {
    show_window_prompt_with_level(window, PromptLevel::Critical, title, detail, cx);
}

/// 对当前活动编辑器执行一次更新操作。
///
/// 调用方处于动作分发中（窗口正被 take），同步 `update` 必失败
/// （F12 同款教训），故此处只同步解析活动窗口句柄（只读安全），
/// 再经 `spawn` 延后更新；`let _` 吞掉的是窗口已关闭的紧凑型失败。
fn with_active_editor(
    cx: &mut App,
    update: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>) + 'static,
) {
    let Some(window) = cx.active_window() else {
        return;
    };
    let Some(window) = window.downcast::<Editor>() else {
        return;
    };
    cx.spawn(async move |cx| {
        let _ = window.update(cx, |editor, window, cx| update(editor, window, cx));
    })
    .detach();
}

/// 在当前活动编辑器上打开关于对话框（框架 `Dialog`）。
fn show_about_dialog_on_active_editor(cx: &mut App) {
    with_active_editor(cx, move |editor, window, cx| {
        editor.open_about_dialog(window, cx);
    });
}

/// 在当前活动编辑器上手动触发检查更新。
fn check_updates_on_active_editor(cx: &mut App) {
    with_active_editor(cx, move |editor, window, cx| {
        editor.check_for_updates(window, cx);
    });
}

/// 读取供菜单展示的最近文件列表。
fn recent_files_for_menu() -> Vec<PathBuf> {
    read_recent_files().unwrap_or_default()
}

/// 最近文件菜单项的最大标签字符数（按 Unicode 标量计）；超长路径的中间部分用省略号代替。
const RECENT_MENU_LABEL_MAX_CHARS: usize = 48;

/// 缩短最近文件菜单标签：优先保留文件名与末尾目录，前面加省略号。
///
/// 完整路径仍保存在 `OpenRecentFile` 动作里（打开文件不受影响），这里只压缩
/// 显示文本，避免长路径撑满菜单。短路径原样返回。
fn shorten_recent_menu_label(path: &Path) -> String {
    let full = path.to_string_lossy();
    if full.chars().count() <= RECENT_MENU_LABEL_MAX_CHARS {
        return full.into_owned();
    }
    // 从尾部按字符截取，尽量保住文件名与直接父目录。
    let keep = RECENT_MENU_LABEL_MAX_CHARS.saturating_sub(1);
    let tail: String = full
        .chars()
        .rev()
        .take(keep)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

/// 打开最近文件（错误提示定位到当前活动窗口）。
fn open_recent_file(cx: &mut App, path: PathBuf) {
    let error_window = cx.active_window();
    open_recent_file_with_error_window(cx, path, error_window);
}

/// 打开最近文件并把错误提示定位到指定窗口。
fn open_recent_file_with_error_window(
    cx: &mut App,
    path: PathBuf,
    error_window: Option<AnyWindowHandle>,
) {
    if !path.is_file() {
        let _ = remove_recent_file(&path);
        install_menus(cx);
        cx.refresh_windows();
        let detail = cx.global::<I18nManager>().snapshot().t(
            "message_recent_missing_message",
            &[("path", &path.to_string_lossy())],
        );
        let title = cx
            .global::<I18nManager>()
            .snapshot()
            .t("message_recent_missing_title", &[]);
        show_window_prompt(error_window, &title, &detail, cx);
        return;
    }

    open_file_preferring_blank_window(cx, path, error_window);
}

/// 收集关闭与退出时需依次确认的窗口候选。
fn current_window_candidates(cx: &mut App) -> Vec<AnyWindowHandle> {
    let mut candidates = Vec::new();
    let mut push_unique = |window: AnyWindowHandle| {
        if candidates
            .iter()
            .all(|candidate: &AnyWindowHandle| candidate.window_id() != window.window_id())
        {
            candidates.push(window);
        }
    };

    if let Some(window) = cx.active_window() {
        push_unique(window);
    }
    if let Some(windows) = cx.window_stack() {
        for window in windows {
            push_unique(window);
        }
    }
    for window in cx.windows() {
        push_unique(window);
    }

    candidates
}

/// 返回编辑器窗口数及单窗口当前文档路径（不计偏好设置等辅助窗口）。
pub(crate) fn editor_update_restart_context(
    cx: &mut App,
    current_window: AnyWindowHandle,
) -> (usize, Option<PathBuf>) {
    let mut candidates = current_window_candidates(cx);
    if candidates
        .iter()
        .all(|candidate| candidate.window_id() != current_window.window_id())
    {
        candidates.push(current_window);
    }
    let editors: Vec<_> = candidates
        .into_iter()
        .filter_map(|window| window.downcast::<Editor>())
        .collect();
    let count = editors.len();
    let file_path = if count == 1 {
        editors.into_iter().next().and_then(|window| {
            window
                .read(cx)
                .ok()
                .and_then(Editor::update_restart_document_path)
        })
    } else {
        None
    };
    (count, file_path)
}

/// 请求关闭指定编辑器窗口（含未保存确认）。
///
/// 泛化到任意 `AppContext`，以便既能在同步路径调用，也能在 `spawn` 出
/// 的异步任务（`AsyncApp`）中调用。
fn request_close_editor_window(window: AnyWindowHandle, cx: &mut impl AppContext) -> bool {
    let Some(window) = window.downcast::<Editor>() else {
        return false;
    };

    window
        .update(cx, |editor, window, cx| {
            editor.request_close_current_window(window, cx);
        })
        .is_ok()
}

/// 请求关闭当前编辑器窗口。
fn request_close_current_editor_window(cx: &mut App) {
    let candidates = current_window_candidates(cx);
    if candidates.is_empty() {
        cx.quit();
        return;
    }

    // 本函数由动作分发触发（原生菜单经 `App::dispatch_action` 先 take 活动窗口，
    // 键盘快捷键则在窗口 `update` 内），同步对活动窗口 `update` 必失败
    // （与 F12 同款的教训）。故经 `spawn` 延后到下一次循环，此时窗口已归位；
    // 多窗口下依次尝试，首个成功者即当前活动窗口。
    cx.spawn(async move |cx| {
        for window in candidates {
            if request_close_editor_window(window, cx) {
                return;
            }
        }
    })
    .detach();
}

/// 逐窗确认后请求退出应用。
pub(crate) fn request_quit_application(cx: &mut App) {
    cx.set_global(PendingApplicationQuit(true));
    cx.spawn(async move |cx| {
        cx.update(continue_pending_application_quit);
    })
    .detach();
}

/// 继续关闭其余窗口；保存或放弃一个未保存窗口后会再次调用。
fn continue_pending_application_quit(cx: &mut App) {
    if !cx.global::<PendingApplicationQuit>().0 {
        return;
    }

    for window in current_window_candidates(cx) {
        let Some(window) = window.downcast::<Editor>() else {
            continue;
        };

        let should_close = window
            .update(cx, |editor, window, cx| {
                editor.on_window_should_close(window, cx)
            })
            .unwrap_or(false);
        if !should_close {
            return;
        }
    }

    cx.update_global::<PendingApplicationQuit, _>(|pending, _cx| pending.0 = false);
    cx.quit();
}

/// 窗口保存或放弃后继续退出请求。
pub(crate) fn resume_pending_application_quit(cx: &mut Context<Editor>) {
    cx.spawn(async move |_this, cx| {
        cx.update(continue_pending_application_quit);
    })
    .detach();
}

/// 从应用级保存回调恢复退出请求。
pub(crate) fn resume_pending_application_quit_app(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(continue_pending_application_quit);
    })
    .detach();
}

/// 用户取消未保存对话框时中止整应用退出请求。
pub(crate) fn cancel_pending_application_quit(cx: &mut Context<Editor>) {
    cx.update_global::<PendingApplicationQuit, _>(|pending, _cx| pending.0 = false);
}

/// 仅供测试初始化退出请求 global：生产路径由 `init` 注册，但测试只需这一个 global，
/// 不能调用 `init`（它会装窗口关闭订阅，最后一窗关闭即退出应用，破坏测试进程）。
#[cfg(test)]
pub(crate) fn init_pending_application_quit_for_test(cx: &mut App) {
    cx.set_global(PendingApplicationQuit::default());
}

/// 按当前应用状态执行应用菜单动作。
pub(crate) fn dispatch_menu_action(action: &dyn Action, cx: &mut App) {
    if action.as_any().is::<NewWindow>() {
        open_editor_window(cx, String::new(), None);
    } else if action.as_any().is::<OpenFile>() {
        prompt_and_open_files(cx);
    } else if action.as_any().is::<OpenFolder>() {
        prompt_and_open_folder(cx);
    } else if action.as_any().is::<OpenPreferences>() {
        open_preferences_window(cx);
    } else if let Some(action) = action.as_any().downcast_ref::<OpenRecentFile>() {
        open_recent_file(cx, PathBuf::from(&action.path));
    } else if action.as_any().is::<NoRecentFiles>() {
    } else if action.as_any().is::<ClearRecentFiles>() {
        clear_recent_files_and_refresh(cx);
    } else if action.as_any().is::<AddLanguageConfig>() {
        prompt_and_import_language_config(cx);
    } else if action.as_any().is::<AddThemeConfig>() {
        prompt_and_import_theme_config(cx);
    } else if action.as_any().is::<SaveDocument>() {
        with_active_editor(cx, |editor, window, cx| editor.save_document(window, cx));
    } else if action.as_any().is::<SaveDocumentAs>() {
        with_active_editor(cx, |editor, window, cx| editor.save_document_as(window, cx));
    } else if action.as_any().is::<ExportHtml>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.export_document_as_html(window, cx)
        });
    } else if action.as_any().is::<CopyHtml>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.copy_html_to_clipboard(window, cx)
        });
    } else if action.as_any().is::<CopyMarkdown>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.copy_markdown_to_clipboard(window, cx)
        });
    } else if action.as_any().is::<ExportPdf>() {
        #[cfg(feature = "export-pdf")]
        with_active_editor(cx, |editor, window, cx| {
            editor.export_document_with_format(crate::export::ExportFormat::Pdf, window, cx)
        });
    } else if action.as_any().is::<ExportDocx>() {
        #[cfg(feature = "export-docx")]
        with_active_editor(cx, |editor, window, cx| {
            editor.export_document_with_format(crate::export::ExportFormat::Docx, window, cx)
        });
    } else if let Some(action) = action.as_any().downcast_ref::<SelectTheme>() {
        match apply_configured_theme(cx, &action.theme_id) {
            Ok(changed) => {
                if changed {
                    install_menus(cx);
                    cx.refresh_windows();
                }
            }
            Err(err) => {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_save_preferences_failed", &[]);
                show_window_prompt(cx.active_window(), &title, &err.to_string(), cx);
            }
        }
    } else if let Some(action) = action.as_any().downcast_ref::<SelectLanguage>() {
        match apply_configured_language(cx, &action.language_id) {
            Ok(changed) => {
                if changed {
                    install_menus(cx);
                    cx.refresh_windows();
                }
            }
            Err(err) => {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_save_preferences_failed", &[]);
                show_window_prompt(cx.active_window(), &title, &err.to_string(), cx);
            }
        }
    } else if action.as_any().is::<ShowAbout>() {
        show_about_dialog_on_active_editor(cx);
    } else if action.as_any().is::<CheckForUpdates>() {
        check_updates_on_active_editor(cx);
    } else if action.as_any().is::<InstallCliTool>() {
        install_cli_tool(cx);
    } else if action.as_any().is::<UninstallCliTool>() {
        uninstall_cli_tool(cx);
    } else if action.as_any().is::<ToggleWorkspace>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.toggle_workspace_drawer(window, cx);
        });
    } else if action.as_any().is::<QuitApplication>() {
        request_quit_application(cx);
    } else if action.as_any().is::<CloseWindow>() {
        request_close_current_editor_window(cx);
    }
}

/// 按主题、语言与最近文件构造全部菜单。
fn build_menus(
    active_theme_id: &str,
    theme_entries: &[crate::theme::ThemeCatalogEntry],
    i18n_manager: &I18nManager,
    recent_files: &[PathBuf],
) -> Vec<Menu> {
    let mut theme_items = theme_entries
        .iter()
        .map(|entry| {
            let label = if entry.id.as_str() == active_theme_id {
                format!("\u{2713} {}", entry.name)
            } else {
                entry.name.to_string()
            };
            MenuItem::action(
                label,
                SelectTheme {
                    theme_id: entry.id.to_string(),
                },
            )
        })
        .collect::<Vec<_>>();
    theme_items.push(MenuItem::separator());
    theme_items.push(MenuItem::action(
        i18n_manager.t("menu_theme_add_config", &[]),
        AddThemeConfig,
    ));

    let active_language_id = i18n_manager.active_language_id().to_string();
    let mut language_items = i18n_manager
        .listed_languages()
        .iter()
        .map(|entry| {
            let name = entry.name.to_string();
            let label = if entry.id.as_str() == active_language_id {
                format!("\u{2713} {name}")
            } else {
                name
            };
            MenuItem::action(
                label,
                SelectLanguage {
                    language_id: entry.id.to_string(),
                },
            )
        })
        .collect::<Vec<_>>();
    language_items.push(MenuItem::separator());
    language_items.push(MenuItem::action(
        i18n_manager.t("menu_language_add_config", &[]),
        AddLanguageConfig,
    ));

    let recent_items = if recent_files.is_empty() {
        vec![MenuItem::action(
            i18n_manager.t("menu_file_recent_empty", &[]),
            NoRecentFiles,
        )]
    } else {
        let mut items = recent_files
            .iter()
            .map(|path| {
                // 显示标签做省略以限制长度；动作里仍传完整路径，保证能打开。
                let label = shorten_recent_menu_label(path);
                let full_path = path.to_string_lossy().into_owned();
                MenuItem::action(label, OpenRecentFile { path: full_path })
            })
            .collect::<Vec<_>>();
        items.push(MenuItem::separator());
        items.push(MenuItem::action(
            i18n_manager.t("menu_file_recent_clear", &[]),
            ClearRecentFiles,
        ));
        items
    };

    #[cfg(target_os = "macos")]
    let initial_menus = {
        // macOS 下首个菜单为应用菜单（系统会用应用名覆盖标题），文件操作单独放在
        // “文件”菜单以符合 macOS 惯例。
        vec![
            Menu {
                disabled: false,
                name: "Inimark".into(),
                items: vec![
                    MenuItem::action(
                        i18n_manager.t("menu_file_preferences", &[]),
                        OpenPreferences,
                    ),
                    MenuItem::separator(),
                    MenuItem::action(i18n_manager.t("menu_file_quit", &[]), QuitApplication),
                ],
            },
            Menu {
                disabled: false,
                name: i18n_manager.t("menu_file", &[]).into(),
                items: vec![
                    MenuItem::action(i18n_manager.t("menu_file_new_window", &[]), NewWindow),
                    MenuItem::action(i18n_manager.t("menu_file_close_window", &[]), CloseWindow),
                    MenuItem::action(i18n_manager.t("menu_file_open", &[]), OpenFile),
                    MenuItem::action(i18n_manager.t("menu_file_open_folder", &[]), OpenFolder),
                    MenuItem::submenu(Menu {
                        disabled: false,
                        name: i18n_manager.t("menu_file_recent", &[]).into(),
                        items: recent_items,
                    }),
                    MenuItem::separator(),
                    MenuItem::action(i18n_manager.t("menu_file_save", &[]), SaveDocument),
                    MenuItem::action(i18n_manager.t("menu_file_save_as", &[]), SaveDocumentAs),
                    MenuItem::submenu(Menu {
                        disabled: false,
                        name: i18n_manager.t("menu_export", &[]).into(),
                        items: vec![
                            MenuItem::action(i18n_manager.t("menu_export_html", &[]), ExportHtml),
                            #[cfg(feature = "export-pdf")]
                            MenuItem::action(i18n_manager.t("menu_export_pdf", &[]), ExportPdf),
                            #[cfg(feature = "export-docx")]
                            MenuItem::action(i18n_manager.t("menu_export_docx", &[]), ExportDocx),
                            MenuItem::action(
                                i18n_manager.t("menu_export_copy_html", &[]),
                                CopyHtml,
                            ),
                            MenuItem::action(
                                i18n_manager.t("menu_export_copy_markdown", &[]),
                                CopyMarkdown,
                            ),
                        ],
                    }),
                ],
            },
        ]
    };

    #[cfg(not(target_os = "macos"))]
    let initial_menus = {
        vec![Menu {
            disabled: false,
            name: i18n_manager.t("menu_file", &[]).into(),
            items: vec![
                MenuItem::action(i18n_manager.t("menu_file_new_window", &[]), NewWindow),
                MenuItem::action(i18n_manager.t("menu_file_close_window", &[]), CloseWindow),
                MenuItem::action(i18n_manager.t("menu_file_open", &[]), OpenFile),
                MenuItem::action(i18n_manager.t("menu_file_open_folder", &[]), OpenFolder),
                MenuItem::submenu(Menu {
                    disabled: false,
                    name: i18n_manager.t("menu_file_recent", &[]).into(),
                    items: recent_items,
                }),
                MenuItem::action(
                    i18n_manager.t("menu_file_preferences", &[]),
                    OpenPreferences,
                ),
                MenuItem::separator(),
                MenuItem::action(i18n_manager.t("menu_file_save", &[]), SaveDocument),
                MenuItem::action(i18n_manager.t("menu_file_save_as", &[]), SaveDocumentAs),
                MenuItem::submenu(Menu {
                    disabled: false,
                    name: i18n_manager.t("menu_export", &[]).into(),
                    items: vec![
                        MenuItem::action(i18n_manager.t("menu_export_html", &[]), ExportHtml),
                        #[cfg(feature = "export-pdf")]
                        MenuItem::action(i18n_manager.t("menu_export_pdf", &[]), ExportPdf),
                        #[cfg(feature = "export-docx")]
                        MenuItem::action(i18n_manager.t("menu_export_docx", &[]), ExportDocx),
                        MenuItem::action(i18n_manager.t("menu_export_copy_html", &[]), CopyHtml),
                        MenuItem::action(
                            i18n_manager.t("menu_export_copy_markdown", &[]),
                            CopyMarkdown,
                        ),
                    ],
                }),
                MenuItem::separator(),
                MenuItem::action(i18n_manager.t("menu_file_quit", &[]), QuitApplication),
            ],
        }]
    };

    #[cfg(target_os = "macos")]
    let help_items = {
        // 顺序：检查更新 / 分隔符 / 安装或卸载 CLI / 分隔符 / 关于。
        let mut items = vec![MenuItem::action(
            i18n_manager.t("menu_help_check_updates", &[]),
            CheckForUpdates,
        )];
        items.push(MenuItem::separator());
        // 按 CLI 是否已指向当前应用显示不同菜单项，仅便携式拖拽安装的 .app 需要；
        // 经安装包安装的应用由安装脚本维护符号链接。
        if is_cli_symlink_current_app() {
            items.push(MenuItem::action(
                i18n_manager.t("menu_help_uninstall_cli", &[]),
                UninstallCliTool,
            ));
        } else {
            items.push(MenuItem::action(
                i18n_manager.t("menu_help_install_cli", &[]),
                InstallCliTool,
            ));
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::action(
            i18n_manager.t("menu_help_about", &[]),
            ShowAbout,
        ));
        items
    };
    #[cfg(not(target_os = "macos"))]
    let help_items = vec![
        MenuItem::action(
            i18n_manager.t("menu_help_check_updates", &[]),
            CheckForUpdates,
        ),
        MenuItem::action(i18n_manager.t("menu_help_about", &[]), ShowAbout),
    ];

    let mut menus = initial_menus;
    menus.extend([
        Menu {
            disabled: false,
            name: i18n_manager.t("menu_language", &[]).into(),
            items: language_items,
        },
        Menu {
            disabled: false,
            name: i18n_manager.t("menu_theme", &[]).into(),
            items: theme_items,
        },
        Menu {
            disabled: false,
            name: i18n_manager.t("menu_help", &[]).into(),
            items: help_items,
        },
    ]);
    menus
}

/// 安装原生菜单。
pub(crate) fn install_menus(cx: &mut App) {
    let recent_files = recent_files_for_menu();
    let theme_entries = crate::theme::available_theme_catalog(cx);
    let menus = build_menus(
        &crate::theme::active_theme_id(cx),
        &theme_entries,
        cx.global::<I18nManager>(),
        &recent_files,
    );
    cx.set_menus(menus);
}

/// 弹出文件选择框并打开所选文件。
fn prompt_and_open_files(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_open_files_with_error_window(cx, error_window);
}

/// 弹出目录选择框并把所选目录打开为库。
fn prompt_and_open_folder(cx: &mut App) {
    let prompt_title = cx
        .global::<I18nManager>()
        .t("dialog_open_folder_prompt", &[]);
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(prompt_title.into()),
    });

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            cx.update(move |cx| {
                with_active_editor(cx, move |editor, window, cx| {
                    editor.open_vault_folder(path, window, cx);
                });
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_open_vault_failed", &[]);
                show_window_prompt(cx.active_window(), &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 弹出文件选择框并把错误提示定位到指定窗口。
fn prompt_and_open_files_with_error_window(cx: &mut App, error_window: Option<AnyWindowHandle>) {
    let prompt_title = cx.global::<I18nManager>().t("dialog_open_file_prompt", &[]);
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some(prompt_title.into()),
    });

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            cx.update(move |cx| {
                for path in paths {
                    open_file_preferring_blank_window(cx, path, error_window);
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_open_failed", &[]);
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 弹出语言包选择框并导入所选配置。
fn prompt_and_import_language_config(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_import_language_config_with_error_window(cx, error_window);
}

/// 弹出语言包选择框并把错误定位到指定窗口。
fn prompt_and_import_language_config_with_error_window(
    cx: &mut App,
    error_window: Option<AnyWindowHandle>,
) {
    let prompt_title = cx
        .global::<I18nManager>()
        .t("dialog_add_language_prompt", &[]);
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(prompt_title.into()),
    });

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            cx.update(move |cx| {
                let result = import_language_config_and_select(cx, &path);
                match result {
                    Ok(_) => {
                        install_menus(cx);
                        cx.refresh_windows();
                    }
                    Err(err) => {
                        let title = cx
                            .global::<I18nManager>()
                            .t("message_config_import_failed", &[]);
                        show_window_prompt(error_window, &title, &err.to_string(), cx);
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_config_import_failed", &[]);
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 弹出主题包选择框并导入所选配置。
fn prompt_and_import_theme_config(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_import_theme_config_with_error_window(cx, error_window);
}

/// 弹出主题包选择框并把错误定位到指定窗口。
fn prompt_and_import_theme_config_with_error_window(
    cx: &mut App,
    error_window: Option<AnyWindowHandle>,
) {
    let prompt_title = cx.global::<I18nManager>().t("dialog_add_theme_prompt", &[]);
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(prompt_title.into()),
    });

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            cx.update(move |cx| {
                let result = import_theme_config_and_select(cx, &path);
                match result {
                    Ok(_) => {
                        install_menus(cx);
                        cx.refresh_windows();
                    }
                    Err(err) => {
                        let title = cx
                            .global::<I18nManager>()
                            .t("message_config_import_failed", &[]);
                        show_window_prompt(error_window, &title, &err.to_string(), cx);
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_config_import_failed", &[]);
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 窗口全部关闭后退出应用。
fn handle_window_closed(cx: &mut App, _: WindowId) {
    if cx.windows().is_empty() {
        cx.quit();
    }
}

/// 安装菜单状态、动作处理与原生菜单栏。
pub(crate) fn init(cx: &mut App) {
    cx.set_global(MenuState::default());
    cx.set_global(PendingApplicationQuit::default());
    let subscription = cx.on_window_closed(handle_window_closed);
    cx.global_mut::<MenuState>().window_closed_subscription = Some(subscription);

    cx.on_action(|_: &NewWindow, cx| {
        dispatch_menu_action(&NewWindow, cx);
    });
    cx.on_action(|_: &OpenFile, cx| {
        dispatch_menu_action(&OpenFile, cx);
    });
    cx.on_action(|_: &OpenFolder, cx| {
        dispatch_menu_action(&OpenFolder, cx);
    });
    cx.on_action(|_: &OpenPreferences, cx| {
        dispatch_menu_action(&OpenPreferences, cx);
    });
    cx.on_action(|action: &OpenRecentFile, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|_: &NoRecentFiles, cx| {
        dispatch_menu_action(&NoRecentFiles, cx);
    });
    cx.on_action(|_: &ClearRecentFiles, cx| {
        dispatch_menu_action(&ClearRecentFiles, cx);
    });
    cx.on_action(|_: &AddLanguageConfig, cx| {
        dispatch_menu_action(&AddLanguageConfig, cx);
    });
    cx.on_action(|_: &AddThemeConfig, cx| {
        dispatch_menu_action(&AddThemeConfig, cx);
    });
    cx.on_action(|_: &SaveDocument, cx| {
        dispatch_menu_action(&SaveDocument, cx);
    });
    cx.on_action(|_: &SaveDocumentAs, cx| {
        dispatch_menu_action(&SaveDocumentAs, cx);
    });
    cx.on_action(|_: &ExportHtml, cx| {
        dispatch_menu_action(&ExportHtml, cx);
    });
    cx.on_action(|_: &ExportPdf, cx| {
        dispatch_menu_action(&ExportPdf, cx);
    });
    cx.on_action(|_: &ExportDocx, cx| {
        dispatch_menu_action(&ExportDocx, cx);
    });
    cx.on_action(|_: &CopyHtml, cx| {
        dispatch_menu_action(&CopyHtml, cx);
    });
    cx.on_action(|_: &CopyMarkdown, cx| {
        dispatch_menu_action(&CopyMarkdown, cx);
    });
    cx.on_action(|action: &SelectTheme, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|action: &SelectLanguage, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|_: &ShowAbout, cx| {
        dispatch_menu_action(&ShowAbout, cx);
    });
    cx.on_action(|_: &CheckForUpdates, cx| {
        dispatch_menu_action(&CheckForUpdates, cx);
    });
    cx.on_action(|_: &ToggleWorkspace, cx| {
        dispatch_menu_action(&ToggleWorkspace, cx);
    });
    cx.on_action(|_: &QuitApplication, cx| {
        dispatch_menu_action(&QuitApplication, cx);
    });
    cx.on_action(|_: &CloseWindow, cx| {
        dispatch_menu_action(&CloseWindow, cx);
    });

    install_menus(cx);
    cx.activate(true);
}

#[cfg(test)]
mod tests {
    use super::{applescript_string_literal, build_menus, shorten_recent_menu_label};
    use crate::components::{
        AddLanguageConfig, AddThemeConfig, CheckForUpdates, ClearRecentFiles, NoRecentFiles,
        OpenRecentFile, SelectLanguage, SelectTheme, ShowAbout,
    };
    use crate::i18n::I18nManager;
    use crate::theme::{THEME_ID_DARK, THEME_ID_LIGHT};
    use rgpui::MenuItem;
    use rgpui::{Bounds, WindowBackgroundAppearance, WindowDecorations, point, px, size};
    use std::path::PathBuf;

    /// 最近文件菜单标签：短路径原样，超长路径省略中间、保留文件名末尾。
    #[test]
    fn recent_menu_label_shrinks_only_long_paths() {
        let short = PathBuf::from(r"C:\docs\one.md");
        assert_eq!(shorten_recent_menu_label(&short), r"C:\docs\one.md");

        let long = PathBuf::from(format!(
            "{}/ very-long-directory-segment /another/deep/nested/folder/my-article.md",
            "C:".to_owned() + &"\\长目录名".repeat(8)
        ));
        let label = shorten_recent_menu_label(&long);
        assert!(label.chars().count() <= super::RECENT_MENU_LABEL_MAX_CHARS);
        assert!(label.starts_with('…'), "超长路径应以省略号开头: {label}");
        assert!(label.ends_with("my-article.md"), "应保留文件名: {label}");
    }

    /// 命令行工具提示文案随语言切换，且占位符都要填上。
    #[test]
    fn cli_tool_messages_are_localized() {
        let zh = I18nManager::new_with_language_id("zh-CN").snapshot();
        let en = I18nManager::new_with_language_id("en-US").snapshot();

        let detail = super::cli_installed_detail(&zh, "/usr/local/bin/inimark");
        assert!(detail.contains("/usr/local/bin/inimark"), "zh: {detail}");
        assert!(
            !detail.contains('{'),
            "zh still has a placeholder: {detail}"
        );

        // 用户取消与真实失败走不同键值。
        let cancelled = super::cli_install_failure_detail(&zh, "User canceled (-128)");
        assert_eq!(cancelled, zh.t("message_cli_install_cancelled", &[]));
        let failed = super::cli_install_failure_detail(&en, "permission denied");
        assert!(failed.contains("permission denied"), "en: {failed}");
        assert_eq!(
            failed,
            en.t(
                "message_cli_install_failed",
                &[("error", "permission denied")]
            )
        );

        let uninstall_failed = super::cli_uninstall_failure_detail(&en, "Operation not permitted");
        assert!(
            uninstall_failed.contains("Operation not permitted"),
            "en: {uninstall_failed}"
        );
    }

    #[test]
    fn window_options_use_transparent_component_titlebar() {
        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(800.0), px(600.0)),
        };
        let options = super::inimark_window_options(bounds);
        // Windows 无边框只认该标记：丢了就会冒出原生标题栏。
        assert!(options.app_owns_titlebar_drag);
        assert_eq!(options.window_decorations, Some(WindowDecorations::Client));
        assert_eq!(
            options.window_background,
            WindowBackgroundAppearance::Opaque
        );
        let titlebar = options.titlebar.expect("titlebar options");
        assert!(titlebar.appears_transparent);
        // 任务栏标题不在选项里带（组件基座默认无标题），运行时由各窗口
        // 经 `set_window_title` 设置——此处只锁定该约定。
        assert!(titlebar.title.is_none());
    }

    /// 取动作菜单项的展示名称（测试辅助）。
    fn action_name(item: &MenuItem) -> &str {
        match item {
            MenuItem::Action { name, .. } => name.as_ref(),
            _ => panic!("expected action menu item"),
        }
    }

    /// 取子菜单项中的子菜单（测试辅助）。
    fn submenu(item: &MenuItem) -> &rgpui::Menu {
        match item {
            MenuItem::Submenu(menu) => menu,
            _ => panic!("expected submenu item"),
        }
    }

    #[test]
    fn applescript_string_literal_escapes_special_characters() {
        assert_eq!(
            applescript_string_literal(
                r#"/Applications/Inimark "Test".app/Contents/MacOS/inimark"#
            ),
            r#""/Applications/Inimark \"Test\".app/Contents/MacOS/inimark""#
        );
        assert_eq!(
            applescript_string_literal(r#"/Applications/O'Brien\Inimark.app"#),
            r#""/Applications/O'Brien\\Inimark.app""#
        );
    }

    // macOS 下菜单栏为：[Inimark应用菜单, 文件, 语言, 主题, 帮助]
    // 其他平台为：      [文件, 语言, 主题, 帮助]

    #[cfg(target_os = "macos")]
    const LANGUAGE_MENU_INDEX: usize = 2;
    #[cfg(not(target_os = "macos"))]
    const LANGUAGE_MENU_INDEX: usize = 1;

    #[cfg(target_os = "macos")]
    const THEME_MENU_INDEX: usize = 3;
    #[cfg(not(target_os = "macos"))]
    const THEME_MENU_INDEX: usize = 2;

    #[cfg(target_os = "macos")]
    const HELP_MENU_INDEX: usize = 4;
    #[cfg(not(target_os = "macos"))]
    const HELP_MENU_INDEX: usize = 3;

    #[test]
    fn build_menus_uses_english_fallback_by_default() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        let menu_names = menus
            .iter()
            .map(|menu| menu.name.to_string())
            .collect::<Vec<_>>();

        #[cfg(target_os = "macos")]
        assert_eq!(
            menu_names,
            vec!["Inimark", "File", "Language", "Theme", "Help"]
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(menu_names, vec!["File", "Language", "Theme", "Help"]);

        // 新建窗口在 macOS 下归属文件操作，在其他平台仍为文件菜单首项。
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[0]), "New Window");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[0]), "New Window");

        // 最近文件子菜单位置因平台而异。
        #[cfg(target_os = "macos")]
        assert_eq!(
            submenu(&menus[1].items[4]).name.to_string(),
            "Open Recent File"
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            submenu(&menus[0].items[4]).name.to_string(),
            "Open Recent File"
        );

        // 关闭窗口与新建窗口同在文件菜单中。
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[1]), "Close Window");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[1]), "Close Window");

        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[3]), "Open Folder");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[3]), "Open Folder");

        // 偏好设置位置因平台而异。
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[0].items[0]), "Preferences");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[5]), "Preferences");

        assert_eq!(
            action_name(&menus[LANGUAGE_MENU_INDEX].items[0]),
            "简体中文"
        );
        assert_eq!(
            action_name(&menus[LANGUAGE_MENU_INDEX].items[1]),
            "\u{2713} English"
        );
    }

    #[test]
    fn build_menus_uses_chinese_language_when_selected() {
        let i18n_manager = I18nManager::new_with_language_id("zh-CN");
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        #[cfg(target_os = "macos")]
        assert_eq!(
            submenu(&menus[1].items[4]).name.to_string(),
            i18n_manager.t("menu_file_recent", &[])
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            submenu(&menus[0].items[4]).name.to_string(),
            i18n_manager.t("menu_file_recent", &[])
        );

        let menu_names = menus
            .iter()
            .map(|menu| menu.name.to_string())
            .collect::<Vec<_>>();

        #[cfg(target_os = "macos")]
        assert_eq!(menu_names, vec!["Inimark", "文件", "语言", "主题", "帮助"]);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(menu_names, vec!["文件", "语言", "主题", "帮助"]);

        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[0]), "新建窗口");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[0]), "新建窗口");
        assert_eq!(
            action_name(&menus[LANGUAGE_MENU_INDEX].items[0]),
            "✓ 简体中文"
        );
        assert_eq!(action_name(&menus[LANGUAGE_MENU_INDEX].items[1]), "English");
    }

    #[test]
    fn language_menu_items_dispatch_select_language_actions() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        match &menus[LANGUAGE_MENU_INDEX].items[0] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<SelectLanguage>()
                    .expect("language item should dispatch SelectLanguage");
                assert_eq!(action.language_id, "zh-CN");
            }
            _ => panic!("expected language action item"),
        }
    }

    #[test]
    fn recent_files_submenu_uses_empty_state_when_history_is_empty() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        // macOS 下文件菜单序号为 1，其中打开最近文件为第 3 项；其他平台文件菜单序号为 0，同样第 3 项。
        #[cfg(target_os = "macos")]
        let recent_menu = submenu(&menus[1].items[4]);
        #[cfg(not(target_os = "macos"))]
        let recent_menu = submenu(&menus[0].items[4]);

        assert_eq!(recent_menu.name.to_string(), "Open Recent File");
        assert_eq!(recent_menu.items.len(), 1);
        assert_eq!(action_name(&recent_menu.items[0]), "No Recent Files");
        match &recent_menu.items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<NoRecentFiles>());
            }
            _ => panic!("expected empty recent-file action item"),
        }
    }

    #[test]
    fn recent_files_submenu_dispatches_path_actions() {
        let i18n_manager = I18nManager::default();
        let recent_files = vec![
            PathBuf::from(r"C:\docs\one.md"),
            PathBuf::from(r"D:\notes\two.markdown"),
        ];
        let menus = build_menus(
            "inimark",
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &recent_files,
        );

        #[cfg(target_os = "macos")]
        let recent_menu = submenu(&menus[1].items[4]);
        #[cfg(not(target_os = "macos"))]
        let recent_menu = submenu(&menus[0].items[4]);

        assert_eq!(recent_menu.items.len(), 4);
        assert_eq!(action_name(&recent_menu.items[0]), r"C:\docs\one.md");
        match &recent_menu.items[0] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<OpenRecentFile>()
                    .expect("recent file should dispatch OpenRecentFile");
                assert_eq!(action.path, r"C:\docs\one.md");
            }
            _ => panic!("expected recent-file action item"),
        }
        assert_eq!(action_name(&recent_menu.items[1]), r"D:\notes\two.markdown");
        assert!(matches!(recent_menu.items[2], MenuItem::Separator));
        assert_eq!(action_name(&recent_menu.items[3]), "Clear Recent Files");
        match &recent_menu.items[3] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ClearRecentFiles>());
            }
            _ => panic!("expected clear-recent-files action item"),
        }
    }

    /// 超长路径的菜单标签被缩短，但动作里仍保留完整路径用于打开。
    #[test]
    fn long_recent_path_keeps_full_path_in_action() {
        let i18n_manager = I18nManager::default();
        let full = format!(r"C:\{}\my-article.md", "长目录名".repeat(12));
        let recent_files = vec![PathBuf::from(&full)];
        let menus = build_menus(
            "inimark",
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &recent_files,
        );

        #[cfg(target_os = "macos")]
        let recent_menu = submenu(&menus[1].items[4]);
        #[cfg(not(target_os = "macos"))]
        let recent_menu = submenu(&menus[0].items[4]);

        let label = action_name(&recent_menu.items[0]);
        assert!(label.chars().count() <= super::RECENT_MENU_LABEL_MAX_CHARS);
        assert!(label.starts_with('…'), "标签应被缩短: {label}");
        match &recent_menu.items[0] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<OpenRecentFile>()
                    .expect("recent file should dispatch OpenRecentFile");
                assert_eq!(action.path, full, "动作必须保留完整路径");
            }
            _ => panic!("expected recent-file action item"),
        }
    }

    #[test]
    fn config_import_items_are_bottom_menu_actions() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        let language_items = &menus[LANGUAGE_MENU_INDEX].items;
        assert!(matches!(
            language_items[language_items.len() - 2],
            MenuItem::Separator
        ));
        assert_eq!(
            action_name(&language_items[language_items.len() - 1]),
            "Add Language Config"
        );
        match &language_items[language_items.len() - 1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<AddLanguageConfig>());
            }
            _ => panic!("expected add language config action item"),
        }

        let theme_items = &menus[THEME_MENU_INDEX].items;
        assert_eq!(theme_items.len(), 4);
        assert_eq!(action_name(&theme_items[0]), "\u{2713} Inimark");
        assert_eq!(action_name(&theme_items[1]), "Inimark Light");
        match &theme_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<SelectTheme>());
            }
            _ => panic!("expected select theme action item"),
        }
        assert!(matches!(theme_items[2], MenuItem::Separator));
        assert_eq!(action_name(&theme_items[3]), "Add Theme Config");
        match &theme_items[3] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<AddThemeConfig>());
            }
            _ => panic!("expected add theme config action item"),
        }
    }

    #[test]
    fn theme_menu_marks_selected_builtin_light_theme() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_LIGHT,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let theme_items = &menus[THEME_MENU_INDEX].items;

        assert_eq!(action_name(&theme_items[0]), "Inimark");
        assert_eq!(action_name(&theme_items[1]), "\u{2713} Inimark Light");
        match &theme_items[1] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<SelectTheme>()
                    .expect("light theme item should dispatch SelectTheme");
                assert_eq!(action.theme_id, "inimark-light");
            }
            _ => panic!("expected light theme action item"),
        }
    }

    #[test]
    fn help_menu_first_item_is_check_updates() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let help_items = &menus[HELP_MENU_INDEX].items;

        match &help_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<CheckForUpdates>());
            }
            _ => panic!("expected check updates action item"),
        }
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn help_menu_contains_check_updates_and_about() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let help_items = &menus[HELP_MENU_INDEX].items;

        assert_eq!(help_items.len(), 2);
        match &help_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<CheckForUpdates>());
            }
            _ => panic!("expected check updates action item"),
        }
        match &help_items[1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ShowAbout>());
            }
            _ => panic!("expected about action item"),
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn help_menu_contains_cli_and_about_on_macos() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let help_items = &menus[HELP_MENU_INDEX].items;

        // 依次为检查更新、分隔符、安装/卸载命令行工具、分隔符、关于。
        assert_eq!(help_items.len(), 5);
        assert!(matches!(help_items[3], MenuItem::Separator));
        match &help_items[4] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ShowAbout>());
            }
            _ => panic!("expected about action item"),
        }
    }
}
