# Inimark 纯 Rust 迁移 Backlog

> **这份文档是「慢慢迁」的工作清单**：每条都是可单独交付的切片，带状态、依赖、验收标准与验证方式。
>
> - 产品能力总表：[`requirements.md`](./requirements.md)
> - 架构与阶段：[`architecture.md`](./architecture.md)
> - Web 证据：`apps/inimark/src/**`、`packages/**`、`docs/zh/**`
>
> 状态约定：`done` 已交付 · `partial` 数据/内核有了但 UI 或接线不齐 · `todo` 未开始 · `blocked` 等依赖 · `non-goal` 明确不做
>
> 优先级：`P0` 首版日常可写 · `P1` 知识库体验齐 · `P2` 发布 / AI / 收尾

---

## 0. 怎么用这份 backlog

1. **一次只挑一条 `todo`/`partial`**（或一组强依赖的 2–3 条），开分支做完就合并。
2. **验收不过不算交付**：表里的「验收」必须可观察；「验证」至少跑通其中一项。
3. **改完更新本文件状态**，并同步 `requirements.md` §15 进度表（小节级）与 `architecture.md` 阶段备注。
4. **Web 对照**：行为以现网帮助库 `docs/zh/**` + Web 实现为准；Rust 与 Web 故意不同时，在该条备注写清决策。
5. **公共验证基线**（任何交付后都要绿）：

```sh
cargo fmt --check
cargo clippy --workspace --all-targets
cargo test --workspace
cargo check -p inimark --no-default-features
```

### 统计（随文档维护）

| 状态 | 条数 | 含义 |
| --- | --- | --- |
| done | 20 | rumark 迁入 + core 索引 + 侧栏骨架 + 打开库 + 树内新建 + 多库坞 |
| partial | 24 | 有数据层或缺接线 / UI |
| todo | 54 | 尚未开始 |
| non-goal | 10 | 与 Web 边界一致，不迁（含表内 + §15） |
| **合计追踪** | **108** | 表内 `MIG-*` 行 |

---

## 1. Epic 总览（交付波次）

| 波次 | Epic | 目标一句话 | 建议优先 |
| --- | --- | --- | --- |
| W0 | 基线 | 工作区可编译测试、文档可对照 | **已完成** |
| W1 | 库与文件树 | 打开库、CRUD、会话恢复、改链 | P0 下一刀 |
| W2 | 双链编辑态 | `[[` 补全、悬停、点击跳转、嵌入卡片 | P1 |
| W3 | 图谱 UI | 力导向画布 + 设置项 | P1 |
| W4 | 外壳与设置对齐 | 双侧栏、标签分配、缺失设置分区 | P0/P1 |
| W5 | 文档可靠性 | 自动保存、外部修改横幅、保存冲突 | P0 |
| W6 | 发布 SSG | `inimark-ssg` 吃真库产出站点 | P2 |
| W7 | AI 助手 | `inimark-ai` + 审查条 | P2 |
| W8 | 收尾 | 删 Web、改发布仓、安装包 | P2 |

---

## 2. W0 基线（已完成，作对照锚点）

| ID | 标题 | 状态 | 优先级 | 验收 | 验证 |
| --- | --- | --- | --- | --- | --- |
| MIG-W0-01 | `rust/` workspace（inimark / core / ssg） | done | P0 | 三 crate 可 check/test | `cargo test --workspace` |
| MIG-W0-02 | rumark 编辑器内核迁入并改品牌 | done | P0 | 动作/主题/图标为 Inimark | 打开样张可编辑 |
| MIG-W0-03 | `inimark-core`：vault/wikilink/tag/graph/search/bookmark/session | done | P0 | 单元+集成测试绿 | `cargo test -p inimark-core` |
| MIG-W0-04 | 侧栏知识骨架：文件/搜索/标签/书签/双链 | done | P0 | 五档可切换；保存刷索引 | 手工开帮助库 |
| MIG-W0-05 | 需求与架构文档 | done | P0 | requirements + architecture 可读 | 打开 `rust/docs/*` |
| MIG-W0-06 | edition 2024 + Fenwick/`isolate_lowest_one` 兼容 | done | P0 | stable 工具链可编 | `cargo build -p inimark` |

