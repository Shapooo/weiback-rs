# AGENTS.md

WeiBack-rs 是一个备份微博（Weibo）数据的桌面应用。Rust workspace，GPUI 原生前端
（`gpui-app`，二进制 `weiback-gpui`）。旧的 Tauri 前端已彻底删除。

本文只放**每次任务都要知道**的东西。细节规则在 `docs/ai/`，按下文「按任务选文档」的表按需读。

## 每次都要守的四条

1. **提交前 `cargo fmt --all`。** 仓库整体格式化，漏跑会让下一次改动产生整文件 diff。
2. **UI 只经 `BackendClient::call(op)` 访问后端**：不碰 `Arc<Core>`；配置只经 `config` 模块读写，不直接碰文件。
3. **纯逻辑放可测模块**（`state.rs` / `form.rs` / `model.rs` / `acl.rs`），不写进 `render` / `update`。
4. **`cargo clippy --workspace --all-targets -- -D warnings` 保持零告警。**

## 构建 / 测试

```bash
cargo fmt --all
cargo check -p gpui-app
cargo test -p weiback              # 离线测试全跑；real_tests 已 #[ignore]，默认跳过
cargo test -p weiback real_tests -- --ignored --test-threads=1   # 真实登录，需 weiback/session.json，人工执行
cargo test -p weiback-player        # 集成测试缺 ffmpeg 二进制时自动跳过
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p gpui-app
cargo build --release
```

日志走 stdout（`tracing_subscriber::fmt`，无日志文件），`RUST_LOG=debug` 可调级别。
`dev-mode` feature 暴露 `DevApiClient`（录制原始 API 响应），已配在 `.vscode/settings.json`。

## Workspace

| crate | 职责 | 注意 |
|---|---|---|
| `weiback` | 引擎库（UI 无关）：Core / TaskHandler / Storage / ApiClient / Exporter / Downloader | 配置只有数据结构（`CoreConfig` / `TaskSettings` / `CorePaths`），文件 IO 在前端 |
| `weiback-player` | livephoto 解码内核：ffmpeg 子进程 → RGBA 帧 | **不依赖 gpui / tokio** |
| `gpui-app` | 唯一前端 | 二进制 `weiback-gpui` |

## 结构（只到"能定位"的粒度）

```
gpui-app/src
  main.rs / app.rs             组合根：唯一认识所有页面的地方
  nav.rs prefs.rs runtime.rs   叶子：零 crate 内依赖
  backend/                     命令对象 + actor + 事件（传输层，无 Window/Notification）
  ui_bridge.rs                 事件 → 通知 / 状态栏 / 淡出（UI 策略）
  acl.rs                       唯一 import weiback::models::{Post, UrlStruct} 的文件
  media/                       图片管线与缩略图磁盘缓存（非 UI，不 import 页面/组件）
  views/ components/           页面与可复用组件

weiback/src
  builder.rs                   装配：CoreBuilder::build() → (Arc<Core>, DownloaderWorker)
  core*.rs                     任务编排（start_task 是长任务唯一入口）
  storage*.rs                  SQLite + 文件，入参 &StoragePaths
  config.rs                    纯数据：data_dir 派生一切路径
```

数据流：`views → BackendClient::call(op) → actor（tokio，有界队列）→ Arc<Core> → 存储/网络`；
反向是 `BackendEvent`（无界 mpsc）→ `ui_bridge` → `TaskMonitor` 与通知。

## 硬边界（破了就是缺陷）

- `components` 不得 import `crate::app`；`prefs` / `nav` / `runtime` 保持零 crate 内依赖。
- `backend/` 内不得出现 `Window` / `Notification`；命令通道必须有界（事件通道无界是有意的）。
- `weiback/src/storage*` 不得出现 `TaskContext`（入参是 `&StoragePaths`）。
- `Post` / `UrlStruct` 只允许 `acl.rs` import。
- 配置读写只归前端 `config` 模块；`weiback` 只按值接收：启动一次 `CoreConfig`，每次任务/操作一次 `TaskSettings`，不保存可变配置。
- 任务策略只经 `TaskSettings` 进入任务，路径只经 `CorePaths` / `StoragePaths`；`TaskContext` 不持整份应用配置。
- 配置内存副本唯一；任何读取路径不得用“锁失败 → 默认值”兜底。
- actor 不再处理任何配置写入。
- 新后端操作默认进串行车道；只有显式声明并行、且单请求自包含（不共享可变状态、不依赖回包顺序）的才离开；并行车道不得产生 `BackendError::Crashed`。
- 只依赖 `gpui-kit`，不要再加 `gpui`（双版本类型冲突）。

## 按任务选文档

只打开命中的那一篇（**别预读**）：

| 你要改 | 读 |
|---|---|
| 后端操作、超时、错误文案、actor、事件泵 | `docs/ai/backend.md` |
| 页面/组件、渲染与布局、图片管线、关闭拦截 | `docs/ai/ui.md` |
| 任何 GPUI 代码（API 差异、重绘、纹理） | `docs/ai/gpui.md` |
| livephoto 播放、ffmpeg、灯箱 | `docs/ai/player.md` |
| 配置字段、数据目录、SQLite/迁移、导出、失败清单 | `docs/ai/data.md` |
| 任务类型、存储层、下载器、失效图检测 | `docs/ai/core.md` |
| 想重构、拆模块、加抽象或引框架（先确认是不是"明确不做"的） | `docs/ai/non-goals.md` |

新增或改这些文档前，先看 [`docs/ai/README.md`](docs/ai/README.md) 的写作约定（头部模板、收录门槛）。

**不要读**（历史，与当前代码不符）：`docs/ai/history/refactor-plan.md`。
`weiback-player/NOTES.md` 只在改播放器时读；它的 §1 是已经修掉的历史现场。

## 外部依赖与发布

- `weibosdk-rs`（Shapooo fork）负责会话、登录与 Weibo API。
- CI：`release.yml` 在 `v[0-9]+.*` tag 上构建 GPUI 安装包（`publish-gpui`）。
  releases 页：https://github.com/Shapooo/weiback-rs/releases
