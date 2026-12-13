# 配置、数据目录、SQLite、导出

> 读这篇当：改 `Config` 字段、路径派生、配置迁移、数据库表/迁移、导出模板、失败清单格式。
> 不用读当：只改设置页的控件与布局（去 `ui.md`）；只改任务流程（去 `core.md`）。
> 涉及文件：`weiback/src/config.rs`、`weiback/src/storage/{database,video_storage}.rs`、
> `weiback/migrations/`、`weiback/templates/`、`weiback/src/media_failure.rs`、
> `gpui-app/src/config.rs`、`gpui-app/src/config/store.rs`
> 最后核对：2026-12-13（0d64e4a）

## 只有一个路径

`Config` 对用户只暴露 `data_dir`（+ 可选 `db_name`，只允许文件名），其余全部派生：

```
<data_dir>/weiback.db         db_path()           文件名来自 db_name，非法值回落到 weiback.db
<data_dir>/session.json       session_path()
<data_dir>/pictures/          picture_path()
<data_dir>/videos/            video_path()
<data_dir>/failed_media.json  failed_media_path()
```

改路径规则 = 改 `Config` 上的方法，不要在别处 `join`。
图片在库里存的是**相对路径**，所以 `data_dir` 一换就读不到——这也是迁移时以旧 `picture_path`
的父目录为新根的原因。

已有例外（不要再加）：`dev-mode` 下的 `dev_mode_out_dir`、UI 层的 `thumb_cache_dir`。

## 配置分两层

- `weiback::config::Config`：纯数据，**没有文件 IO、没有全局状态**；由前端注入。
- `gpui-app/src/config.rs`：`AppConfig { version, core, ui }` 的读写与迁移，唯一落盘处。
  运行时副本是 `config::store::ConfigStore`（单写者、tmp+rename、成功才换入）。
- 旧格式（扁平，或 `db_path`/`picture_path`/`session_path` 分散）在加载时收敛成 `data_dir`；
  旧 `video_path` **不读**，由 `data_dir` 重新派生；旧会话文件复制到新位置。
  见 `config::migrate_split_paths`。

## SQLite

sqlx + sea-query。迁移在 `weiback/migrations/`，**编译期嵌入**，运行时 `sqlx::migrate!()` 自动应用。
加表/加列 = 新增一个 migration 文件，不要改历史文件。

`tools/db-upgrade-tool` 只处理 v0.2.x → v0.3.x，且绕开 `Storage` 直调 `weiback::internals`
（`internal-models` feature）。这是唯一后门，别扩散——`tools` 是临时 crate，随时可能删。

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