---

## 3. 编辑器核心（多数已随 rumark，缺口单列）

> 对应 `requirements.md` §1。未列出的 E-* 视为 **done**（随内核迁入），这里只跟踪仍要对齐或回归的项。

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-E-01 | 块拖选回归（标题/列表/引用/Callout） | partial | P0 | — | 与近期 rumark 拖选行为一致；跨块拖选不丢锚点 | 手工对照 rumark；相关 editor 测试 | Web `packages/editor`；rumark CHANGELOG 近期拖选修复需确认是否都在树内 |
| MIG-E-02 | 查找替换全能力 | partial | P0 | — | 大小写/全词/正则/替换全部可用 | `Ctrl+F`/`H` 手工 + 既有测试 | |
| MIG-E-03 | 保存时格式化（CJK 空格、裁空白、末换行、压空行） | todo | P1 | MIG-F-02 | 设置开关生效；保存后 diff 符合规则 | 单测格式化函数 + 手工 | Web `document-format.ts` |
| MIG-E-04 | 脚注完整渲染 | partial | P2 | — | 定义与引用可跳转、预览可读 | 样张含脚注 | Web 路线图：插入有、渲染不齐 |
| MIG-E-05 | TOC 块 / 自动目录 | partial | P1 | — | 与 Web 一致的 TOC 语法可渲染可更新 | 样张 | `packages/editor` |
| MIG-E-06 | 图片查看器（点击放大） | todo | P1 | — | 点击图片弹层查看、缩放关闭 | 手工 | `image-viewer.ts` |
| MIG-E-07 | YAML front matter 渲染 | done | P0 | — | 文首 `---`…`---` 为可编辑 metadata 块（对齐 Web yaml-block）；无闭合仍为 HR | `cargo test -p inimark front_matter`；手工 | 非 Obsidian 属性表单；源码映射粗粒度 |

---

## 4. 文档与文件可靠性

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-F-01 | 打开/保存/另存/原子写/关闭保护 | done | P0 | — | 非 UTF-8 有提示；脏关闭确认 | 既有 persistence 测试 | |
| MIG-F-02 | 可配置自动保存 | done | P0 | — | 延迟 500ms–24h；崩溃后可恢复策略明确 | 改设置后改文档等待落盘 | Web Editor 自动保存；默认开/900ms；quiet 拦写 |
| MIG-F-03 | 外部修改检测横幅 | done | P0 | — | 未脏静默重载；脏则「重新加载/保留」 | 外部改文件触发 | 删除横幅「关闭/另存为」；notify + 获焦复核 |
| MIG-F-04 | 保存冲突确认 | todo | P0 | MIG-F-03 | 磁盘已变时不静默覆盖 | 手工竞态 | |
| MIG-F-05 | 最近文件菜单 + 启动打开上次 | partial | P0 | — | 菜单可重开；设置「打开上次」生效 | 手工 | |
| MIG-F-06 | Windows 文件关联（HKCU） | partial | P1 | — | 右键/默认应用引导可用 | Windows 手工 | `windows_integration.rs` |
| MIG-F-07 | `.txt` 纯文本笔记 | todo | P1 | MIG-V-03 | 可开可编；不进双链索引 | 手工 | |
| MIG-F-08 | Markdown ↔ 纯文本转换 | todo | P2 | MIG-F-07 | 改扩展名并处理内容策略 | 手工 | |

---

