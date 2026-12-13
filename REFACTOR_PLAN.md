# 架构复核与重构方案

> 对象：`gpui-app`（重构前 8.7k 行）+ `weiback` 存储层接口。
> 方法：逐条对着源码核验 `aa.md` 的结论，剔除误报，再按"根因"而非"症状"给方案。
> 原则：**依赖单向、叶子模块、组合根、单一真相、面向接口而非实体、生成而非重复**。

> ## ⚠️ 这是历史文档，不是当前架构说明书
>
> P0–P5 已全部落地，代码在之后又向前走了很远。以下内容**不代表现状**：
>
> - **§1 的 `file:line` 证据**（`backend.rs:50-160`、`config.rs:24` …）指向重构前的文件，
>   其中 `gpui-app/src/backend.rs` 已拆成 `backend/` 目录，行号全部失效；
> - **§0 / §7 的体量数字**（8.7k 行、`backend.rs` 758 → 260 行）是重构前后的对比，
>   当前 `gpui-app` 约 11.9k 行；
> - **§8「与 `player` 分支的合并成本」整节失效**——`player` 已合入，当前工作分支就是 `player`；
> - §1.1 ⑪ 关于 workspace 成员的判断已被事实推翻（见该条）。
>
> 当前架构请以 `AGENTS.md` 为准；本文件的价值在"为什么这样做"的取舍记录（§2 根因、§3.2 四条硬规则、
> §6 明确不做的事），这些仍然有效。

---

## 0. 结论摘要

`aa.md` 的**方向判断正确，证据基本准确**：三组反向依赖、`BackendCommand` 膨胀、`TaskContext` 泄漏进存储层、UI 直接吃 API DTO，全都真实存在。

但有 4 处需要修正（详见 §1）：

| 项 | aa.md 的说法 | 实际情况 |
|---|---|---|
| `.env` / `session.json` 未忽略 | "可能是登录凭据，务必处理" | **当前工作树里两个文件都不存在**（今天早些时候从 stash 恢复到工作树后已被移除），所以不是当前的泄露点；但 `.gitignore` 确实没覆盖它们，建议预防性加规则 |
| `read_global` 处数 | 25 处 | **22 处** |
| `#[test]` 标记数 | 7 处 | **3 个测试、2 个模块**（结论"测试几乎为零"依然成立） |
| `sidebar_collapsed` | 死代码，建议删 | **运行时是活的**（`app.rs:221`），只有 `UiConfig` 里那个字段是死的——问题是"没持久化"，不是"没用" |

此外，aa.md 漏了一个更关键的错位：**`backend.rs` 不只是传输层，它还装着 UI 策略**——通知弹窗、淡出 ticker、事件上屏、`Window` 操作（`backend.rs:608-758`，共 150 行）。这让"后端桥接"同时依赖 `weiback`、`task_monitor`、`thumb_disk`、GPUI `Window`，是它无法被单独理解和测试的根因。

**修复策略**：不做大重写，做 6 个可独立合并的阶段（P0→P5）。P0/P1 是零行为变更的搬移与破环，风险最低收益最高；P2/P3 是接口收口；P4/P5 是内聚与防腐。每阶段都有可自动化的验收条件。

---

## 1. 逐条核验

图例：✅ 成立 ｜ ⚠️ 成立但描述有偏差 ｜ ❌ 不成立

### 1.1 P0 类（结构性问题）

**① 三组依赖环 —— ✅ 全部成立**

| 环 | 证据 | 结论 |
|---|---|---|
| 配置 ↔ UI 组件 ↔ 桥接 | `config.rs:24` → `components::thumb_disk`；`thumb_disk.rs:29` → `backend::tokio_handle`；`backend.rs:36` → `thumb_disk` | 三点成环，最底层配置依赖 UI 组件 |
| 通用组件 ↔ 卡片 | `image_loader.rs:30` → `post_card::{AsyncImage, PostCardView}`；`image_loader.rs:54` `Waiter.owner: Option<WeakEntity<PostCardView>>`；`async_image.rs:15` 反向 → `image_loader`；`rich_text.rs:23` 持有 `Entity<PostCardView>` 并直调 `PostCardView::fire_on_image`（`:275`） | "通用图片中枢"实际只服务卡片 |
| 侧边栏 ↔ 具体页面 | `sidebar.rs:15` → `crate::app::{NavPage, WeibackApp}`；`sidebar.rs:35` `app.failures().read(cx).count()` 读取另一 View 内部计数 | 徽标数穿过组合根 |

**② `BackendCommand` 上帝枚举 —— ✅ 成立，数字准确**
- `backend.rs:50-160` 确为 **27** 个变体（注释"26 个"已过期）。
- `backend.rs:194-306` **27** 个一字不差的转发方法。
- 11 个长任务各自再包一层 `TaskRequest`（`core/task.rs:31-54` 确为 11 个变体）。
- 运行时问题同样成立：`backend.rs:516` 无界通道、`:355` 单循环串行 `await`、无超时、`BackendStatus` 只在 `init_backend` 赋值一次（`:592`）——actor panic 后状态栏仍显示"已连接"。
- `wait_session_ready`（`:361,365`）确实把"会话相关命令之后的所有命令"堵在队列里。

**③ `TaskContext` 泄漏进存储层 —— ✅ 成立，但比描述的更容易修**

`storage.rs` 的 `Storage` trait 共 **32** 个方法（aa.md 准确），其中 11 个要求 `Arc<TaskContext>`。

关键补充证据：**存储层只用了 `ctx.config.picture_path()` / `ctx.config.video_path()`**，`ctx.task_id` 与 `ctx.task_manager` 在 `weiback/src/storage*` 里**零引用**（`grep -rn "ctx.task_id\|ctx.task_manager" weiback/src/storage*` 为空）。

> 这意味着修复不是"重新设计存储层接口"，而是**把参数换成它真正需要的东西**：`&StoragePaths`。改动机械、可编译期兜底。

