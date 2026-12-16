# 后端桥接（`gpui-app/src/backend/`）

> 读这篇当：新增/修改后端操作、调超时、改错误文案、动 actor 或事件泵。
> 不用读当：只改页面渲染（去 `ui.md`）；只改 `weiback` 内部（去 `core.md`）。
> 涉及文件：`backend/{mod,op,client,actor,event,error}.rs`、`ui_bridge.rs`
> 最后核对：2026-12-16

## 一条规则：UI 不认识 `Core`

所有后端访问都是**命令对象**：`client.call(QueryPosts { query }).await`。
没有枚举、没有转发方法、没有 dispatch 臂——加一个操作 = 加一个结构体 + 一处调用。

```rust
pub struct QueryPosts {
    pub query: PostQuery,
}

#[async_trait]
impl BackendOp for QueryPosts {
    type Output = PaginatedPostInfo;                 // 回包类型，调用方按它下转型
    fn name(&self) -> &'static str { "QueryPosts" }  // 只用于日志与超时/崩溃提示
    async fn execute(self, core: &Core) -> WResult<Self::Output> {
        core.query_posts(self.query).await
    }
}
```

加完记得在 `backend/mod.rs` 的 `pub use` 里导出，否则调用方找不到。
回包被擦成 `Box<dyn Any + Send>`；下转型失败是 `BackendError::Protocol`（内部契约破了，正常不会发生）。

## 四个可声明属性

| 属性 | 默认 | 说明 |
|---|---|---|
| `timeout()` | 30s | `None` = 不判死，只给长任务用 |
| `needs_session()` | false | 为真才等启动时的 `login_with_session` 恢复 |
| `parallel()` | false | 为真进并行车道（独立 `Semaphore(4)`，不保证回包顺序）；见「两条车道」 |
| 长任务 | — | 统一走 `StartTask(TaskRequest)`：入队即返回，进度走事件 |

超时预算：默认 30s、网络（短信/登录）60s、单张 blob 15s（磁盘解密+解码；并行车道下 4 张同时
卡住会让整屏图停两分钟，所以从 120s 收到 15s）、长任务不设。
**超时必须留在 actor 里**：GPUI 前台执行器没有 tokio reactor，在调用侧用 `tokio::time` 会 panic。
blob 超时只放弃 future，不回收 `tokio::fs` 底下的 blocking 线程——它约束的是 UI，不是资源。

## 两条车道

- **串行车道（默认）**：actor 逐条执行；`QueryPosts` 留在这里（读 `posts` 表，与
  `DeletePost` / `ClearFailedMedia` 的写共享状态，「删完立刻刷新」依赖全序），`GetVideoPath` 也留这里。
- **并行车道（显式 `parallel()`，目前只有 `GetPictureBlob`）**：主循环 `tokio::spawn` 到子任务后
  立即继续消费队列；子任务自己等会话门、自己获取 `Semaphore(4)` permit（**必须在子任务内**获取，
  在主循环里 `acquire` 等于把阻塞搬回串行点）、自己 `reply.send`。因此**不保证回包顺序**，
  只允许单请求自包含、不依赖 read-your-writes 的操作进入。判据不是读/写，是「是否与短写操作
  共享可变状态 + 是否需要 read-your-writes」。
- **车道开在 actor 内部**：`BackendClient` 仍只持命令发送端，`call(op)` 签名与 `Arc<Core>`
  不出 `backend/` 的边界不变。
- **不做 `GetPictureBlobs(Vec<String>)` 批量 op**：只降往返、不解决队头阻塞，把 N 张压成
  一个更长的单条 actor 时间片，对写命令更糟；只有车道已分开且 `image_loader` 的 per-id
  去重模型愿意改时才重提。

## 运行时边界

- 命令通道**有界**（`CMD_QUEUE = 256`）：actor 忙时调用方背压等待，而不是无限堆积。
- 串行车道 `catch_unwind` 包住单次操作：panic 只失败这一个请求并把状态翻成
  `BackendStatus::Crashed`（状态栏显示"后端异常（需重启）"），actor 继续活着。
- 并行车道 panic 映射为 `BackendError::Panicked`，**不翻全局状态**（`Crashed` 收窄为串行车道专用）。
  这条没有可测外壳兜底（`actor_loop` 要真 `Core`），只靠 `supervise` 的变体映射测试 + 注释不变式。
