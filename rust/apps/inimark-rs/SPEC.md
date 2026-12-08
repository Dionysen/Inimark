---
id: inimark-rs
type: module-design
status: draft
title: inimark-rs 应用壳与编辑器
parent: inimark-architecture
depends-on:
  - inimark-core
---

## Responsibility

纯 Rust 桌面应用入口：rgpui 窗口与菜单、块式 Markdown 编辑（由 rumark 迁入）、把 `inimark-core` 接到侧栏与工作区、单文件导出（HTML/PDF/DOCX）、主题 / i18n / 配置、更新检查与平台集成。

包名 `inimark`（二进制）；源码在 `rust/apps/inimark-rs`。

## Boundary

**允许依赖**

- `inimark-core` — 库扫描、链接/标签索引、搜索、书签、会话；UI 不得再实现一套平行索引。
- rgpui / rgpui-extra 及渲染相关 crate（ratex、mermaid-renderer、tree-sitter 等）— 仅本应用使用。

**禁止**

- 在 GUI 层持久化第二份链接/标签真相源。
- 依赖 WebView、TypeScript 包或仓库根下 Tauri 应用代码。
- 让 `inimark-core` 反向依赖本应用（分层由 architecture 约束）。

## Known gaps

- 壳层：沉浸式标题栏（仅编辑列）+ 侧栏顶栏同高收起/展开双位 + 底库坞已通；双侧栏与标签左右分配、双链左栏入口与刷新索引挂点仍缺；设置壳已对齐 Web 分区顺序与即时生效，但 Libraries / Publish / Graph / AI 仍为占位，导航拖宽与 Dev 分区未做。
- 库面板：打开库、树内新建、F2 重命名、废纸篓删除、拖拽移动与 ask/always/never 改链已通；多库列表切换/关闭/移除经底坞可用；树剪贴板与导航历史仍缺。
- 双链编辑态：自动补全、悬停预览、嵌入卡片未做；图谱仅有取数入口，无画布。
- 文档可靠性：可配置自动保存与活动文件外部改/删横幅已通；手动保存冲突确认（MIG-F-04）仍缺。
- AI、完整静态站页面生成不在本模块内完成（见 architecture Known gaps）。

## Decisions

- 主题真源是对齐 Web 的 Inimark 变量表（`--bg-primary`、`--radius` 等）：切换/导入时映射进 rgpui `Theme`，并刷新可切换的 `ThemeDimensions`；装饰性颜色/边距/圆角读变量，结构性布局字面量（如 `min_w(0)`）可保留。主题包格式为 `inimark-theme-pack` v2（`.inimark-theme.json`），旧 rgpui `ThemeSet` 导入时转换；缺字段合并内置默认。包内 `code` 段可忽略。
- 外观与主题编辑：偏好存 `appearance_mode`（light/dark/system）与成对 `light_theme_id`/`dark_theme_id`（旧单字段 `default_theme_id` 迁移进对应槽）；设置 Theme 页提供模式切换、主题卡片、内置 fork 后编辑自定义变量（色块+Hex / 尺寸文本、防抖预览、Save 落盘、Cancel 恢复）、自定义删除、v2 包导入导出。代码高亮主题与 System 外观变更监听仍延后；不做完整取色器。
- 设置窗口壳对齐 Web：左侧图标+标签导航约 220px（本轮不支持拖宽）、分区顺序与 Web 一致且 Export 仍独立保留、控件变更即时落盘（无 Cancel/Save）、可搜索现有字段；Libraries / Publish / Graph / AI 为本轮占位页；Dev 本轮隐藏。
- 设置即时生效：磁盘写入可在控件回调内同步完成；主题/键位/`refresh_windows` 必须 `cx.defer` 到当前副作用周期结束再跑，且即时路径不调用 `activate_window`，避免在 `on_input` 仍占用 App 可变借用时触发 hover/move 重入 panic。写盘后须立刻 `cx.notify()`（rgpui `Switch` 为受控组件，点击时会把内部 state 设回旧 `checked`，否则滑块看起来无法切换）。主题/键位未变时不重装 keybindings。
- 库条目删除优先系统废纸篓（`trash`），失败再永久删除；与 Web 永久删不同。
- 拖拽/重命名同名冲突与拖入自身子树一律拒绝并提示，不自动加后缀。
- 改链策略读 preferences `link_update_on_move`（默认 ask）；正文替换计划由 `inimark-core` 提供，IO/对话框留在本应用。
- 自动保存默认开启、延迟默认 900ms（夹紧 500ms–24h）；崩溃可恢复=写回真实文件，无独立 recovery 文件。
- 外部修改：未脏静默重载，脏则顶部横幅「重载/保留」；外部删除：横幅「关闭/另存为」。自动保存 quiet 写盘前 probe，磁盘已变则拦写并走修改横幅（手动 Ctrl+S 冲突对话框另计）。
- 左栏 chrome 对齐 Web：图标 Tab 为文件/搜索/书签/标签；Files 工具栏为新建笔记/文件夹、排序、定位、折叠展开；顶栏右侧收起侧栏，关侧栏时编辑区 TitleBar 左侧展开；底部库坞切换/添加/关闭/移除，旁路齿轮开偏好。双链暂不占左栏 Tab；排序模式仅会话内记忆。
- 壳层图标钮统一走 `components::tool_button`：26×26 ghost 方钮 + 14px 图标（对齐 Web `--shell-chrome-btn-size` / `0.875rem`）；覆盖侧栏 Tab/收起、Files/书签工具栏、搜索关闭、库坞齿轮、TitleBar 展开。不用 `Button::icon()`（强制为按钮×0.75≈19.5px）。顶栏本身仍用 `TITLE_BAR_HEIGHT`（34px）与编辑列 TitleBar 并排。对话框主按钮与带文案的库坞下拉不走此 helper。
- 沉浸式布局：`TitleBar` 只挂编辑列顶（与侧栏顶栏 `TITLE_BAR_HEIGHT` 并排）；背景用 `theme.background` 与编辑区同色；顶栏底边不分隔线（TitleBar 覆盖掉 rgpui 默认 `border_b_1`，侧栏顶栏亦不画底边）。不再绘制窗内 File/Edit（macOS 仍用原生菜单栏）。侧栏开时 macOS 编辑列左垫约 12px，避免与叠在侧栏上的红绿灯双重预留。
- 侧栏顶栏空白区具备标题栏拖窗：对齐 rgpui `TitleBar`（Windows `WindowControlArea::Drag` + 各平台 mousedown/move `start_window_move`；Linux/macOS 双击 zoom / titlebar_double_click）。顶栏按钮 hitbox 在上层，点击不被拖窗吞掉；侧栏顶栏底色仍跟侧栏 popover。
- 文首 YAML front matter 渲染为可编辑 `FrontMatter` 块（对齐 Web `<yaml-block>`），不是 Obsidian 键值表单；无闭合 `---` 仍为分隔线。
- 代码块语言输入：聚焦时叠在代码面板内容区右下角（零高度锚点 + absolute），不预留块外 padding，避免激活时把后续块挤下一行；可短暂盖住末行。与 Web（`position:fixed` 浮在块外下方）不同。