`tools` 后门也成立：`tools/Cargo.toml` 开 `weiback = { features = ["internal-models"] }`，`tools/src/upgrader.rs:18-19` 直接 `use weiback::internals::storage_internal::{post::save_post, user::save_user}`。

**④ 防腐层只隔离身份 —— ✅ 成立**
- UI 对 `weiback` 的导入面共 27 类，其中模型类：`models::Post`（1 处，`post_card/model.rs:7`）、`models::User`（3 处）、`models::UrlStruct`（2 处）、`models::PictureDefinition`（1 处）。
- 还直取 `utils::pic_url_to_id`（`user_selector.rs:29`）和 5 个正则常量（`rich_text.rs:21`）。
- `PostInfo { post: Post, ... }`（`core/task.rs:210`）把 DTO 直接暴露给渲染层。

> 成本评估：卡片只用到 `info.post` 的 **9 处**字段（`mod.rs`）+ 3 处（`model.rs`）。所以 `CardData` 防腐层是**小而值**的，不是大工程。

### 1.2 P1 类（接口与配置）

**⑤ 配置有两份真相 —— ✅ 成立**
- `UiConfig` 三字段（`config.rs:36-43`）↔ `ThumbCacheSettings`（`thumb_disk.rs:34-38`）手工 `From` 互转。
- 运行时两份存储：GPUI `Global`（`backend.rs:542`）+ 进程静态 `RwLock`（`thumb_disk.rs:62`）。设置页读 Global（`settings/mod.rs:73` `try_global`），实际 IO 读静态（`thumb_disk.rs:90`）。
- 一次保存发两条命令（`settings/mod.rs:296-301`：`set_config` 后 `set_thumb_cache`），每条都 `load()` 全量 → 改 → 全量写回（`config.rs:211-231`），两次重写整文件。
- `SetConfig` 先 `core.apply_config` 后写盘，写盘失败不回滚（`backend.rs:446-447`）。

**⑥ View 职责混装 —— ✅ 成立**
`explorer/mod.rs` 953 行 / `settings/mod.rs` 798 行 / `failures.rs` 526 行，网络、校验、状态机、渲染同文件。
`ops.rs` 拆分只搬走 `execute_query` + `CollectedFilters`，但仍直接写 `mod.rs` 的 `pub(crate) busy`（`ops.rs:55,99,124`），是隐式约定而非接口。

**⑦ `NavPage` 平行表 —— ⚠️ 成立，实际是 6 张不是 5 张**
`title()`(`:52`)、`page_title()`(`:67`)、`route()`(`:82`)、`all()`(`:36`) 在 `app.rs`，`icon()` 在 `sidebar.rs:17`，渲染 match 在 `app.rs:230-237`。
`route()` 确实只被一条 debug 日志使用（`app.rs:126`）。

**⑧ 错误分类塌缩 —— ✅ 成立**
`from_sync`（`backend.rs:485-488`）把配置写盘失败包成 `InconsistentTask`，而 `Error::ConfigError` 就在 `error.rs` 里。
`TaskErrorType` 只有 `DownloadMedia`（`task_manager.rs:72-75`），所以取消收藏失败也被 UI 统一报成"媒体下载失败"（`backend.rs:678-683` 硬编码标题）。

**⑨ 测试 —— ⚠️ 数字不准，结论成立**
实测：`failures.rs:499,507` + `thumb_disk.rs:358`，共 **3 个 `#[test]`**，无属性标记 7 处之说。
`tokenize`（`rich_text`）、`model.rs` 的全部纯函数、质量映射、`TaskMonitor` 状态机均无测试。

**⑩ 死代码清单 —— 部分偏差**
- `NavPage::route()`：✅ 死（仅 1 处 debug 用）。
- `UiConfig::sidebar_collapsed`：⚠️ 字段死，运行时状态活。真正的问题是"折叠状态不持久化"。
- `APP_CONFIG_VERSION`：✅ 空壳（写进文件但全代码无分支读取）。
- `adv_dev_path`：✅ 死 UI——输入框渲染了（`settings/mod.rs:621`），但 `collect_config` 不收集，而后端 `Config::dev_mode_out_dir` 字段是存在的（`config.rs:100`）。接上只需 3 行。
- `.env` / `session.json`：❌ 当前不存在，非现存风险（`.gitignore` 仍未覆盖，建议预防性加）。

**⑪ 文档漂移（aa.md 未提）**
`AGENTS.md` 声明 workspace members 含 `weiback-player`，实际 `Cargo.toml` 只有 `weiback, tools, gpui-app`，且目录不存在。

但这**不是文档写错，而是分支分叉**：`AGENTS.md` 描述的是 `player` 分支的状态（livephoto 内核已在那边落地），当前 `gpui` 分支是重构基线，player 的提交在 `player` 分支上等待 rebase 回来。所以本条真实影响是**后续合并成本**，见 §8。

> **已解决（2026-12-12）**：`weiback-player` 现在是正式 workspace 成员，分支也已合并；`AGENTS.md` 的描述是对的，本条与 §8 一并作废。

---

## 2. 根因归纳

8 个症状，3 个根因：

1. **"通用"模块其实带主子**：`image_loader`、`rich_text`、`sidebar` 名字上是通用组件，实现上却直连具体 View 实体。→ 用**回调/ trait 反转依赖**。
2. **没有叶子层**：`UiConfig`、`ThumbCacheSettings`、`tokio_handle`、`NavPage` 这些"纯数据/纯句柄"被塞进了有依赖的模块里（`config`、`backend`、`app`），导致人人互相 import。→ 抽**叶子模块**。
3. **一层透传被当成接口**：`BackendCommand` + `BackendClient` + `TaskRequest` 三层同构枚举；`app.rs` 的 6 张 `NavPage` 表；`ops.rs` 的 `pub(crate)` 字段。→ **生成或表驱动**，让"加一个功能"只改一处。

aw.md 里"AI 补代码用 Global / pub(crate) / wrapper 抹平编译错误"的判断是对的，具体表现就是上面第 2、3 条。

