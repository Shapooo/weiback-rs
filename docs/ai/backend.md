# 后端桥接（`gpui-app/src/backend/`）

> 读这篇当：新增/修改后端操作、调超时、改错误文案、动 actor 或事件泵。
> 不用读当：只改页面渲染（去 `ui.md`）；只改 `weiback` 内部（去 `core.md`）。
> 涉及文件：`backend/{mod,op,client,actor,event,error}.rs`、`ui_bridge.rs`
> 最后核对：2026-12-13（0d64e4a）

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

## 三个可声明属性

| 属性 | 默认 | 说明 |
|---|---|---|
| `timeout()` | 30s | `None` = 不判死，只给长任务用 |
| `needs_session()` | false | 为真才等启动时的 `login_with_session` 恢复 |
| 长任务 | — | 统一走 `StartTask(TaskRequest)`：入队即返回，进度走事件 |

超时预算：默认 30s、网络（短信/登录）60s、单张 blob 120s（磁盘解密+解码）、长任务不设。
**超时必须留在 actor 里**：GPUI 前台执行器没有 tokio reactor，在调用侧用 `tokio::time` 会 panic。

## 运行时边界

- 命令通道**有界**（`CMD_QUEUE = 256`）：actor 忙时调用方背压等待，而不是无限堆积。
- actor 串行执行；`catch_unwind` 包住单次操作，panic 只失败这一个请求并把状态翻成
  `BackendStatus::Crashed`（状态栏显示"后端异常（需重启）"），actor 继续活着。
- 事件通道**无界**是有意的：生产者是 `Core` 的回调（下载线程/任务线程），不能阻塞；
  丢事件会让进度条停在半路。
- 事件泵在 `ui_bridge.rs`（前台、拿得到 `Window`）。`backend/` 里不许出现 `Window`/`Notification`。

## 错误与文案

`BackendError` 只有 5 个变体：`Stopped` / `Timeout` / `Crashed` / `Backend(weiback::Error)` / `Protocol`。
`Display` 直接给用户看，所以措辞要能自查原因（带上操作名、提示重启）。
配置落盘失败走 `Backend(weiback::Error::ConfigError)`——不要为它加变体，处置方式一样。

`ui_bridge::error_label` 把 `TaskErrorType`（`DownloadMedia` / `Favorite` / `Post` / `Other`）
映射成通知标题与补救提示。加错误类别改那里，不要在页面里各写一套文案。

## 配置写盘

`SaveConfig { core, thumb }` 一次写完 `[core]` 与 `[ui]` 缩略图三项：
**先落盘（tmp+rename）→ 成功才换内存 → 再 `core.apply_config`**。
失败时磁盘、内存、`Core` 三者都没动，所以不需要回滚。`SetDarkMode` 是同构的单字段更新。
`data_dir` / `db_name` 变更只记 warn（不重开数据库/会话），提示用户重启。

## 现有操作（16 个）

| 组 | 操作 |
|---|---|
| 会话 | `GetSmsCode` `Login` `LoginState` `SearchUsers` |
| 查询 | `QueryPosts` `DeletePost` `RebackupPost` |
| 媒体 | `GetPictureBlob` `GetVideoPath` |
| 配置 | `GetConfig` `SaveConfig` `SetDarkMode` |
| 任务 | `StartTask` `GetCurrentTask` |
| 失败清单 | `ListFailedMedia` `ClearFailedMedia` |

`needs_session()` 为真的只有 `Login`、`LoginState` 和 5 个要联网的 `StartTask` 变体
（`BackupUser` / `BackupFavorites` / `UnfavoritePosts` / `RebackupPosts` / `RebackupMissingImages`）。

## 测试

`actor::supervise` 的三个分支（成功透传 / panic / 超时）用假 future 覆盖，不需要真 `Core`。
新 op 里的纯逻辑（参数拼装、错误映射）抽成函数再测。