## 5. 库与文件树（W1 · P0 主战场）

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-V-01 | 「打开文件夹为库」入口 | done | P0 | — | 菜单/`Ctrl+Shift+O`/拖入目录；记住上次库 | 单元：`last-vault`/钉根/拖目录；手工开 `docs/zh` | 配置目录 `.last-vault`；`vault_root_pinned` |
| MIG-V-02 | 多库列表切换与移除 | done | P0 | MIG-V-01 | 库列表持久化；切换后会话隔离 | 单元：`libraries`；手工两库坞 | 设置页分区仍见 MIG-U-07；坞内可切换/添加/关闭/移除 |
| MIG-V-03 | 文件树过滤与排序 | partial | P0 | — | 只列 md/txt；跳过 `.` 与忽略目录；名称排序 | core vault 测试 + UI | |
| MIG-V-04 | 新建笔记 / 文件夹 | done | P0 | MIG-V-01 | Files 工具栏+文件夹右键；默认名+树内联改名；笔记改名后打开 | 单元：唯一名/目标目录/库根约束；手工 | Web `sidebar.ts`；Esc 保留默认名 |
| MIG-V-05 | 重命名（F2）+ 索引同步 | done | P0 | MIG-V-01 | 调 `KnowledgeState::rename_document`；书签/会话路径更新 | core rename 测试 + UI | 右键 / F2；重名冲突拒绝 |
| MIG-V-06 | 删除（确认） | done | P0 | MIG-V-01 | 确认框；索引与书签清理 | 手工 | 优先系统废纸篓，失败回落永久删 |
| MIG-V-07 | 拖拽移动文件/文件夹 | done | P0 | MIG-V-05 | 移动后相对路径与双链策略一致 | 手工 | 自树/重名拒绝；不自动加后缀 |
| MIG-V-08 | 树剪贴板 Ctrl+X/C/V | todo | P1 | MIG-V-07 | 树聚焦时剪贴板作用于文件 | 手工 | |
| MIG-V-09 | 定位当前文件 | partial | P0 | — | 打开文件后树揭示并展开父级 | 手工 | |
| MIG-V-10 | 改链策略 ask/always/never | done | P0 | MIG-V-05 | 重命名时按策略改写其它文件 `[[…]]` | core `link_rewrite` + UI ask 框 | 默认 ask；「以后总是更新」持久化 |
| MIG-V-11 | 快速打开（模糊文件名） | partial | P0 | — | 快捷键弹出；近期 + 模糊；回车打开 | core `quick_open` + UI | `quick-open/` |
| MIG-V-12 | 导航历史后退/前进 | todo | P0 | MIG-V-01 | 标题栏按钮在打开过的笔记间移动 | 手工 | `navigation-history.ts` |
| MIG-V-13 | 会话完整恢复 | partial | P0 | MIG-V-01 | 恢复当前文件、滚动/光标、源码模式、展开目录 | 重启应用 | `.inimark/session.json`；现只部分字段 |

---

## 6. 双链与知识网络（W2）

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-K-01 | 双链/嵌入解析与索引 | done | P1 | — | `[[…]]` / `![[…]]` / 别名 / `#标题` | core + help_vault 测试 | |
| MIG-K-02 | 出链/回链/坏链面板 | done | P1 | MIG-K-01 | 三段列表；点击跳转 | 侧栏「双链」 | |
| MIG-K-03 | 坏链编辑态样式 | todo | P1 | MIG-K-01 | 正文未解析链接虚线/醒目 | 手工 | 渲染层 |
| MIG-K-04 | `[[` 自动补全 | todo | P1 | MIG-K-01 | 过滤、键盘确认、无匹配可新建 | 手工 + 单测候选排序 | `wikilink/` |
| MIG-K-05 | 悬停预览卡片 | todo | P1 | MIG-K-01 | Ctrl+悬停或直接悬停（跟随设置） | 手工 | |
| MIG-K-06 | 点击导航 + `#标题` 定位 | partial | P1 | MIG-K-01 | 打开目标；锚点滚到标题 | 手工 | 面板已能开文件；正文内点击待接 |
| MIG-K-07 | `![[笔记]]` 嵌入卡片 | todo | P1 | MIG-K-01 | 卡片渲染；循环嵌入提示 | 样张 | |
| MIG-K-08 | 链接索引缓存文件 | todo | P2 | MIG-K-01 | `.inimark/link-index.json` 可重建 | 删缓存后重开 | Web `build-index.ts` |
| MIG-K-09 | 标签索引 + 面板 | done | P1 | — | 嵌套、频次、展开笔记、打开 | 侧栏「标签」 | |
| MIG-K-10 | 标签搜索运算符 `tag:` | non-goal | — | — | — | — | Web 路线图明确暂无 |