---

## 3. 目标架构

### 3.1 分层

```
L5  main.rs / app.rs            组合根：唯一允许 import 所有人
      │
L4  views/*                    页面：组合组件 + 页面状态
      │
L3  components/*               可复用 UI：post_card / lightbox / task_monitor / user_selector
      │        └── 只通过「回调 + 数据模型」与页面交互，不 import app、不 import 具体 View
      │
L2  services/*                 无 UI 状态的领域服务：image_pipeline(loader+cache+disk) / acl
      │        └── 只依赖 L1 的 client + L0
      │
L1  backend/* (transport)      命令对象 + 事件流 + actor；不含任何 Window/Notification 代码
      │
L0  prefs.rs / nav.rs / runtime.rs   叶子：无 crate 内依赖
      │
      weiback（核心库）
```

### 3.2 四条硬规则（清单见 §5）

- **R1 单向**：只能向下依赖；`components`/`services` 出现 `crate::app` 即违规。
- **R2 组合根特权**：`app.rs`/`main.rs` 可以 import 任何人；别人不能 import 它。
- **R3 叶子无依赖**：`prefs.rs`、`nav.rs`、`runtime.rs` 不得 import 任何 crate 内模块。
- **R4 防腐单点**：`weiback::models` 只允许出现在 `acl.rs`（+ 迁移期 `post_card/model.rs`）。

### 3.3 目标目录

```
gpui-app/src/
├── main.rs
├── app.rs              # 组合根：PAGES 驱动渲染，无平行 match
├── nav.rs              # 叶子：NavPage + PAGES 表（标题/图标/内容构造）
├── prefs.rs            # 叶子：UiConfig + 运行时缩略图快照（唯一真相）
├── runtime.rs          # 叶子：常驻 tokio Handle
├── acl.rs              # 唯一 import weiback::models 的文件：PostInfo -> CardData
├── config/
│   ├── mod.rs          # AppConfig + 迁移
│   └── store.rs        # ConfigStore：单写者、原子落盘、失败不生效
├── backend/
│   ├── mod.rs          # 只 re-export client/event/error
│   ├── op.rs           # BackendOp trait + 各 op 结构体（一个操作 = 一个结构体）
│   ├── client.rs       # 唯一泛型 call<O: BackendOp>
│   ├── actor.rs        # 有界队列 + 超时 + panic 监督 + 会话门
│   ├── event.rs        # BackendEvent / BackendStatus（watch）
│   └── error.rs        # BackendError
├── ui_bridge.rs        # 事件 -> 通知 / ticker / 初始同步（原 backend.rs 下半部分）
├── services/
│   ├── image_loader.rs # 只认 ImageLoadObserver trait
│   ├── image_cache.rs
│   └── thumb_disk.rs   # 依赖 prefs + runtime，不依赖 backend
├── components/
│   ├── async_image.rs  # 从 post_card 移出
│   ├── rich_text/      # 只认回调，不认 PostCardView
│   ├── sidebar.rs      # 只认 SidebarModel + on_nav 回调
│   ├── post_card/
│   └── task_monitor.rs
└── views/
    ├── explorer/{mod,state,ops,render}.rs
    ├── settings/{mod,form,render}.rs
    └── failures/{mod,store,render}.rs
```

---

## 4. 分阶段方案

> 每阶段独立可合并、可回滚。合并前统一跑：`cargo check -p gpui-app && cargo clippy -p gpui-app -- -D warnings && cargo test -p gpui-app && cargo test -p weiback local_`

### P0 零风险清理（改动量：小，无行为变更）

| 文件 | 动作 |
|---|---|
| `backend.rs:48` | 注释 "26 个" → "每个后端操作一个变体"（别再写死数字） |
| `app.rs:82-96` | 删 `route()`；`:126` 的 debug 改用 `current.title()` |
| `backend.rs:485` | `from_sync` 返回 `Error::ConfigError`（变体已存在） |
| `prefs` 落地前 | `UiConfig::sidebar_collapsed` 先接上持久化（见 P1，本阶段可只删字段） |
| `settings/mod.rs:621` | `adv_dev_path` 二选一：接进 `collect_config`（写 `Config::dev_mode_out_dir`）或删掉该行 |
| `.gitignore` | 追加 `**/.env`、`**/session.json`（当前不存在，纯预防） |
| `AGENTS.md` | 修正 workspace members；`weiback-player` 段落标注"未纳入 workspace" |
| `views/explorer/mod.rs:11` | 过期模块注释：声称"单卡操作、全文预览、富文本、跳页、本地时区"未做，实际**五项全已实现** → 改写为真实限制（近似瀑布流） |

**验收**：行为不变；`route()`/`APP_CONFIG_VERSION` 的 grep 结果为空或有实际用途；`grep -rn "未做\|未实现" gpui-app/src` 只剩有意义的命中。

**状态：已完成**（`config.rs` 增加 2 个兼容性测试，gpui-app 测试 3 → 5）。

### P1 抽叶子 + 破三环（改动量：中，纯搬移）

**1）`runtime.rs`（新）** — 把 `backend.rs:330-343` 的 `OnceLock<Runtime>` 搬出来：

```rust
//! 叶子：常驻 tokio runtime，供 backend 与 services 共用。
static RT: OnceLock<Runtime> = OnceLock::new();
pub fn handle() -> tokio::runtime::Handle { /* 原样 */ }
```

`backend.rs` 保留 `pub use crate::runtime::handle as tokio_handle;` 过渡，调用点零改动。
→ 断开 `thumb_disk → backend`。

**2）`prefs.rs`（新）** — 搬 `UiConfig`、`ThumbCacheSettings`、`default_thumb_dir`、默认值函数：