- 事件通道**无界**是有意的：生产者是 `Core` 的回调（下载线程/任务线程），不能阻塞；
  丢事件会让进度条停在半路。
- 事件泵在 `ui_bridge.rs`（前台、拿得到 `Window`）。`backend/` 里不许出现 `Window`/`Notification`。
- 观测（debug 级，供决定是否把 `QueryPosts` 也搬出去）：actor 每 64 条串行操作或退出时输出
  一次排队时长分布（`<10ms` / `<100ms` / `<1s` / `>=1s`），并在后续 `QueryPosts` 或退出时
  报告上一轮发出的 blob 请求数。

## 错误与文案

`BackendError` 有 6 个变体：`Stopped` / `Timeout` / `Crashed` / `Panicked` / `Backend(weiback::Error)` / `Protocol`。
`Crashed` = 串行车道 panic（`Core` 状态可能不一致，提示重启）；`Panicked` = 并行车道 panic
（已隔离，后端仍可用，文案不含"重启"）。`Crashed` 与 `BackendStatus::Crashed` 单义对应，
`actor_loop` 不需要按车道判断是否翻全局状态。`Display` 直接给用户看，所以措辞要能自查原因（带上操作名）。
配置不再经后端 op 落盘；设置页直接展示 `config::update` 的报错。

`ui_bridge::error_label` 把 `TaskErrorType`（`DownloadMedia` / `Favorite` / `Post` / `Other`）
映射成通知标题与补救提示。加错误类别改那里，不要在页面里各写一套文案。

页面里的异步调用统一走 `ui_bridge` 的两个助手，不要各写「取全局 client → spawn → 回前台」模板：
`spawn_call(wh, cx, op, on_result)` 只负责取 `BackendClient`、spawn、回前台分发 `Result<O::Output, BackendError>`；
长任务走 `submit_task_action(view, wh, cx, request, set_busy, clear_busy)`，统一置忙/清忙与成功/失败通知，
文案由纯函数 `task_success_message` / `task_failure_title` 按 `TaskRequest` 推导（加任务变体时同步改这两处）。
**不强行套用**：自带并发/时序管线的模块保留自己的 `cx.spawn`——`media::image_loader`（在途去重 + 批量分发）、
`lightbox`（取路径后接后台解码）、`user_selector`（防抖 + 序号丢弃过期回包）；助手是给页面里普通的一次性调用用的。

## 配置不经 actor

配置读写只归前端 `config` 模块：设置页同步读 `config::store` 的唯一 `AppConfig` 副本，
保存直接 `config::update`（原子落盘成功才换入内存，落盘成功即生效）；主题切换也只改
`ui.dark_mode`。已删除 `GetConfig` / `SaveConfig` / `SetDarkMode` / `ApplyConfig`，
actor 不接触任何配置。

任务策略随操作按值传递：`StartTask { request, settings }` 与 `RebackupPost { id, settings }`
的 `settings: TaskSettings` 在调用时经 `config::task_settings()` 从唯一副本快照，
后端冻结进本次任务的 `TaskContext`；路径类字段改后仍需重启（`Core` 只持启动时 `CorePaths`）。

## 现有操作（13 个）

| 组 | 操作 |
|---|---|
| 会话 | `GetSmsCode` `Login` `LoginState` `SearchUsers` |
| 查询 | `QueryPosts` `DeletePost` `RebackupPost` |
| 媒体 | `GetPictureBlob` `GetVideoPath` |
| 任务 | `StartTask` `GetCurrentTask` |
| 失败清单 | `ListFailedMedia` `ClearFailedMedia` |

`needs_session()` 为真的只有 `Login`、`LoginState` 和 5 个要联网的 `StartTask` 变体
（`BackupUser` / `BackupFavorites` / `UnfavoritePosts` / `RebackupPosts` / `RebackupMissingImages`）。

## 测试

`actor::supervise` 的成功透传 / panic 按车道映射（`Shared → Crashed`、`Isolated → Panicked`）/
超时用假 future 覆盖，不需要真 `Core`；`actor::SerialWaitStats` 有分桶单测。
`actor_loop` 本身没有可测外壳（要真 `Core`），「并行车道 panic 不翻全局状态」属于注释声明的不变式。
新 op 里的纯逻辑（参数拼装、错误映射）抽成函数再测。