---

## 7. 关系图谱（W3）

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-R-01 | Graph 数据（局部/全库） | done | P1 | MIG-K-01 | `Graph::from_link_index` 边正确 | core graph 测试 | |
| MIG-R-02 | 图谱侧栏画布 | todo | P1 | MIG-R-01 | 局部/库级切换；节点可点开笔记 | 手工帮助库 | `sidebar/graph-*.ts` |
| MIG-R-03 | 力导向 + 拖节点/平移/缩放/适配 | todo | P1 | MIG-R-02 | 不重叠到可用；适配视图 | 手工 | |
| MIG-R-04 | 悬停高亮邻居 | todo | P1 | MIG-R-02 | 邻居亮、其余淡 | 手工 | |
| MIG-R-05 | 保存后就地更新不整图重排 | todo | P1 | MIG-R-02 | 改双链后位置稳定 | 手工 | |
| MIG-R-06 | 浮层模式 | todo | P2 | MIG-R-02 | 覆盖编辑区；切文件关闭 | 手工 | |
| MIG-R-07 | 图谱设置（物理/视觉） | todo | P1 | MIG-R-02 | 设置项即时生效；可恢复默认 | 手工 | `settings/graph-controls.ts` |
| MIG-R-08 | 颜色分组规则 | todo | P1 | MIG-R-07 | 路径/文件/标签/名称匹配；序可调 | 单测 match + UI | `graph/match.ts` |

---

## 8. 搜索 / 书签 / 大纲

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-S-01 | 库内搜索面板 | done | P1 | — | 文件名+内容；跳转 | 侧栏搜索 | |
| MIG-S-02 | 搜索选项与防抖/上限 | partial | P1 | MIG-S-01 | 大小写/全词；200ms 防抖；500 截断提示 | 手工大库 | |
| MIG-S-03 | 书签增删与持久化 | done | P1 | — | `.inimark/bookmarks.json` | 重启仍在 | |
| MIG-S-04 | 书签分组 | todo | P2 | MIG-S-03 | 分组管理与 Web 一致 | 手工 | Web bookmarks store |
| MIG-S-05 | 大纲面板 | done | P0 | — | 标题树点击跳转 | 右侧大纲 | rumark 已有 |

---

## 9. 界面外壳与设置（W4）

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-U-01 | 标题栏 / 状态栏 / 菜单 | done | P0 | — | 基本 chrome 可用；沉浸式 TitleBar 仅编辑列 | 手工收起/展开与居中标题 | 窗内 File/Edit 已去掉；macOS 仍用原生 `app_menu` |
| MIG-U-01a | 左栏图标 Tab + Files 工具栏 | done | P0 | — | Files/Search/Bookmarks/Tags 图标 Tab；新建/排序/定位/折叠展开；顶栏收起；底坞齿轮 | `cargo check -p inimark`；手工 | Links 暂退出左栏待重挂；刷新索引暂隐；U-02/U-03 仍 todo；齿轮迁库坞 |
| MIG-U-02 | 双侧栏容器 | todo | P0 | — | 左右可挂面板、可拖宽、可收起 | 手工 | `right-sidebar.ts` / tab-layout |
| MIG-U-03 | 侧栏标签分配（设置） | todo | P1 | MIG-U-02 | 文件/搜索/书签/标签/大纲/图谱可分左右 | 改设置即时 | Appearance |
| MIG-U-04 | 沉浸：自动隐藏标题栏/状态栏 | partial | P1 | — | 与设置一致 | 手工 | rumark 有部分 |
| MIG-U-05 | 专注 F8 / 打字机 F9 | partial | P0 | — | 快捷键与状态栏入口 | 手工 | |
| MIG-U-06 | 设置窗可搜索 | partial | P1 | — | 搜索命中各分区 | 手工 | |
| MIG-U-07 | Libraries 设置分区 | todo | P0 | MIG-V-02 | 管理多库 | 手工 | |
| MIG-U-08 | Publish 设置分区 | todo | P2 | MIG-P-01 | 站点名/输出/主题/预览入口 | 手工 | |
| MIG-U-09 | Images 设置分区（意图） | todo | P2 | — | UI 可配；未接线要标明 | 手工 | Web 亦未完成落盘 |
| MIG-U-10 | Graph 设置分区 | todo | P1 | MIG-R-07 | 同 MIG-R-07 | 手工 | |
| MIG-U-11 | AI 设置分区 | todo | P2 | MIG-A-01 | 供应商/模型/Key/思考强度 | 手工 | |
| MIG-U-12 | 快捷键重绑 | partial | P1 | — | 应用级动作可重绑并持久化 | 手工 | shortcut-kit |
| MIG-U-13 | 菜单密度 / 库栏自动隐藏 / 树图标 | todo | P2 | — | Appearance 项生效 | 手工 | |