```rust
//! 叶子：UI 偏好。持久化形状 + 运行时快照，唯一真相。
pub struct UiConfig { /* 原文照搬 */ }
pub struct ThumbSettings { pub enabled: bool, pub dir: PathBuf, pub max_mb: u64 }

static THUMB: OnceLock<RwLock<ThumbSettings>> = OnceLock::new();
pub fn apply_thumb(ui: &UiConfig);      // 唯一写入口
pub fn thumb() -> ThumbSettings;        // 唯一读出口（thumb_disk / 设置页共用）
```

`config.rs` 只留 `AppConfig` + IO + 迁移，`pub use crate::prefs::UiConfig;` 保持路径兼容。
`thumb_disk` 改 `use crate::prefs` + `crate::runtime::handle`，**不再 import config / backend**。
`settings` 页读 `prefs::thumb()`，删掉 `Global`（`backend.rs:542` 与 `settings/mod.rs:73` 一起删）。
→ 三环全部断开，且"配置两份真相"消失一半（另一半在 P4 的 `ConfigStore`）。

**3）`components/async_image.rs`（移动）+ 观察者 trait**

`Waiter.owner` 换成类型擦除的回调：

```rust
// services/image_loader.rs —— 定义方，不知道卡片存在
pub trait ImageLoadObserver {
    /// 本批图片就绪：宿主自行合并刷新（卡片做 60ms 尾缘批量）。
    fn on_images_ready(&self, cx: &mut App);
}

struct Waiter { image: WeakEntity<AsyncImage>, owner: Option<Rc<dyn ImageLoadObserver>> }
```

```rust
// components/post_card/mod.rs —— 实现方
impl ImageLoadObserver for PostCardView {
    fn on_images_ready(&self, cx: &mut App) { self.schedule_batch_refresh(cx) }
}
```

方向变成 `post_card → image_loader`（实现它的 trait），`image_loader` 零反向依赖。
`AsyncImage` 从 `post_card` 移出后，`post_card` 用 `pub use` 保持对外路径。

**4）`rich_text` 去实体化**

- `TextSource.card: &Entity<PostCardView>` → `on_inline_pic: &OnInlinePic`（`Rc<dyn Fn(&str, AnyWindowHandle, &mut App)>`）。
- `PostCardView::fire_on_image` 的调用移到 `post_card` 侧构造闭包时（`CardCallbacks` 加一个 `on_inline_pic`）。
- 正则常量与 `pic_url_to_id`：**下沉到 `weiback::text`** 作为公开的"微博文本原语"（它们本来就是领域知识：`AT_EXPR`/`TOPIC_EXPR`/URL 解析），UI 侧只保留 `tokenize`/`to_markdown`。这样既不复制正则，也不再依赖 `utils` 的私有常量。

**5）`nav.rs`（新）+ 表驱动页面**

```rust
//! 叶子：导航元数据，唯一定义处。
pub struct PageMeta {
    pub page: NavPage,
    pub nav_title: &'static str,
    pub heading: &'static str,
    pub icon: IconName,
    pub content: fn(&WeibackApp) -> AnyElement,   // 组合根提供
}
pub const PAGES: &[PageMeta] = &[ /* 7 行 */ ];
```

- 删 `NavPage::{all,title,page_title,route,icon}` 与 `app.rs` 的渲染 match（`app.rs:230-237`）。
- `sidebar::render_sidebar(model: &SidebarModel, cx, on_nav: impl Fn(NavPage, &mut App))`，`SidebarModel { items, collapsed }` 由 `app.rs` 组装（徽标数也在这里填，它本来就该知道）。
- → `sidebar` 不再 import `app`；新增页面从 6 处改 1 处。

**验收**：§5 的硬约束无违规；`grep -rn "crate::app::" gpui-app/src/components` 为空。

**状态：已完成。** 与方案原文的差异（都是执行时的更好选择，不是妥协）：

| 项 | 方案原文 | 实际做法 | 原因 |
|---|---|---|---|
| `ThumbCacheSettings` 命名 | 改名 `ThumbSettings` | 保持原名 | 纯改名会污染 7 个文件的 diff，收益为零 |
| 缩略图设置传递 | 保留 GPUI `Global` + 静态两份 | **删掉 `Global`**，`prefs::thumb()` 单一出口 | 两份快照就是"设置页读一份、实际 IO 读另一份"的病根 |
| 图片中枢的观察者 | 「`EntityId` + 刷新回调」 | `trait ImageLoadObserver { fn schedule_refresh(&self, cx) }`，卡片自己实现 | 批量刷新的**策略**（60ms 尾缘合并）属于卡片，中枢不该知道 |
| `INFLIGHT` 在途表 | 未提 | `Mutex<HashMap>` → `thread_local! { RefCell }` | 观察者是 `Rc`，`static` 要求 `Send`；中枢本来就只在 GPUI 前台线程跑，改成线程局部反而更诚实 |
| 页面表 | 元数据 + 内容构造都进 `nav.rs` | `nav.rs` 只放元数据；"页面 → 实体"仍在 `app.rs`（1 个 `match`） | 内容构造必须出现具体 `Entity<T>`，放 `nav.rs` 会让叶子反向依赖组合根 |
| `services/` 目录 | 新建目录搬家 | 文件暂留 `components/` | 本轮价值在"断环"，大规模挪路径会淹没 diff 且加剧与 `player` 分支的冲突 |
| 富文本回调类型 | `Rc<dyn Fn>` | `Arc<dyn Fn + Send + Sync>` | `MarkdownPlugin` / `on_link_click` 要求线程安全外壳（实测编译错误） |
| `weiback::text` | 计划内 | 已落地（正则 + `pic_url_to_id` 的公开面） | 前端不再直接摸 `utils` 内部常量 |

副作用（有意为之）：`AsyncImage` 的尺寸常量收敛到 `async_image::{THUMB_PX, AVATAR_PX}`，
`post_card::model` 改成 `pub(crate) use ... as THUMBNAIL_PX`，尺寸只留一个真值。


### P2 收口桥接（改动量：中，行为有细微变更）

**1）命令对象取代上帝枚举** — 这是本方案的核心简化。

