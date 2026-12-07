---
id: inimark-ssg
type: module-design
status: draft
title: inimark-ssg 静态站写盘与预览
parent: inimark-architecture
---

## Responsibility

静态站生成的**安全写盘与本地预览**：路径规范化、原子写出、资源拷贝、基于 axum 的预览服务器。目标是承接原 Web `site-render` 的页面生成，使发布与编辑器共用知识层链接语义。

## Boundary

**当前已承担**

- `write_site`：按请求写出站点文件与媒体拷贝计划，拒绝绝对路径与 `..` 逃逸。
- 预览服务器启停。

**目标承担（未完成）**

- Markdown → HTML、导航树、主题 CSS、多语言与 `baseHref`、双链转链——能力条目见 [`inimark-requirements`](../../docs/requirements.md) §11。

**允许依赖**

- HTTP / 文件系统工具（axum、tokio 等）。
- **目标**（代码尚未接线，故 frontmatter 暂无 `depends-on`）：`inimark-core`，导航与转链共用 `LinkIndex`。

**禁止**

- 依赖 rgpui / 应用壳。
- 在未规范化的路径上写盘。

## Known gaps

- **发布仍跨语言**：完整 HTML 模板与主题打包仍主要在 Web `packages/site-render`；本 crate 的页面生成迁入未完成。（用户确认）
- 与仓库根目录 Tauri 用 `crates/inimark-ssg` 是平行实现线；本 SPEC 只约束 `rust/crates/inimark-ssg`。
