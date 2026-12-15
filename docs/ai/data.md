# 配置、数据目录、SQLite、导出

> 读这篇当：改 `Config` 字段、路径派生、配置迁移、数据库表/迁移、导出模板、失败清单格式。
> 不用读当：只改设置页的控件与布局（去 `ui.md`）；只改任务流程（去 `core.md`）。
> 涉及文件：`weiback/src/config.rs`、`weiback/src/storage/{database,video_storage}.rs`、
> `weiback/migrations/`、`weiback/templates/`、`weiback/src/media_failure.rs`、
> `gpui-app/src/config.rs`、`gpui-app/src/config/store.rs`
> 最后核对：2026-12-15

## 只有一个路径

`CoreConfig` 对用户只暴露 `data_dir`（+ 可选 `db_name`，只允许文件名），其余全部派生：

```
<data_dir>/weiback.db         db_path()           文件名来自 db_name，非法值回落到 weiback.db
<data_dir>/session.json       session_path()
<data_dir>/pictures/          picture_path()
<data_dir>/videos/            video_path()
<data_dir>/failed_media.json  failed_media_path()
```

启动时 `CorePaths::from(&CoreConfig)` 派生一次后只读共享（`Arc<CorePaths>` 挂 `Core` 与
`TaskContext`），运行期没有入口改路径。改路径规则 = 改 `CoreConfig` 上的方法，不要在别处 `join`。
图片在库里存的是**相对路径**，所以 `data_dir` 一换就读不到——这也是迁移时以旧 `picture_path`
的父目录为新根的原因。

已有例外（不要再加）：`dev-mode` 下的 `dev_mode_out_dir`。缩略图缓存目录固定由
`prefs::default_thumb_dir()` 派生（旧 `ui.thumb_cache_dir` 已删除，读到非默认旧值只 warn；
旧目录不搬不清）。

## 配置按生命周期拆分

- `weiback::config::CoreConfig`：启动期身份（`data_dir` / `db_name` / `sdk_config` /
  `dev_mode_out_dir`），`CoreBuilder::new(CoreConfig)` 消费一次，改后需重启。
- `weiback::config::TaskSettings`：任务策略（清晰度、抓取数、间隔、HTML 篇数、静态 HTML），
  全 `Copy` 值类型；发起任务/单帖重备份时由前端快照随 op 按值传入，冻结进该任务的 `TaskContext`。
- `weiback::config::CorePaths`：启动期不可变派生路径（`data_dir` / `storage: StoragePaths` /
  `session` / `failed_media`），引用计数共享。
- `weiback` 不持有可变配置；`Core` 删除了配置锁与 `config_snapshot` / `apply_config`。
- `download_pictures` 无消费者，已删除；旧键静默忽略。

前端（`gpui-app`）：

- `AppConfig { version, core, task, ui }`：进程内唯一副本，落盘对象仍是前端大配置。
  磁盘布局不变：`version` + 扁平 `[core]`（原有全部键名，含嵌套 `sdk_config`）+ `[ui]`，
  `APP_CONFIG_VERSION` 仍为 1（持久化形状未变），**不新增 `[task]` 节**；
  拆分/合并只在 `gpui-app/src/config.rs` 的 serde 实现里。
- `config::store::ConfigStore`：`ArcSwap<AppConfig>` 无锁读 + `Mutex<()>` 串行写；
  `config::update` 在写锁内 clone → 原子落盘 → 成功才换入，失败磁盘与内存都保持旧值。
  读路径没有“锁中毒回落默认”分支；写锁无数据不变量，中毒时恢复 guard 继续保证互斥。
- 唯一落盘函数是 `config::write_atomic`（tmp + rename）：首次创建、旧格式迁移、运行时保存都走它。
- 旧格式（扁平，或 `db_path`/`picture_path`/`session_path` 分散）在加载时收敛成 `data_dir`；
  旧 `video_path` **不读**，由 `data_dir` 重新派生；旧会话文件复制到新位置。
  见 `config::migrate_split_paths`。