```rust
// backend/op.rs
#[async_trait]
pub trait BackendOp: Send + 'static {
    type Output: Send + 'static;
    /// 长任务：入队即返回，进度走事件，不参与超时。
    fn long_running(&self) -> bool { false }
    /// 需要会话就绪才可执行（只有 3 个 op 返回 true）。
    fn needs_session(&self) -> bool { false }
    async fn execute(self, core: &Core) -> weiback::Result<Self::Output>;
}

/// 类型擦除层，仅在本文件可见。
trait ErasedOp: Send + 'static {
    fn long_running(&self) -> bool;
    fn needs_session(&self) -> bool;
    fn run<'a>(self: Box<Self>, core: &'a Core) -> BoxFuture<'a, Result<Box<dyn Any + Send>, weiback::Error>>;
}

impl<O: BackendOp> ErasedOp for O { /* 调 execute + Box::new(output) */ }

pub struct QueryPosts { pub query: PostQuery }
#[async_trait]
impl BackendOp for QueryPosts {
    type Output = PaginatedPostInfo;
    async fn execute(self, core: &Core) -> weiback::Result<Self::Output> { core.query_posts(self.query).await }
}
```

```rust
// backend/client.rs —— 27 个转发方法变 1 个
impl BackendClient {
    pub async fn call<O: BackendOp>(&self, op: O) -> Result<O::Output, BackendError> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(Envelope { op: Box::new(op), reply: tx }).await.map_err(|_| BackendError::Stopped)?;
        rx.await.map_err(|_| BackendError::Stopped)?? .downcast::<O::Output>()
            .map(|b| *b).map_err(|_| BackendError::Protocol)
    }
}
```

调用点从 `client.query_posts(q).await` 变 `client.call(QueryPosts { query: q }).await`。
**加一个后端操作 = 加一个结构体 + 一处调用，不再动枚举/方法/派发三处。**
11 个长任务统一为 `StartTask(TaskRequest)`（`Output = ()`，`long_running = true`），27 → 17 个 op。

**2）`BackendError` 取代 `String`**

```rust
pub enum BackendError {
    Stopped,                 // actor 已退出
    Timeout(&'static str),   // op 名 + 超时
    Crashed(&'static str),   // op panic
    Config(String),          // 写盘/配置
    Backend(weiback::error::Error),
    Protocol,                // downcast 失败（不该发生）
}
```
`Display` 直接给用户看，`From<weiback::Error>` 一行。

**3）actor 三件套**

```rust
async fn actor_loop(core: Arc<Core>, mut rx: mpsc::Receiver<Envelope>, gate: SessionGate, status: watch::Sender<BackendStatus>) {
    while let Some(env) = rx.recv().await {
        if env.op.needs_session() { gate.wait().await; }        // 门在 op 内部，不再堵队列
        let fut = env.op.run(&core);
        let out = match timeout(env.timeout(), AssertUnwindSafe(fut).catch_unwind()).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => { status.send_replace(BackendStatus::Crashed); Err(BackendError::Crashed(name)) }
            Err(_) => Err(BackendError::Timeout(name)),
        };
        let _ = env.reply.send(out);
    }
}
```
- **有界队列**（`mpsc::channel(256)`）：背压让"一屏卡片的 blob 请求"排队而不是无界堆积。长任务的 `execute` 只做 `start_task` 入队后立即返回，不吃超时名额，所以不会因为一个 3 小时备份把队列锁死。
- **超时**：短 op 30s、blob 60s（`ImageGen` 类可 120s），长任务不设。
- **panic 监督**：`catch_unwind` 包 op；actor 存活，状态栏切 `Crashed`，UI 显示"后端异常，请重启"——比现在的"假已连接"诚实。
- **会话门**：从循环里挪进 `needs_session()` 分支，`GetPictureBlob`/`QueryPosts` 不再被登录恢复堵住。

**4）`backend.rs` 下半部分搬走**（`ui_bridge.rs`）
`spawn_event_pump` / `handle_event_in_ui` / `spawn_initial_sync` / `spawn_fade_ticker` / `notify_*` 全是 UI 策略，移到 `ui_bridge.rs`。`backend` 从此只依赖 `weiback` + `runtime` + `prefs`，**不依赖 `components` 与 `Window`**。
同时把通知标题从硬编码"媒体下载失败"改为按 `TaskErrorType` 映射（配合给 `TaskErrorType` 补 `Config/Post/Favorite` 变体）。

**验收**：`backend/` 内无 `Window`/`Notification` 字样；命令通道有界；单测覆盖 `Timeout`、`Crashed`、成功透传三个分支（用假 future，无需真 Core）。

**状态：已完成。** 与方案原文的差异：

| 项 | 方案原文 | 实际做法 | 原因 |
|---|---|---|---|
| `BackendCommand` | 收编为 17 个 op | **整个枚举删除**，`call<O: BackendOp>` 泛型入口 | 枚举本身就是那层多余透传；删掉后"加操作"只加结构体 |
| 状态栏驱动 | `watch<BackendStatus>` + 前台订阅循环 | `BackendEvent::Status` 事件 + `TaskMonitor` 承载 | 已有事件泵就是现成的"tokio→UI"通道；多一路 `watch` 等于再养一条生命周期 |
| 事件通道 | 一并改有界 | **保持无界**，只把命令通道改有界 | 事件生产者是 Core 回调，不能阻塞；丢事件则进度条停在半路 |
| `GetVideoBlob` | 保留（`#[allow(dead_code)]`） | **删除该 op** | 本分支没有播放器调用方；`player` 分支 rebase 时按同样形状加一个结构体即可（这正是新模型的收益） |
| 错误分类 | `TaskErrorType` 补变体 | `DownloadMedia` / `Favorite(i64)` / `Post(String)` / `Other(String)`，并修正了 9 处误归类 | 原先"取消收藏失败"也被标成 `DownloadMedia`，UI 只能报"媒体下载失败" |
| 超时 | 短 30s / blob 60s | 30s / blob 120s / 网络 60s / 长任务无 | 单张 blob 可能走磁盘解密 + 解码，60s 偏紧 |
| 监督测试 | 假 `Sleep` op | `supervise(name, budget, fut)` 抽出后直接喂 future | 不依赖 `Core`，三条分支都能测 |

