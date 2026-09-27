# GPUI 迁移待完成事项

> 状态以 GPUI 实现为准，对照物为 `tauri-app`（legacy）同名功能。
> kit 自带即用：`Notification`（通知）、`Pagination`（分页）、
> `Select`（下拉）、`Scrollable`（滚动区）、`Skeleton`（骨架屏）、
> `DatePicker`、`Avatar` —— 均不需自造。

## 已完成（对照 Tauri 功能）

- [x] 后端接入层 `backend.rs` — Actor 命令通道（25 命令变体）+ 事件泵 + 会话恢复门控
- [x] 设置页读写 `Config`（加载/保存/重置 + 校验上屏）
- [x] 用户页三段式（手机号 → 验证码 OTP → 已登录）+ 会话恢复
- [x] 在线备份页（用户备份 + 收藏备份 + 取消收藏 + 联想）
- [x] 数据维护页（4 种清理长任务）
- [x] `components/user_selector.rs` — 单输入框 + 即时下拉候选（`base::Popup`
  锚在输入框下，用户名前缀匹配；无选中纯数字按 UID 直传；同步 `resolve_uid`）
- [x] 日志分级（`tracing`，约定见 `main.rs`）：error=后端失败，warn=校验失败/
  未实现（配 `// TODO`），info=关键操作提交，debug=状态流转；默认
  `warn,weiback=info,weiback_gpui=info`，`RUST_LOG` 可覆盖；无 `println!` 残留
- [x] `components/post_card.rs` — 帖子卡片 MVP（纯展示：头像/正文/转发/缩略图）
- [x] 内容浏览：筛选查询 + 瀑布流 + 分页 + 骨架屏
- [x] 全页面 `GroupBox::outline` 外框统一样式 + 滚动条常显
- [x] 结构规约：单页常量下沉、`render` 只组合（`render_*` 小方法）、`on_click`
  闭包只转发到动作方法、async 进自由函数；`explorer/`、`settings/` 已拆
  `mod.rs`（状态+渲染）+ `ops.rs`（查询/加载逻辑）；`components/ui.rs`
  放无状态原子件（`hint_line`、`busy_label`）

## 内容浏览页剩余（按优先级）

- [ ] 富文本正文：URL / @ / 话题链接化，`[表情]` → 表情图片（对标 `PostDisplay.tsx processText` + `Emoji.tsx`）
- [ ] 单卡操作：重备份 / 原文外链 / 删除（浅层/深层确认对标 `PostDisplay` dialog）
- [ ] 批量操作：导出 HTML（目录选择）/ 重备份筛选结果 / 重备份缺失图片
- [ ] 全文预览弹窗（对标 `PostPreviewModal.tsx`）
- [ ] 大图灯箱（对标 `FullSizeImage.tsx`：缩放/拖拽/ESC + livephoto 播视频）
- [ ] 跳页输入（分页条只有页码）
- [ ] 日期过滤 UTC/本地时区对齐（现用 UTC 天边界，Tauri 用本地）
- [ ] 转发原图展示（现只展示主帖图）

## 其他页面剩余

- [ ] 设置页：脏检查禁用按钮、路径选择器（`rfd`）、`dark_mode` 接主题系统
- [ ] 用户页：进页重查登录态（现只在启动查一次，见 AGENTS 会话门控节）
- [ ] 全局任务运行时禁用按钮（在线备份/数据维护页；等任务状态条，现靠后端互斥报错 + 本地 busy）
- [ ] 关于页：检查更新（`reqwest` 调 GitHub Releases API）、项目主页/RELEASES 外链（`open` crate，有 `warn!` + TODO 桩）

## 下一步方案（建议顺序，理由见后）

> 总原则：先补"做了就有反馈"的任务可见性，再补内容浏览深度，最后收尾小项。
> 每个阶段独立可合入；新代码沿用既有规约（薄 render、动作方法、`ops.rs`、分级日志）。

### 阶段 1：任务可见性（约 1～2 天，优先级最高）