- 损坏/未来版本保护：解析失败或 `version > APP_CONFIG_VERSION` 时先把原文件复制为
  `config.toml.bak-<timestamp>`（不覆盖已有备份）并 warn，再继续；未知未来字段仍被忽略，
  不引入 `deny_unknown_fields`。
- 兼容性回归 fixture 在 `gpui-app/src/config.rs` 的测试里（旧扁平+分散路径、完整 v1、缺 `[ui]`、
  旧 `thumb_cache_dir`/`download_pictures`、未知未来字段、`version = 99`、损坏文件）；
  改加载/迁移/序列化逻辑时一并更新。

## SQLite

sqlx + sea-query。迁移在 `weiback/migrations/`，**编译期嵌入**，运行时 `sqlx::migrate!()` 自动应用。
加表/加列 = 新增一个 migration 文件，不要改历史文件。

所有数据库升级统一由应用内的 `sqlx::migrate!()` 完成；独立迁移工具 `db-upgrade-tool`
与 `weiback` 的 `internals` 后门已删除。仍停留在 v0.2.x 的旧库需先通过 `v0.3.2-beta`
Release 中的工具完成一次性升级。

## 导出

Tera 模板在 `weiback/templates/`，`include_str!` 嵌入，首次使用时注册（不是构建期预编译）。
`posts_per_html`（默认 200）决定每个 HTML 装多少条；`static_html` 选无 JS 的模板。

## 失败清单（`failed_media.json`）

- 刻意**不进 SQLite**：数据库是用户的备份归档，这份是可随时删的运行态。
- 去重键：图片去 query，livephoto 视频**保留** query（真实地址编码在里面）；最新失败排前；上限 2000 条。
- 写入 = 进程内锁 + tmp+rename；文件损坏或缺失一律当空清单。
- 成功下载会摘除条目；只有**手动重试**失败才 `attempts + 1`（首次失败从 0 起）。
- 记录点在下载 worker 的结果收口（`DownloaderWorker::run`），不在 `PostProcesser`——
  备份任务结束时可能还有下载在飞。
- 重试走 `TaskRequest::RetryFailedMedia`（`None`/空 = 全部），逐条等结果，所以进度条与清单不漂移。
  文件已在本地（上次存成功、清单没清）→ 直接摘掉条目，不再下载；
  「忽略」= 从清单删除，下次备份若仍失败会重新记录（可接受）。

### 文件格式（改 `FailedMediaEntry` 前先看）

```jsonc
{
  "version": 1,
  "entries": [
    {
      "url": "https://wx1.sinaimg.cn/large/abc.jpg",  // 图片去 query；视频保留
      "kind": "picture",                              // picture | video
      "variety": "attached",                          // attached | cover | avatar | other
      "post_id": 1234567890,
      "user_id": 42,                                  // 仅头像条目
      "definition": "Large",                          // 仅附图
      "last_error": "HTTP 404",
      "attempts": 2,                                  // 手动重试失败次数
      "first_failed_at": 1760000000,                  // Unix 秒
      "last_failed_at": 1760001000
    }
  ]
}
```

可选字段用 `skip_serializing_if` 省略；`entries` 缺省为空。
`version` 目前**只写不校验**（读到更高版本也不拒载）——真要改不兼容格式时，先在 `load`
里加判别再改结构。
条目要能重建下载身份（`FailedMediaEntry::to_spec`），所以新增字段必须同时回答
"重试时怎么还原保存路径"。

### 已知边界

| 情况 | 行为 |
|---|---|
| 图片 URL 永久失效（404） | 重试仍失败，`attempts` 递增，用户可忽略 |
| livephoto 视频 URL 带签名，过期 | 同上；对原微博重新备份能拿到新地址 |
| `data_dir` 改动 | 需重启（新目录下另有一份清单） |
| 微博被删除 | 条目不会级联删除；重试时发现无主，失败后手动忽略 |
| 清单被手动删除 | 等价于清空，不影响已备份数据 |