**遗留（有意）**：`SaveConfig` 仍是"先改内存再落盘"（P4 的 `ConfigStore` 会反转为"先落盘再生效"）；`StartTask` 返回 `()` 表示"已入队"，与旧的 `Ok(())` 语义一致。

### P3 核心库接口（改动量：中）

**1）`Storage` 参数替换（证据驱动）**

```rust
// weiback/src/storage.rs
#[derive(Clone, Debug)]
pub struct StoragePaths { pub pictures: PathBuf, pub videos: PathBuf }
impl From<&Config> for StoragePaths { /* picture_path() / video_path() */ }
```
11 个方法 `ctx: Arc<TaskContext>` → `paths: &StoragePaths`；`StorageImpl` 内 `ctx.config.picture_path()` → `paths.pictures`。
`TaskContext` 留给 `task_handler`（它才用 `task_id`/`task_manager`）。
→ 存储层不再需要"任务系统"这个概念，`weiback` 内部的层次也随之清晰。

**2）`Core` 任务入口收敛**

11 个 `pub async fn cleanup_pictures(&self, request: TaskRequest)` 之类只是"按变体取 TaskType/标题/总数 + 校验"。合成：

```rust
pub async fn start_task(&self, request: TaskRequest) -> Result<()>  // 内部 match 做元数据映射
```

保留签名真正不同的（`rebackup_post(id)`、`login`、`query_posts`…）。`Core` 公开方法 28 → 约 18，且新增任务类型只改 `TaskRequest` + 元数据表。

**3）`tools` 后门转正**

新增 `weiback/src/maintenance.rs`（`feature = "migration"`）：

```rust
//! 数据库升级专用写入原语：**只**给 tools 用，事务由调用方持有。
pub async fn save_post(tx: &mut SqliteConnection, post: &Post) -> Result<()>;
pub async fn save_user(tx: &mut SqliteConnection, user: &User) -> Result<()>;
pub async fn mark_post_unfavorited(tx: &mut SqliteConnection, id: i64) -> Result<()>;
```

`tools/Cargo.toml` 改 `features = ["migration"]`；`internal-models` 只在 `cfg(test)` 下开启或删除。
→ "绕过抽象"变成"受控的窄接口"，并且 `internals` 不再对外暴露整个内部世界。

**验收**：`cargo test -p weiback local_` 全绿（storage 有 4 个既有测试会跟着改签名，正好验证覆盖面）；`tools` 能 `cargo check`。

**状态：1）2）已完成，3）明确不做。**

落地情况：

| 项 | 结果 | 备注 |
|---|---|---|
| `StoragePaths` | `weiback/src/storage.rs`：`{ pictures, videos }` + `From<&Config>`，**不带 `new()`**（无调用方，不留死接口） | 存储层因此不再 import `core::task::TaskContext`（只剩 `PostQuery` / `PaginatedPosts` 这类纯 DTO） |
| 替换范围 | **10 个**方法（原文写 11，实测 `delete_post`/`save_picture`/`get_picture_path`/`delete_picture`/`delete_picture_by_url`/`get_picture_blob`/`picture_saved`/`save_video`/`get_video_blob`/`video_saved`）；后加 `get_video_path`，现为 **11 个** | `ctx.config.picture_path()` → `paths.pictures`，`video_path()` → `paths.videos` |
| 派生入口 | `TaskContext::storage_paths()`（core → storage，单向向下） | 调用点统一 `&ctx.storage_paths()`；`Arc<TaskContext>` 不再进入存储层 |
| 回调 | `MediaDownloader` 的 `Arc<TaskContext>` 入参**保持不变**（它还要 `task_id`/`task_manager`），回调内部自行取 `storage_paths()` | 只把"存储需要的东西"收窄，不动下载器契约 |
| `Core` 入口 | 11 → `start_task(TaskRequest)`；元数据表 `TaskRequest::task_meta() -> (TaskType, &'static str, u64)`，原 `total()` 一并折进去（两个变体的 `1` 从未被读取） | `Core` 公开方法 28 → **18**；三个 `Invalid task request for ...` 校验分支随之消失（request 本身就是变体） |
| `StartTask` op | `execute` 从 11 臂 `match` 变一行 `core.start_task(self.0)` | `backend/op.rs` -16 行 |
| `tools` 后门 | **不做**（原 3） | `tools` 是随时可能删掉的迁移专用 crate，为它引入 `migration` feature + `maintenance.rs` 等于给一个临时脚手架在主 crate 里开永久门；`internals` 现状保持，等 tools 真要留下时再收 |
| 测试改动 | storage 的 4 个测试从 `setup_task_context()`（顺便造 TaskManager）改为 `setup_paths()` | 测试不再需要"先起一个假任务"才能测存储 |

行为差异：无。`Export` / `UnfavoritePosts` 的初始进度总数仍是 `0`（旧 `total()` 对这两个变体返回的 `1` 从未被读取）；实际总数由 handler 读到数据后立即 `update_progress` 覆盖。

### P4 View 内聚 + 单一真相（改动量：大）

**1）`ConfigStore`：一次保存 = 一次写盘 = 失败不生效**

```rust
// config/store.rs —— 进程级单例，唯一写入口
pub struct ConfigStore { inner: RwLock<Arc<AppConfig>>, path: PathBuf }
impl ConfigStore {
    pub fn snapshot(&self) -> Arc<AppConfig>;
    /// 改内存副本 -> 原子落盘（tmp+rename）-> 成功才换入。失败时旧值不变。
    pub fn update(&self, f: impl FnOnce(&mut AppConfig)) -> anyhow::Result<Arc<AppConfig>>;
}
```

