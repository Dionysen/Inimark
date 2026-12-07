# Inimark 纯 Rust 重构：架构与迁移路线

> 目标：把现有 Inimark（Tauri 2 + TypeScript + ProseMirror）重构为 **完全脱离 Web/WebView**
> 的原生 Rust 桌面应用。编辑器核心直接复用 rumark 的块式实现。

---

## 1. 现状与瓶颈

| 层 | 现状 | 代价 |
| --- | --- | --- |
| 界面 | Tauri WebView + TypeScript，约 8.3 万行 TS | 启动慢、内存高（两个运行时）、事件跨语言边界 |
| 编辑器 | ProseMirror + CodeMirror + markdown-it + KaTeX + Mermaid（JS） | 大文档逐帧布局受 GC 影响，排版精度不可控 |
| 知识层 | 纯 TS，链接 / 标签 / 图谱 / 搜索各自一套内存 Map | 索引与渲染分属两个世界，保存后要手动刷新 |
| 发布 | `inimark-ssg`（Rust）＋ `site-render`（TS 生成 HTML） | SSG 只写盘；页面生成仍在 JS |
| AI | Tauri 命令 + TS 流式解析 | 无法被纯 Rust UI 复用 |

**结论**：编辑器与知识层必须下沉到 Rust，发布器的 HTML 生成也要进 Rust。

---

## 2. 目标架构

```
apps/inimark-rs           二进制 crate（rgpui 原生窗口）
  main.rs / app_menu.rs / config / i18n / theme
  editor/         块式文档模型、选择、撤销、查找、表格
  components/     块渲染、行内解析、高亮、公式、Mermaid
  export/         HTML / PDF / DOCX

crates/inimark-core       纯逻辑，无 GUI 依赖
  vault / wikilink / tag / graph / search / bookmark / session / frontmatter

crates/inimark-ssg        静态站生成与本地预览
  write（路径规范化 + 原子写 + 资源拷贝）/ preview（axum）
```

### 分层规则

| 规则 | 说明 |
| --- | --- |
| core 不认识 GUI | `inimark-core` 不依赖 rgpui，可单独测试，不受窗口生命周期影响 |
| 路径统一 | 跨 crate 一律传 `/` 分隔的库内相对路径，只在读写磁盘时转绝对路径 |
| 索引唯一来源 | 图谱 / 出链回链 / 发布导航都从 `LinkIndex` 派生 |
| 写盘唯一入口 | 文档、配置、元数据都走原子写（临时文件 → sync → rename） |
| 文案唯一来源 | 用户可见字符串全部进 i18n 包，两语言键集一致 |

---

## 3. Web 版到 Rust 的映射

| Web 版（TS） | Rust 目标 | 状态 |
| --- | --- | --- |
| `packages/editor/src/**`（ProseMirror） | `apps/inimark-rs/src/{editor,components}` | 已迁入 |
| `packages/editor/src/tag-parse.ts` | `inimark-core::tag` | 已实现 |
| `apps/inimark/src/wikilink/*` | `inimark-core::wikilink` | 已实现 |
| `apps/inimark/src/tags/*` | `inimark-core::tag::TagIndex` | 已实现 |
| `apps/inimark/src/graph/*` | `inimark-core::graph` | 已实现 |
| `apps/inimark/src/sidebar/vault-search.ts` | `inimark-core::search` | 已实现 |
| `apps/inimark/src/bookmarks/store.ts` | `inimark-core::bookmark` | 已实现 |
| `apps/inimark/src/workspace/*` | `inimark-core::session` | 已实现 |
| `apps/inimark/src/editor/find-bar.ts` | `editor::find`（rumark 已有） | 已具备 |
| `apps/inimark/src/editor/context-menu.ts` | `editor::context_menu` | 已具备 |
| `apps/inimark/src/export/*` | `export::{html,pdf,docx}` | 已具备 |
| `packages/site-render/src/*` | `inimark-ssg` | 待建 |
| `apps/inimark/src/ai/**` | `crates/inimark-ai` | 待建 |
| `apps/inimark/src/sidebar/**` | 侧栏面板 | 待建 |
| `apps/inimark/src-tauri/src/commands/*` | 随 WebView 一起删除 | 不再必需 |

---

## 4. 分阶段落地

