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

- 壳层：沉浸式标题栏（仅编辑列）+ 侧栏顶栏同高收起/展开双位 + 底库坞已通；双侧栏与标签左右分配、双链左栏入口与刷新索引挂点仍缺；部分设置分区（库管理页 / 发布 / AI）待补。
- 库面板：打开库、树内新建、F2 重命名、废纸篓删除、拖拽移动与 ask/always/never 改链已通；多库列表切换/关闭/移除经底坞可用；树剪贴板与导航历史仍缺。
- 双链编辑态：自动补全、悬停预览、嵌入卡片未做；图谱仅有取数入口，无画布。
- 文档可靠性：可配置自动保存与活动文件外部改/删横幅已通；手动保存冲突确认（MIG-F-04）仍缺。
- AI、完整静态站页面生成不在本模块内完成（见 architecture Known gaps）。

## Decisions

- 库条目删除优先系统废纸篓（`trash`），失败再永久删除；与 Web 永久删不同。
- 拖拽/重命名同名冲突与拖入自身子树一律拒绝并提示，不自动加后缀。
- 改链策略读 preferences `link_update_on_move`（默认 ask）；正文替换计划由 `inimark-core` 提供，IO/对话框留在本应用。
- 自动保存默认开启、延迟默认 900ms（夹紧 500ms–24h）；崩溃可恢复=写回真实文件，无独立 recovery 文件。
- 外部修改：未脏静默重载，脏则顶部横幅「重载/保留」；外部删除：横幅「关闭/另存为」。自动保存 quiet 写盘前 probe，磁盘已变则拦写并走修改横幅（手动 Ctrl+S 冲突对话框另计）。
- 左栏 chrome 对齐 Web：图标 Tab 为文件/搜索/书签/标签；Files 工具栏为新建笔记/文件夹、排序、定位、折叠展开；顶栏右侧收起侧栏，关侧栏时编辑区 TitleBar 左侧展开；底部库坞切换/添加/关闭/移除，旁路齿轮开偏好。双链暂不占左栏 Tab；排序模式仅会话内记忆。
- 沉浸式布局：`TitleBar` 只挂编辑列顶（与侧栏顶栏 `TITLE_BAR_HEIGHT` 并排）；不再绘制窗内 File/Edit（macOS 仍用原生菜单栏）。侧栏开时 macOS 编辑列左垫约 12px，避免与叠在侧栏上的红绿灯双重预留。
- 文首 YAML front matter 渲染为可编辑 `FrontMatter` 块（对齐 Web `<yaml-block>`），不是 Obsidian 键值表单；无闭合 `---` 仍为分隔线。
