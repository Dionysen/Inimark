---
id: inimark-core
type: module-design
status: draft
title: inimark-core 知识层
parent: inimark-architecture
---

## Responsibility

无 GUI 的知识库纯逻辑：vault 扫描、Obsidian 风格双链与嵌入解析及 `LinkIndex`、标签索引、由链接派生的图谱、库内搜索、书签与库会话、轻量 front matter。供 `inimark-rs`（及目标中的发布器 / CLI）复用同一套索引语义。

## Boundary

**拥有**

- 库相对路径约定（`/` 分隔）与 `.inimark` 元数据目录名常量。
- 笔记扩展名与「可打开但不进双链/标签/发布索引」的纯文本扩展名。
- 链接 / 标签 / 图谱 / 搜索 / 书签 / 会话的数据结构与更新 API。
- 笔记重命名/移动后的正文 `[[…]]` 改链计划与纯文本替换（不读写盘）。

**允许依赖**

- 纯逻辑与序列化（如 serde）；文件系统读取为扫描与搜索所需。

**禁止**

- 依赖 rgpui 或任何窗口 / 渲染框架。
- 直接写用户可见 UI 文案或主题。
- 成为文档正文编辑器（块模型、光标、布局属于 `inimark-rs`）。

## Invariants

- 重名笔记按名解析时偏好路径更浅者。
- 代码块与行内代码中的 `[[...]]` 不是双链；`[[note#heading]]` 的 `#` 不是标签。
- `rename_file` 须先取旧回链集合再重建，避免回链残留。
- 改链替换只动 wiki 链接目标名，保留 `!` / `#heading` / `|alias`；代码围栏内的 `[[…]]` 不改。