可交付切片与勾选状态见 [`migration-backlog.md`](./migration-backlog.md)（按 W0–W8 波次）。
阶段只描述架构顺序；**是否开工 / 是否完成以 backlog 条目为准**。

### 阶段 0：骨架与需求基线（本次完成）

- 建立 `rust/` 工作区：`apps/inimark-rs`、`crates/inimark-core`、`crates/inimark-ssg`。
- 编辑器核心从 rumark 整体迁入，品牌与标识改为 Inimark：动作命名空间 `inimark::*`、
  主题 id `inimark` / `inimark-light`、应用标识 `com.inimark.app`、更新源与图标资源同步替换。
- `inimark-core` 完成库、双链、标签、图谱、搜索、书签、会话七个模块，带单元与集成测试。
- 文档：`requirements.md` + 本文件。

**验收**：`cargo test -p inimark-core` 全绿；`cargo check -p inimark` 通过。

**已达成（实测）**：`cargo test --workspace` 1137 passed / 0 failed；
`cargo clippy --workspace --all-targets` 0 warning；`cargo fmt --all --check` 干净；
`cargo build -p inimark` 产出 `target/debug/inimark.exe`（debug 69MB），
带样张启动后进程存活、窗口正常创建。

编辑器内核里两处上游依赖已就地修正（rumark 依赖 nightly）：

| 位置 | 问题 | 处理 |
| --- | --- |
| `editor/window_layout.rs` | `usize::isolate_lowest_one` 尚未稳定 | 手写 `value & value.wrapping_neg()` |
| `editor/persistence.rs` | 事件流闭包隐式捕获生命周期 | 显式标注 `'b` 绑定 `base_dir` |

另：`docs/render-sample.md` 等样张必须放在 **`apps/inimark-rs/docs/`** 下，
因为 `include_str!("../../docs/…")` 从 `src/` 起算，测试期间缺文件会直接编译失败。

#### 阶段 0.5：知识层接入侧栏（本次完成）

`apps/inimark-rs/src/editor/knowledge.rs` 把 `inimark-core` 接到工作区：

- 侧栏顶部改为标签栏：文件 / 搜索 / 标签 / 书签 / 双链，五档切换；
- 打开文件所在的库根目录时建索引（`Vault::rescan` + `LinkIndex` + `TagIndex`）；
- 保存成功后只重算当前笔记的出链与标签，不重扫整库；
- 标签面板：嵌套标签按层级缩进，点标签展开其下笔记，再点打开；带频次排序切换；
- 书签面板：一件收藏/取消，列表点开即跳；落 `.inimark/bookmarks.json`；
- 双链面板：出链 / 回链 / 未解析三段，点击跳转；
- 会话落 `.inimark/session.json`（当前文件、最近打开、展开目录）。

#### 本轮修复的真 bug

| 问题 | 影响 | 修正 |
| --- | --- | --- |
| `Vault::open` 对不存在的根目录返回空库 | UI 会把错误路径当成“空库”展示，用户得不到任何提示 | 先 `metadata` 检查根目录；不存在或不是目录直接报 `io::Error`（子目录权限问题仍忽略） |
| `knowledge.rs` 测试用 `use super::*` | 把 `rgpui::*` 的 `test` 属性宏带入，`#[test]` 被解析成异步测试宏，递归爆掉 | 测试模块改为显式导入 `KnowledgeState`，并移到文件末尾 |

**尚未接线**（已知缺口，阶段 1 继续）：通用 F2 重命名、删除、拖拽；图谱面板尚未画布化（目前只有 `knowledge_graph()`
取数入口）；双链自动补全与悬停预览未做。

#### 阶段 1 进展：打开文件夹为库（MIG-V-01）

- 菜单「打开文件夹」+ `Ctrl+Shift+O` + 拖入纯目录 → `Editor::open_vault_folder`；
- `vault_root_pinned` 钉住库根，不被「当前文件父目录」启发式冲掉；开库只开左侧工作区，正文不动；
- 上次库根落配置目录 `.last-vault`；启动（含命令行开文件）对首窗恢复库根+侧栏。

#### 阶段 1 进展：树内新建（MIG-V-04）

- Files 工具栏「新建笔记 / 新建文件夹」+ 文件夹右键「添加」；目标目录按选中项推断（同 Web）；
- 默认唯一名落盘后树内联改名；笔记改名（或 Esc 保留默认名）后再打开；空 `.md`；
- 新建后刷新父目录子项并增量登记索引（`register_new_document` / `rename_document`）。