- `update_*_on_disk` 三个函数合并为 `store.update(|c| ...)`，`SetConfig`/`SetDarkMode`/`SetThumbCache` 三条命令合并为 `SaveCoreConfig(Config)` + `SaveUiPrefs(UiConfig)`。
- **顺序反转**：`execute` 里先 `store.update`（落盘）再 `core.apply_config`（生效）。写盘失败 → 内存与 Core 都没动，天然原子，不需要回滚。
- 设置页保存从 2 条命令变 1 条（`collect_config` + `collect_thumb` 合并成 `SettingsForm::to_app_config`）。
- `prefs::apply_thumb` 由 store 的 `update` 顺带调用 → 缩略图运行时快照与磁盘**永远同步**。

**2）三个胖 View 按"状态 / 动作 / 渲染"切开**

| 现在 | 之后 |
|---|---|
| `settings/mod.rs` 798 | `form.rs`(`SettingsForm`：字段、`validate()->Result<Config>`, `is_dirty`, `to_app_config`) + `render.rs` + `mod.rs`(生命周期/保存) |
| `explorer/mod.rs` 953 | `state.rs`(`Filters`/`Pager`/`busy` + 纯方法) + `ops.rs`(已有，只调 state 方法) + `render.rs` |
| `failures.rs` 526 | `store.rs`(`entries`/`count`/`reload`) + `render.rs` + `mod.rs` |

规则：**`ops.rs` / `render.rs` 不得直接写 `mod.rs` 的字段**，只能调 `state` 的方法。这样"隐式约定"变成可检查的接口。

**3）补测试**（这是本阶段真正的交付物）

- `post_card::model`：`header_of` / `short_time` / `shown_count` / `delete_confirm_text` / `ThumbBadge::of`
- `rich_text::tokenize`：纯文本 / @ / #话题# / URL / 表情 / 内嵌图 / 混合
- `settings::form`：`validate` 各非法输入、`is_dirty` 边界
- `explorer::state`：筛选 → `PostQuery` 映射、页码纠正
- `task_monitor`：InProgress→Completed/Failed、`tick_fade`、`should_notice_error` 节流

**验收**：`cargo test -p gpui-app` 从 3 个用例涨到 ≥25 个（实际 37）；`settings/mod.rs` 798 → 235 行（未达 200，差额是状态字段与 `new` 的装配代码，继续硬拆只会制造 `pub(super)` 噪声）。

**状态：拆分与测试已完成；`ConfigStore` 拆成 P4b 单独完成（见本节末尾）。**

落地情况：

| 项 | 结果 | 备注 |
|---|---|---|
| 设置页 | `form.rs`（277 行：`RawForm` + `validate` + `is_dirty`，7 个测试）、`render.rs`（311）、`ops.rs`（219：加载/保存/重置/选目录）、`mod.rs` 798 → **235** | `collect_config` / `collect_thumb` 两次各自解析合成一次 `validate`，"核心合法、缩略图非法"的半保存中间态消失 |
| 内容浏览页 | `state.rs`（87 行，3 个测试）、`render.rs`（470）、`ops.rs`（110）、`mod.rs` 953 → **537** | `to_query` 让单页与批量共用一处映射；此前两处各拼一次 |
| 下载失败页 | `render.rs`（346 行，含 `reason_label`/`media_label`/`ago` 及其测试）、`mod.rs` 526 → **215** | 没拆 `store.rs`：状态只有 5 个字段，再拆是仪式而非收益；渲染外移已达到"改 UI 不碰动作"的目的 |
| 测试 | 3 → **37** | 新增：`model` 6（时间归一/见名/截断/删除文案/附图 id/角标）、`rich_text::tokenize` 7、`settings::form` 7、`explorer::state` 3、`task_monitor` 6、`backend` 之前 4 |
| 清单卫生 | `clippy --all-targets -- -D warnings` 现在**零告警** | 删掉未用的 workspace 依赖 `log`/`serde-aux`；`winresource` 改到 `cfg(windows)` 下声明 |

### P4b `ConfigStore`（已单独完成）

- `config::store::ConfigStore`：进程内唯一副本（`RwLock<Arc<AppConfig>>`），`update()` = 克隆 → 原子落盘（tmp + rename）→ 成功才换入。启动时由 `init_backend` 初始化，路径由 `config::resolve_path()` 固定一次。
- `SaveConfig { core, thumb }`：核心配置与 `[ui]` 缩略图三项**一次写盘**；顺序改为"先落盘、再生效"（`apply_config` 只在锁中毒时失败，所以不需要回滚）。设置页从两条命令降为一条，"核心已存、缩略图没存"的中间态消失。
- `SetThumbCache` 操作删除；`SetDarkMode` 变成 `store.update(|app| app.ui.dark_mode = ..)` 的单字段更新。
- 测试：`config::store` 3 个（落盘并换入、写失败保持内存不变、两次更新叠加）。
- 未做：把 24 处 `read_global::<BackendClient>` 改成构造注入。那是"依赖可见性"的独立议题，牵动每个 View/组件的构造签名，收益与风险都比本轮大；`ConfigStore` 已经把"配置读"这一类全局读取消掉了。

### P5 防腐层（已完成）

**状态：已完成**（比原文多做了一步：`UrlStruct` 一并转换，`User` 保留）。

实际落地与差异：

| 项 | 方案原文 | 实际 |
|---|---|---|
| 范围 | 只做 `Post` | `Post` + `UrlStruct` 都转；`LinkInfo` 取代 `url_struct` 进入分词器。`User` 保留（登录态/搜索结果是跨页面实体，转换收益低于成本） |
| 落点 | `acl.rs` + `post_card` 用 `CardData` | 一致；转换发生在**建卡时**，渲染期只读扁平字段 |
| `PostInfo` 持有 | 未提 | 卡片不再持有 `PostInfo`，预览弹窗改为克隆 `CardData`（`post_info()` → `card_data()`），否则 UI 仍要存一份 DTO |
| 展示逻辑 | 留在 `model.rs` | `display_name` / `short_time` 随转换一起进 `acl.rs`（转换时就要用），`model.rs` 只留与 DTO 无关的计算 |
| 守卫 | R4 单点 | 规则：`use weiback::models` 里出现 `Post`/`UrlStruct` 且不在 `acl.rs` 即为违规 |

