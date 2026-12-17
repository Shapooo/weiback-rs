# 引擎（`weiback`）

> 读这篇当：加任务类型、改任务流程、动存储层接口、下载器、失效图/失效帖检测。
> 不用读当：只改 UI 或播放器；只改配置字段（去 `data.md`）。
> 涉及文件：`weiback/src/{core,builder}.rs`、`core/{task,task_manager,task_handler,post_processer}.rs`、
> `storage.rs`、`media_downloader.rs`、`image_validator.rs`
> 最后核对：2026-12-17

## 装配

`CoreBuilder::new(core_config: CoreConfig).build() -> (Arc<Core>, DownloaderWorker)`。
启动期身份消费一次，派生 `Arc<CorePaths>` 挂到 `Core`（运行期不可变）；worker **必须由调用方 spawn**
（`handle.spawn(worker.run())`）——builder 只造不跑。失败清单的 recorder 也在这里注入。

## 任务只有两个入口

- 长任务：`Core::start_task(TaskRequest, TaskSettings)`——登记进 `TaskManager` + spawn handler，进度/错误走事件。
- 短任务：`Core` 的具名方法（`query_posts` / `get_picture_blob` / …），用 `run_short_task!` 统一打日志；
  只有读策略的 `rebackup_post(id, TaskSettings)` 收策略，纯路径操作内部用默认 `TaskSettings` 占位。
- `TaskContext` 持 `paths: Arc<CorePaths>` + `settings: TaskSettings`（值拷贝，无配置锁）。

`TaskRequest` 有 11 个变体；元数据（`TaskType` / 标题 / 初始总数）**只在 `task_meta` 写一次**。
加一个任务 = 加变体 + `task_meta` 一行 + handler 分支 + `backend/op.rs` 里 `StartTask::name` 一臂。
`TaskManager` 保证同一时刻只有 1 个长任务（冲突返回 `Error::InconsistentTask`）。

## 存储层（已收窄，别扩回去）

`Storage` 收 `&StoragePaths { pictures, videos }`，**不再收 `TaskContext`**——
存储层不需要知道"任务"这个概念。`TaskContext::storage_paths()` 返回 `&StoragePaths`（引用共享，
不再每次派生）。
`storage::internal` 与 `storage::picture_storage` 是 `pub(crate)`（删 `tools`/`internals` 后
关闭残留后门），不要重新 `pub` 出去；内部实现只经 `Storage` 使用。
`Storage` 方法多但都是 SQL / 文件访问，不建议再拆 trait。

## 下载

`MediaDownloader` 是 actor：句柄入队，`DownloaderWorker` 并发下载（默认 5），
结果收口处写失败清单 + 回调保存。
回调可以带 `Arc<TaskContext>`（它要 `task_id` / 进度），但存储操作只能用 `storage_paths()`。
下载成功 / 失败都在 worker 的结果收口记录，不在 `PostProcesser`。

## 失效检测

`ImageValidator` 用两类判据识别微博的"图片已删除"占位图：感知哈希（`INVALID_HASHES`）
与灰色区间（`SAMPLE_GRAY_MIN` / `SAMPLE_GRAY_MAX`）。
这三个常量由 `weiback/build.rs` 在**编译期**扫 `resources/samples/invalid/` 生成到 `OUT_DIR`；
换样本图后重新构建即可（`cargo:rerun-if-changed` 已配）。
清理任务先用 15KB 体积门槛筛（占位图都很小），再解码判断。

## 测试

`#[cfg(test)] mod tests` 是离线单测（不需要网络/登录），`cargo test -p weiback` 默认全跑。
`real_tests` 需要真实会话（`weiback/session.json`），全部 `#[ignore]`，只人工单线程执行：
`cargo test -p weiback real_tests -- --ignored --test-threads=1`；会话缺失时由
`api::real_test::session()` 打印跳过原因并返回，不 panic。