### 阶段 1：窗口外壳与库面板（P0）

壳层对齐原则见 `requirements.md` **G-6**：侧边栏、tab、tab 内工具栏、悬浮 chrome 尽量与 Web 同构，不另起信息架构。

1. 在 `editor/workspace.rs` 基础上扩展为库面板：用 `inimark-core::Vault` 扫描，用 `VaultSession` 读写会话。（打开库入口已完成）
2. 双侧栏标签容器（左右可配）、状态栏、标题栏菜单；Files 等 tab 补齐与 Web 对应的工具栏按钮。
3. 文件树操作：新建（已完成）/ 重命名 / 删除 / 拖拽，接 `LinkIndex::rename_file` 与 `TagIndex::rename_file`。

**验收**：能打开真实库、浏览与编辑、重开后会话恢复。

### 阶段 2：知识网络面板（P1）

1. 双链自动补全、悬停预览、点击导航。
2. 图谱面板（力导向 + 颜色分组），数据直接吃 `Graph`。
3. 搜索面板、书签面板、标签面板。

**验收**：用仓库 `docs/` 帮助库打开，双链 / 回链 / 图谱 / 搜索全部可用。

### 阶段 3：发布器纯 Rust 化（P2）

1. 把 `site-render` 的模板生成搬进 `inimark-ssg`：Markdown → HTML + 导航树 + 主题 CSS。
2. 多语言、`baseHref`、双链转链、资源拷贝。
3. 预览服务器沿用现有 `axum` 实现。

**验收**：同一份 `docs/` 能构建出与线上一致的静态站。

### 阶段 4：AI 助手（P2）

1. 新建 `crates/inimark-ai`：供应商抽象（OpenAI 兼容 / Anthropic / Gemini）、SSE 流、模型目录、思考强度映射。
2. 工具链：读笔记 / 写笔记（走审查条与原子写）。
3. 对话历史落 `.inimark/ai-chat.json`。

### 阶段 5：收尾

- 删除 `apps/inimark/`、`packages/`、`apps/inimark/src-tauri/`。
- 发布流程改为 `cargo build --profile size` + 安装包脚本。

---

## 5. 关键设计决定

### 5.1 为何直接搬 rumark 而不重写编辑器

块式编辑器的难点不在 UI，而在：光标与选择在块树上的映射、增量派生缓存与逐帧重排、
Markdown 序列化的往返一致性（「打开 → 不动 → 保存」必须字节等价）。
这些已在 rumark 中用上千个测试堆出来，重写等于把坑重踩一遍。

### 5.2 为何知识层单独成 crate

链接、标签、图谱、搜索本质是「文件集合 → 索引」的纯函数，与窗口无关。独立成 crate 后：
测试不需要创建窗口，秒级跑完；发布器复用同一份链接解析，保证站点导航与编辑器一致；
将来做 CLI（`inimark build`）时不用拖入 GUI 依赖。

### 5.3 兼容策略

`.inimark/` 下 JSON 字段保持 camelCase，与 Web 版一致；双链与标签语法不变；
`publish.config.json` 字段不变。迁移期间两个版本可以来回打开同一个库。

### 5.4 已识别的坑

| 坑 | 处理 |
| --- | --- |
| Windows 主线程默认 1MB 栈，深文档滚动会溢出 | `.cargo/config.toml` 设 `/STACK:4194304` |
| 小写化会改变字节长度（`İ`） | 搜索用小写折叠 + 原字符区间映射 |
| 代码块里的 `[[...]]` 不是双链 | 解析器识别行内代码与围栏 |
| `[[note#heading]]` 的 `#` 不是标签 | 先标记双链区间再扫标签 |
| 重名笔记 | 按名解析时偏好路径更浅的那个 |
| 重命名后回链残留 | `rename_file` 先取出旧回链集合再重建 |

---

## 6. 目录约定

```
rust/
├── Cargo.toml                 工作区根（只放 profile 与共享依赖）
├── .cargo/config.toml         Windows 主线程栈 4MB
├── apps/inimark-rs/           可执行程序（build.rs + assets + src）
├── crates/inimark-core/       知识层
├── crates/inimark-ssg/        静态站生成器
└── docs/
    ├── requirements.md        需求清单
    ├── architecture.md        本文件
    └── samples/               渲染回归样张
```