测试 +2（40 → 42）：`from_info_flattens_main_post`（最小 JSON 反序列化 `Post`，验证摊平）、
`retweeted_is_converted_recursively`（嵌套转发、内层不带附件）；原 `short_time`/`display_name`
用例随函数迁到 `acl.rs`。

```rust
// acl.rs —— 唯一允许 import weiback::models 的文件
pub struct CardData {
    pub id: i64, pub idstr: String,
    pub author: String, pub time_text: String,
    pub text: String, pub url_struct: Option<UrlStruct>,
    pub avatar_id: Option<String>,
    pub emoji_map: HashMap<String, String>,
    pub inline_map: HashMap<String, String>,
    pub images: Vec<AttachedImage>,
    pub retweeted: Option<Box<CardData>>,
}
impl From<PostInfo> for CardData { /* 全部投影逻辑在这 */ }
```

`post_card` 只认 `CardData`。上游改 `Post` 字段 → 只改 `acl.rs`。
`models::User` 同理可做 `AuthorData`，但收益小，按需。

---

## 5. 架构守卫（约定）

结构与依赖规则本身写在 §3.2，这里只记录哪些已经可以当硬约束：

- **硬约束（当前已满足，违反即视为缺陷）**：`components` 不依赖 `crate::app`；`prefs`/`nav`/`runtime` 零 crate 内依赖；`image_loader` 与 `rich_text` 不依赖 `post_card`；`config`/`prefs` 不依赖 `components`；`thumb_disk` 不依赖 `backend`；配置错误不得包成 `InconsistentTask`；`backend/` 内不得出现 `Window`/`Notification`；命令通道必须是有界的 `mpsc::channel`（`unbounded_channel::<Envelope>` 违规，事件通道无界是有意设计）；`weiback/src/storage*` 不得出现 `TaskContext`（存储层入参是 `&StoragePaths`）。
- **进行中**：跨组件 `read_global`（P4 未做）、UI 直接使用 `weiback::models` 的残余（`User` / `PictureDefinition`，P5 有意保留）——逐项清零后再升级为硬约束。

这些约束靠 review 与自查维护：改到某一层时，对照 §3.2 和本节逐条确认。它们是本次重构"防回弹"的关键——否则半年后又会有人用 `Global` 把环接回去。

---

## 6. 明确不做的事（避免过度设计）

- **不动两级图片缓存**（内存 LRU + 磁盘）：性能理由充分，`thumb_disk` 的 tmp+rename 原子写与"先到先得"语义都是对的。
- **不动 `TaskMonitor` 只管状态不管调度**、`Exporter`/`MediaDownloader` 窄 trait、`CoreBuilder` 只做装配。
- **不引入依赖注入框架 / 事件总线**：现有的 `Entity` + 回调 + `Global` 已经够用，问题只是用错了地方。
- **不拆 `Storage` 成 4 个 trait**：32 个方法看着多，但都是 SQL 访问，拆开后调用方要同时持 4 个引用，收益为负。真正的耦合点是 `TaskContext`，P3 已解决。
- **不重写 UI 状态管理**（不引 router、不引 store 库）：`NavPage` 表驱动 + per-view `Entity` 足够。

---

## 7. 执行顺序

```
P0 清理 ──► P1 抽叶子/破环 ──► P2 桥接收口 ──► P3 核心接口 ──► P4 View 内聚 ──► P5 防腐
  (小)         (中,纯搬移)        (中)            (中)            (大)          (可选)
```

建议切 6 个 PR，每个 PR 自带验收命令。P1 与 P2 之间有一次 `cargo check` 全绿的门槛；P2 是唯一有可感知行为变化的阶段（超时/panic/背压），单独发版观察一轮再动 P3。

**收益预估**：
- `backend.rs` 758 行 → 约 260 行（op 定义分散到小结构体，单个 5 行）
- `app.rs` 242 行 → 约 150 行（6 张表 → 1 张）
- `settings/mod.rs` 798 行 → 3 个文件，最大 < 200 行
- 加"一个后端操作"：3 处修改 → 1 处；加"一个页面"：6 处 → 1 处
- 依赖环：3 → 0，并由 §5 的硬约束保持

---

## 8. 与 `player` 分支的合并成本（执行时必读）

> **本节已失效（2026-12-12）**：`player` 已合入，当前工作分支就是 `player`。
> 以下合并顺序与冲突点仅作历史参考，不要按它安排工作。

当前基线是 `gpui` 分支（`player` 的 4 个提交在 `player` 分支等待 rebase 回来）。本方案的 P1 会搬动文件、P2 会搬动 `backend.rs` 下半部分，预期冲突点：

| 本方案改动 | player 侧相关改动 | 处理建议 |
|---|---|---|
| `components/async_image.rs` 从 `post_card/` 移出 | `video_player.rs`、`post_card` 的 LIVE 角标 | 先合 P1，再 `rebase player`；冲突集中在 `post_card/mod.rs`，按新路径解 |
| `rich_text` 改回调、去掉 `PostCardView` | 文本渲染在 player 侧无改动 | 低风险 |
| `backend` 命令对象化 | `GetVideoPath`（livephoto 播放要用） | 新增 op 正好受益：一个结构体即可，无需再改枚举 |
| `components/mod.rs` 模块清单 | 新增 `video_player` | 冲突一次，手工合并 |
| `AGENTS.md` | player 章节 | 以 player 分支为准，补本方案的目录变更说明 |

结论：**先把 P0+P1 做成一个 PR，再 rebase player**，比反过来便宜——因为 player 侧的改动量小于 P1 的文件搬移量。P2 之后 rebase 也可，但 `GetVideoPath` 需要按命令对象重写一遍（约 10 行）。

