# 下载失败清单与手动重试

> 实现说明（与代码同步）。改动文件：`weiback/src/{config,media_failure,media_downloader}.rs`、
> `weiback/src/core/{task,task_manager,task_handler,post_processer}.rs`、
> `gpui-app/src/backend/{op,actor}.rs`、`gpui-app/src/app.rs`、
> `gpui-app/src/views/failures/{mod,render}.rs`。

## 1. 数据布局

配置里只保留一个目录项，其余路径全部派生：

```toml
[core]
data_dir = "C:/Users/xxx/AppData/Roaming/weiback"  # 唯一路径配置
db_name  = "weiback.db"                            # 仅文件名
```

```text
<data_dir>/
├── weiback.db          # 备份数据（SQLite）
├── session.json        # 登录会话
├── pictures/           # 图片
├── videos/             # livephoto 视频
└── failed_media.json   # 下载失败清单（可随时删除，不含备份数据）
```

失败清单刻意**不进数据库**：数据库是用户的备份归档，`failed_media.json` 只是运行态记录，
删掉不损失任何已备份内容。旧配置（分散的 `db_path` / `picture_path` / `video_path` /
`session_path`）在加载时自动收敛：以 `picture_path` 的父目录为 `data_dir`（图片按相对路径入库，
换根就读不到），`db_path` 的文件名作 `db_name`，旧会话文件复制到新目录。

## 2. 清单文件

```jsonc
{
  "version": 1,
  "entries": [
    {
      "url": "https://wx1.sinaimg.cn/large/abc.jpg",  // 图片去 query；livephoto 视频保留
      "kind": "picture",                               // picture | video
      "variety": "attached",                           // attached | cover | avatar | other
      "post_id": 1234567890,
      "definition": "Large",
      "last_error": "HTTP 404",
      "attempts": 2,                                   // 手动重试失败次数
      "first_failed_at": 1760000000,
      "last_failed_at": 1760001000
    }
  ]
}
```

- 按 `url` 去重（UPSERT），最新失败排前面，最多 2000 条。
- `user_id` 只有头像条目才有（其余条目省略该字段）。
- 写入走「进程内锁 + 临时文件 rename」，并发下载同时失败不会互相覆盖。
- 文件损坏或不存在都按空清单处理。

## 3. 采集：失败是怎么被记住的

`MediaSpec` 随下载任务一起入队（图片带 `PictureMeta`，视频带 `VideoMeta`），
`DownloaderWorker` 在结果收口处统一处理：

- 成功 → `record_success`：从清单里删掉该 URL；
- 失败 → `record_failure`：写入/更新条目，同时照旧上报 `TaskError`（UI 通知，3 秒节流）。

放在 worker 而不是 `PostProcesser`：下载是异步的，备份任务结束时可能还有下载在跑。

## 4. 重试

- `TaskRequest::RetryFailedMedia(RetryFailedMediaOptions { urls })`（`None` / 空 = 全部）
  → `TaskType::RetryFailedMedia`。
- 每条从清单条目重建 `MediaSpec`，复用与备份完全相同的保存路径；**逐条等待结果**
  （`download_media_with_result`），所以进度条与清单状态不会漂移。
- 文件已在本地（上次保存成功、清单没清）→ 直接摘掉条目，不再下载。
- 失败 → `attempts + 1`，条目保留。
- 忽略 = 从清单删除；下次备份若仍失败会重新记录（可接受）。

## 5. 界面

- 侧边栏新增「下载失败」，条目数 > 0 时带数字徽标。
- 页面：统计（总数 / 图片 / 视频）+「全部重试 / 清空列表 / 刷新」+ 行内「重试 / 忽略」。
- 行内显示：类型、资源名（hover 看完整 URL）、原因（资源不存在 / 网络异常 / 保存失败）、
  重试次数、相对时间。
- 任务进行中全部按钮禁用；任务结束后自动重查（`observe` 检测 busy 由真转假）。
- 失败通知节流：3 秒内只弹一条 sticky，文案指向「下载失败」页。

## 6. 已知边界

| 情况 | 行为 |
|---|---|
| 图片 URL 已永久失效（404） | 重试仍失败，`attempts` 递增，用户可忽略 |
| livephoto 视频 URL 带签名，过期后无法重试 | 同上；可对原微博重新备份获取新地址 |
| `data_dir` 改动 | 需重启（`SaveConfig` 仅记 warn，与 db 一致） |
| 删除微博 | 清单里的条目不会级联删除，可重试时发现无主 → 失败后手动忽略 |
| 清单文件被手动删除 | 等价于清空，不影响备份数据 |