- [ ] 任务进度条（对标 `GlobalTaskProgress.tsx`）：`BackendEvent::TaskUpdated`
  已在事件泵里，前端只需一个常驻条（放 `Root` 下方或各页顶部）订阅显示
  `description + progress/total`；空闲时隐藏
- [ ] 任务完成/失败全局提示 + 媒体失败常驻提示（`Notification().autohide(false)`，
  对标 Tauri 常驻错误）：完成后 `notify_success`，失败 `notify_error` 常驻
- [ ] 下载器状态行（对标 `MediaDownloaderStatus.tsx`）：`DownloaderStatus`
  已有推送，接一个小状态行即可
- [ ] 全局任务运行时禁用：有了进度条后，各页按钮按"有任务在跑"统一禁用，
  替代现在各页自管的 `busy`（`busy` 保留作乐观状态，数据源换成全局任务态）

理由：现在所有长任务都是"点了只靠通知"，用户不知道跑没跑、跑到哪；
后端推送现成，前端只是缺订阅渲染，是投入产出比最高的缺口。

### 阶段 2：内容浏览批量操作（已完成）

- [x] 导出 HTML（GPUI 原生目录对话框 + `ExportJobOptions` 组装；取消则 info 提示）
- [x] 重备份筛选结果 / 重备份缺失图片（复用 `collect_filters` 全量查询，后端命令现成）

理由：后端命令与筛选产物都现成，只是把三个 `warn!` 桩填实；做完则浏览页
除富文本外基本追平 Tauri。（已完成：`075ef57`，目录选择改用 GPUI 原生
对话框，未引入 `rfd` 依赖。）

### 阶段 3：内容浏览深度（进行中）

- [x] 富文本正文（`components/rich_text.rs`：分词正则复用 `weiback::utils`
  原文；链接/@/话题主题色 + `open_url`；表情行内图，失败回退原文；
  预览按段截断 200 字替代 `line_clamp`）
- [ ] 单卡操作：重备份 / 原文外链（`open` crate）/ 删除（浅层/深层确认对标
  `PostDisplay` dialog）
- [ ] 全文预览弹窗（对标 `PostPreviewModal.tsx`）
- [ ] 大图灯箱（对标 `FullSizeImage.tsx`：缩放/拖拽/ESC；livephoto 播视频可后置）
- [ ] 转发原图展示（现只展示主帖图）
- [ ] 跳页输入 + 日期过滤 UTC/本地时区对齐（两个小修，可插空做）

### 阶段 4：收尾（穿插做）

- [ ] 关于页外链 + 检查更新（`open` + `reqwest` GitHub Releases API，半天量级）
- [ ] 设置页：脏检查禁用按钮、路径选择器（`rfd`，与导出页共用）、`dark_mode` 接主题
- [ ] 用户页进页重查登录态
- [ ] 图片 LRU 缓存（现每次重拉 blob；先确认是否真卡，再决定做不做）
- [ ] 关闭确认对话框（任务/下载中拦截退出）、更新提示横幅
- [ ] GPUI release CI、中文字体打包验证、暗色/亮色全量适配（发布前集中做）

## 全局基础设施剩余（细化，见阶段 1/4）

- [x] 任务进度条（`components/task_monitor.rs`：内容区顶部，描述 + `Progress` 条 + p/t，空闲隐藏）
- [x] 下载器状态（同任务条：下载中 URL（截断）+ 队列数，空闲隐藏）
- [x] 任务完成/失败全局提示 + 媒体失败常驻提示（`notify_error_sticky`，`autohide(false)`）
- [x] 全局任务运行时禁用按钮（三页订阅 monitor，`observe` 自动重渲染；本地 busy 保留作乐观状态）

（关闭确认、更新横幅、LRU 见阶段 4；发布三件套见下节）

## 资源/发布

- [ ] GPUI release CI（现只有 Tauri `release.yml`）
- [ ] 中文字体打包验证（现依赖系统字体）
- [ ] 暗色/亮色主题全量适配