---

## 10. 主题与外观

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-T-01 | 明暗 / 跟随系统 | done | P1 | — | 三档即时 | 手工 | rumark |
| MIG-T-02 | 内置代码主题对齐 Inimark 品牌 | partial | P1 | — | 主题 id/名无 rumark 残留 | 扫主题列表 | |
| MIG-T-03 | 主题包导入导出 | partial | P1 | — | `.inimark-theme.json` 往返 | 手工 | |
| MIG-T-04 | 编辑器/代码/界面字体与排版 | partial | P1 | — | 宽度/行距/缩进/首行缩进 | 手工 | |
| MIG-T-05 | i18n en + zh-CN 键集一致 | partial | P0 | — | 两包 key 集合相等；新 key 双语 | 脚本或测试 diff keys | 已有大量 knowledge_* |

---

## 11. 导出

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-X-01 | HTML / PDF / DOCX 导出 | done | P1 | — | 三种均可导出 | 既有 export 测试 | rumark |
| MIG-X-02 | 复制 HTML / Markdown | partial | P1 | — | 剪贴板内容正确 | 手工 | |
| MIG-X-03 | HTML 安全清洗 | partial | P1 | — | 无 script/on*/javascript: | 单测 | |

---

## 12. 发布静态站（W6 · P2）

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-P-01 | 读 `publish.config.json` | todo | P2 | — | 字段齐全；错误可读 | 单测 fixture | `publish/config.ts` + site-render |
| MIG-P-02 | Markdown→HTML 页面生成 | todo | P2 | MIG-P-01 | 导航树+正文+大纲 | 对 `docs/` 构建 diff 抽样 | `packages/site-render` |
| MIG-P-03 | 双链转相对链接 + baseHref | todo | P2 | MIG-P-02 | 帮助库内链可点 | 构建后打开 HTML | |
| MIG-P-04 | 多语言 locales + translationKey | todo | P2 | MIG-P-02 | 语言切换；缺译本回落 home | 构建 zh/en | |
| MIG-P-05 | 跳过规则与安全出路径 | todo | P2 | MIG-P-02 | 拒绝 `..`/绝对路径；跳过忽略目录 | 单测 | |
| MIG-P-06 | 资源拷贝 | todo | P2 | MIG-P-02 | 页内引用资源在输出中 | 手工 | |
| MIG-P-07 | 本地预览服务器 | partial | P2 | MIG-P-02 | 启停预览可浏览 | 手工；ssg preview 已有骨架 | `inimark-ssg` preview |
| MIG-P-08 | 发布面板 UI | todo | P2 | MIG-P-07 | 设置/侧栏可一键构建预览 | 手工 | `publish/panel.ts` |

---

