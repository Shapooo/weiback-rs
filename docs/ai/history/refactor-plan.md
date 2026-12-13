# 2026-12 架构重构记录（历史）

> 读这篇当：你想知道现在的分层、命令对象、`ConfigStore` 为什么长这样，
> 或怀疑某个"多余"的间接层是不是历史遗留。
> **不要按它改代码**：文中文件与行号对应重构前的代码，多数已不存在。
> 需要遵守的规则在 `AGENTS.md`（硬边界）与 `non-goals.md`（明确不做的事）。
> 原文 631 行，2026-12-13 精简归档，删掉了逐条核验证据、行号、代码块与收益预估。

## 起点：四类问题（重构前）

- **三组反向依赖**：配置 ↔ UI 组件 ↔ 桥接；通用图片组件 ↔ 卡片；侧边栏 ↔ 具体页面。
- **`BackendCommand` 上帝枚举**：27 个变体 + 27 个一字不差的转发方法 + 与之同构的 `TaskRequest`。
- **`TaskContext` 泄漏**：带 `task_id` / `task_manager` 的上下文进了 `Storage` 的 11 个方法。
- **防腐层只隔离身份**：UI 没碰 `Arc<Core>`，但仍在直接用微博 API 的 DTO（`Post` / `UrlStruct`）。

## 六个阶段做了什么

| 阶段 | 做了什么 | 留下的关键决定 |
|---|---|---|
| P0 清理 | 删死代码与过期注释、补 `.gitignore` | 别把"未做"写进注释，它会被实现追上 |
| P1 抽叶子 + 破三环 | 新建 `prefs` / `nav` / `runtime` 三个零依赖叶子；`AsyncImage` 移出 `post_card`；`image_loader` 改认 `ImageLoadObserver`；`rich_text` 改回调；`sidebar` 改收 `SidebarModel` | 依赖反转用回调 / trait，不用 `Global` 硬连 |
| P2 桥接收口 | 删除 `BackendCommand`，改 `BackendOp` 结构体 + `call<O>`；命令通道改有界；`catch_unwind` 监督；`ui_bridge` 从 `backend` 拆出 | 长任务统一成 `StartTask`；**事件通道保持无界** |
| P3 核心接口 | `Storage` 入参 `Arc<TaskContext>` → `&StoragePaths`；11 个长任务入口合成 `start_task` | 存储层不该知道"任务"这个概念 |
| P4 View 内聚 | `settings` / `explorer` / `failures` 按 状态·表单·渲染 拆开；测试 3 → 37 | 纯函数必须离开 `render` |
| P4b ConfigStore | 一次保存 = 一次写盘，先落盘再生效 | 不需要回滚：失败时磁盘、内存、`Core` 都没动 |
| P5 防腐 | `CardData` 取代 UI 里的 `Post` / `UrlStruct`，转换落在建卡时 | 上游改字段只改 `acl.rs` |

## 五个反直觉的选择（最容易被"重做一遍"）

1. **枚举整个删掉，不是收编成 17 个 op**——枚举本身就是那层多余透传。
2. **事件通道保持无界**——生产者是 `Core` 回调（不能阻塞），丢事件会让进度条停在半路；
   只把命令通道改成有界。
3. **状态栏不用 `watch`，复用 `BackendEvent`**——已有事件泵就是 tokio → UI 的通道，
   再养一条 `watch` 等于两份生命周期。
4. **页面表只放元数据**："页面 → 实体"留在 `app.rs` 的 `match`——内容构造必须出现具体
   `Entity<T>`，放进叶子会让叶子反向依赖组合根。
5. **`services/` 目录最终没建**，图片管线仍留在 `components/`——本轮价值在断环，
   大规模挪路径会淹没 diff。

## 没做的（理由见 `non-goals.md`）

拆 `Storage` 成 4 个 trait；`tools` 的 `migration` feature + `maintenance.rs`（临时 crate，
不给它开永久门）；把 24 处 `read_global` 改成构造注入（独立议题，配置读那一类已由
`ConfigStore` 消掉）。
