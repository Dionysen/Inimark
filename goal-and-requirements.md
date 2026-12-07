---
id: inimark
type: goal-and-requirements
status: draft
title: Inimark
references:
  - inimark-requirements
---

## Goal

Inimark 是一张安静的书桌：让人在本地、以所见即所得的方式认真写 Markdown，让结构从写作中长出来，并在需要时把同一套笔记发布成静态站。

> Edit as art. Think as a network. Publish as a page.

## Problem

多数 Markdown 工具逼人二选一：左右分栏预览打断句子，或知识库把写作埋进一堆 chrome。Inimark 从反面出发——**编辑面就是产品**。

## Audience

需要长时间写作、用双链与图谱组织想法、偶尔把库发布成手册/站点的个人作者与知识工作者。（未确认：是否还明确服务团队协作场景——当前实现与文档均指向单机个人使用。）

## Capabilities

详细可验收条目见 [`inimark-requirements`](rust/docs/requirements.md)。产品级能力收束为：

- **单一编辑面**：WYSIWYG 画布上写作；源码模式一键切换；不做左右分栏预览。
- **本地库**：打开文件夹为 vault；文件树、会话记忆、快速打开与导航历史。
- **知识网络**：`[[wikilinks]]` / 嵌入、出链回链、标签、库内搜索、书签、大纲、关系图谱。
- **外观与壳层**：明暗主题、字体与排版、双侧栏与设置窗、沉浸/专注/打字机。
- **导出与发布**：单文件 HTML / PDF / DOCX；库 → 静态站（配置、多语言、本地预览）。
- **AI 助手**（能力在需求表中）：多供应商流式对话、附带笔记上下文、读写工具与改动审查。
- **更新与平台**：检查/下载更新；桌面端分发。

## Non-goals

与 Web 版边界一致、明确不做：

- 插件市场
- Canvas 白板
- Daily notes / 模板
- 块引用 `[[note#^block-id]]`
- Dataview 式查询
- 站点全文搜索
- 标签搜索运算符（`tag:`）与标签图

## Principles

- **G-1 单一编辑面** — 所见即所得就是编辑面。
- **G-2 本地优先** — 数据在本机文件系统；网络只用于 AI 与更新。
- **G-3 零 Web 依赖（纯 Rust 主线）** — 界面、渲染、导出、发布由 Rust 完成，不嵌入 WebView。（用户确认：spec 主线为纯 Rust 重构，非在售 Tauri+TS 版。）
- **G-4 兼容既有库** — `.inimark/` 元数据、`publish.config.json`、双链语法保持可读。
- **G-5 数据安全** — 落盘走原子写。
- **G-6 壳层 UI 对齐 Web** — 侧栏 / tab / 工具栏 / 悬浮 chrome 尽量与 Web 同构；暂时简化须在 backlog 写明差异。
