---
id: inimark-architecture
type: architecture-design
status: draft
title: Inimark 纯 Rust 架构
parent: inimark
references:
  - inimark-requirements
---

## Drivers

- 在售实现是 Tauri 2 + TypeScript + ProseMirror（WebView），启动与内存成本高，编辑器与知识索引分属两个运行时。
- 产品主线定为**纯 Rust 桌面应用**（rgpui），知识层与发布器下沉到可独立测试的 crate。
- 必须继续打开既有本地库：`.inimark/`、双链语法、`publish.config.json` 与 Web 版互通。

仓库仍含 Web 版（`apps/inimark`、`packages/*`、根目录 `crates/*`）作为行为对照与迁移证据；**本 graph 不以 Web 拓扑为现行架构**。

## Topology

工作区根：`rust/`。

```
rust/apps/inimark-rs     可执行应用：窗口壳、块式编辑器、导出、主题/i18n、更新
rust/crates/inimark-core 纯逻辑知识层：vault / wikilink / tag / graph / search / bookmark / session
rust/crates/inimark-ssg  静态站写盘与本地预览（axum）
```

依赖方向（只允许向下）：

```
inimark-rs ──depends-on──▶ inimark-core
inimark-ssg                （当前无 crate 依赖 core；目标在页面生成迁入后 depends-on inimark-core，共用 LinkIndex）
```

`inimark-core` **不依赖** GUI（rgpui）。Web 版与根目录 `crates/inimark-ssg`（Tauri 侧写盘）不是本架构的模块节点。

## Decisions

### 直接迁入 rumark 块式编辑器，而不是重写

光标/选择在块树上的映射、增量布局与 Markdown 往返一致性已由 rumark 大量测试托住；重写等于重踩坑。品牌与动作命名空间改为 Inimark。

### 知识层单独成 crate

链接、标签、图谱、搜索是「文件集合 → 索引」的纯函数，与窗口无关：可无 GUI 测试；发布器将来复用同一套链接解析；CLI 不必拖入 GUI。

### 库元数据兼容 Web

`.inimark/` 下 JSON 保持 camelCase；双链与标签语法不变；迁移期间两版本可打开同一库。

### 路径约定

跨 crate 一律传 `/` 分隔的**库内相对路径**，只在读写磁盘时转绝对路径。

## Invariants

- **core 不认识 GUI** — `inimark-core` 不依赖 rgpui。
- **索引唯一来源** — 图谱 / 出链回链 /（目标）发布导航都从 `LinkIndex` 派生。
- **写盘唯一入口** — 文档与配置走原子写（临时文件 → sync → rename）。
- **文案唯一来源** — 用户可见字符串进 i18n，两语言键集一致。
- **能力对齐** — 用户可见行为以 [`inimark-requirements`](rust/docs/requirements.md) 为对照；与 Web 故意不同须在 backlog 写明。

## Known gaps

（用户确认写入）

- **Rust UI 未齐**：双链补全与悬停、图谱画布、双侧栏与部分设置分区仍 partial/todo；库树 CRUD/改链、自动保存与外部横幅、左栏图标 Tab/Files 工具栏已落地（树剪贴板、手动保存冲突、双链左栏入口重挂仍缺）。
- **发布仍跨语言**：完整页面 HTML 生成仍主要在 Web 的 `packages/site-render`；`rust/crates/inimark-ssg` 当前侧重写盘与预览，页面生成迁入未完成。
- **双编辑器内核**：Web 为 ProseMirror（typora-web 衍生），Rust 为 rumark 块式内核；对齐靠需求表而非同一实现。
- **AI 未进 Rust**：Web 已有助手；`crates/inimark-ai`（目标）尚未建立。

## Out of scope

- 本文件不描述 Tauri/TS 包图或 `@dionysen/*` 共享壳（那是在售 Web 实现细节）。
- 迁移勾选与波次属于 `rust/docs/migration-backlog.md`（施工清单，不是 spec 节点）。