## 13. AI 文档助手（W7 · P2）

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-A-01 | crate `inimark-ai` 供应商抽象 | todo | P2 | — | OpenAI 兼容/Anthropic/Gemini；SSE | 单元 mock 流 | `ai/providers/*` |
| MIG-A-02 | 模型目录与思考强度映射 | todo | P2 | MIG-A-01 | 按供应商过滤；档位映射正确 | 单测 catalog | `ai/catalog/*` |
| MIG-A-03 | API Key 本机安全存储 | todo | P2 | MIG-A-01 | 分供应商；不进同步配置 | 手工 | `ai/secrets.ts` |
| MIG-A-04 | 对话 UI + 流式渲染 + 取消 | todo | P2 | MIG-A-01 | 增量显示；可停 | 手工 | `ai/panel.ts` |
| MIG-A-05 | 附件（文件/文件夹/图片视觉） | todo | P2 | MIG-A-04 | 芯片显示；视觉模型可附图 | 手工 | |
| MIG-A-06 | 工具调用读写笔记 | todo | P2 | MIG-A-04 | 读库/写库工具可用 | 集成 | `ai/agent/*` |
| MIG-A-07 | 改动审查条（diff/保持/取消） | todo | P2 | MIG-A-06 | 与 Web 审查体验一致 | 手工 | `review-bar.ts` |
| MIG-A-08 | 每库对话历史（≤50） | todo | P2 | MIG-A-04 | 新建/切换/删除持久化 | 重启 | |
| MIG-A-09 | 系统代理 | todo | P2 | MIG-A-01 | 走系统代理可请求 | 手工 | |

---

## 14. 更新与收尾（W8）

| ID | 标题 | 状态 | 优先级 | 依赖 | 验收 | 验证 | Web / 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| MIG-N-01 | 更新检查/下载/安装流程 | partial | P2 | — | 流程在；发布仓改为真实 Inimark | 手工或 mock | 现 placeholder `launcher-rs/inimark` |
| MIG-N-02 | size profile 单文件分发 | todo | P2 | — | `cargo build --profile size` 产出可用 | CI/本地 | architecture 阶段 5 |
| MIG-N-03 | 删除 Web 栈（apps/inimark + packages + tauri） | todo | P2 | W1–W7 关键路径 done | 仓库不再依赖 Node/Tauri 跑主应用 | 目录删除 + CI 只编 rust | **最后做** |
| MIG-N-04 | 帮助库与发布管线切到 Rust 产物 | todo | P2 | MIG-P-04 | 官方站点由 rust SSG 构建 | 对比抽页 | |

---

## 15. 明确不做（non-goal）

| ID | 项 | 说明 |
| --- | --- | --- |
| MIG-NG-01 | 插件市场 | 产品定位 |
| MIG-NG-02 | Canvas | 路线图明确无 |
| MIG-NG-03 | Daily notes / Templates | 路线图明确无 |
| MIG-NG-04 | 块引用 `[[note#^id]]` | Web 亦未做 |
| MIG-NG-05 | Dataview 查询 | Web 亦未做 |
| MIG-NG-06 | 站点全文搜索 | Publish 扩展候选，非当前 |
| MIG-NG-07 | `tag:` 搜索运算符 | 路线图暂无 |
| MIG-NG-08 | 标签图 | 只有笔记关系图 |
| MIG-NG-09 | 云同步 / 协作 / 移动端 | 路线图明确无 |

---

## 16. 推荐的下一批（直接可开工）

按「可测可交付、解锁面最大」排序：

1. **MIG-U-02** 双侧栏（左栏 chrome 已齐，下一步挂右栏给大纲/图谱/AI）  
2. **MIG-F-04** 手动保存冲突确认（F-02/03 已落地，quiet 已拦写）  
3. **MIG-K-04 / K-06** `[[` 补全 + 正文点击跳转  
4. **MIG-V-08** 树剪贴板（下一档库面板）  
5. **MIG-R-02** 图谱画布最小可用（先局部视图 + 点击打开）  

每条建议的 PR 标题风格：`feat: …` / `fix: …`（与仓库现有 log 一致）。

---

## 17. 条目模板（新增时复制）

```md
| MIG-XX-00 | 一句话标题 | todo | P0/P1/P2 | 依赖 ID 或 — | 可观察的验收标准（Given/When/Then 亦可） | 自动化或手工步骤 | Web 路径或决策备注 |
```

验收写法要求：

- **可观察**：用户或测试能看到的结果，不写「实现 xxx 模块」。
- **可证伪**：写清失败长什么样。
- **尽量小**：一条 backlog ≈ 一个 PR；太大就拆。
