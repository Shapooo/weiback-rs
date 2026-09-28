# GPUI 迁移待完成事项

> 状态以 GPUI 实现为准，对照物为 `tauri-app`（legacy）同名功能。
> kit 自带即用：`Notification`（通知）、`Pagination`（分页）、
> `Select`（下拉）、`Scrollable`（滚动区）、`Skeleton`（骨架屏）、
> `DatePicker`、`Avatar` —— 均不需自造。

## 已完成（对照 Tauri 功能）

- [x] 后端接入层 `backend.rs` — Actor 命令通道（25 命令变体）+ 事件泵 + 会话恢复门控
- [x] 设置页读写 `Config`（加载/保存/重置 + 校验上屏 + 脏检查禁用按钮 + 路径选择 + 暗色即时切换）
- [x] 用户页三段式（手机号 → 验证码 OTP → 已登录）+ 会话恢复 + 进页重查
- [x] 在线备份页（用户备份 + 收藏备份 + 取消收藏 + 用户下拉候选）
- [x] 数据维护页（4 种清理长任务）
- [x] `components/user_selector.rs` — 单输入框 + 即时下拉候选（`base::Popup`
  锚在输入框下，用户名前缀匹配；无选中纯数字按 UID 直传；同步 `resolve_uid`）
- [x] 日志分级（`tracing`，约定见 `main.rs`）：error=后端失败，warn=校验失败/
  未实现（配 `// TODO`），info=关键操作提交，debug=状态流转；默认
  `warn,weiback=info,weiback_gpui=info`，`RUST_LOG` 可覆盖；无 `println!` 残留
- [x] `components/post_card.rs` — 帖子卡片（头像/富文本正文/转发/缩略图 + 单卡操作）
- [x] 内容浏览：筛选查询 + 瀑布流 + 分页 + 骨架屏
- [x] 全页面 `GroupBox::outline` 外框统一样式 + 滚动条常显
- [x] 结构规约：单页常量下沉、`render` 只组合（`render_*` 小方法）、`on_click`
  闭包只转发到动作方法、async 进自由函数；`explorer/`、`settings/` 已拆
  `mod.rs`（状态+渲染）+ `ops.rs`（查询/加载逻辑）；`components/ui.rs`
  放无状态原子件（`hint_line`、`busy_label`）

## 内容浏览页剩余

> 已全部完成，见阶段 2（批量操作）与阶段 3（富文本/单卡操作/预览/灯箱/
> 跳页/时区/转发图）。其余未开工项见阶段 4。

## 其他页面剩余

- [ ] 设置页：脏检查禁用按钮、路径选择器（`rfd`）、`dark_mode` 接主题系统
- [ ] 用户页：进页重查登录态（现只在启动查一次，见 AGENTS 会话门控节）
- [ ] 关于页：~~检查更新（`reqwest` 调 GitHub Releases API）~~（暂缓：待定交互与分发口径）、项目主页/RELEASES 外链（`cx.open_url`，已接线）

## 下一步方案（建议顺序，理由见后）

> 总原则：先补"做了就有反馈"的任务可见性，再补内容浏览深度，最后收尾小项。
> 每个阶段独立可合入；新代码沿用既有规约（薄 render、动作方法、`ops.rs`、分级日志）。

### 阶段 1：任务可见性（已完成）

- [x] 任务进度条（`components/task_monitor.rs`，内容区顶部，描述 + `Progress` 条 + p/t，空闲隐藏）
- [x] 任务完成/失败全局提示 + 媒体失败常驻提示（`notify_error_sticky`）
- [x] 下载器状态行（下载中 URL 截断 + 队列数，空闲隐藏）
- [x] 全局任务运行时禁用（三页订阅 monitor；本地 `busy` 保留作乐观状态）

理由：现在所有长任务都是"点了只靠通知"，用户不知道跑没跑、跑到哪；
后端推送现成，前端只是缺订阅渲染，是投入产出比最高的缺口。

### 阶段 2：内容浏览批量操作（已完成）

- [x] 导出 HTML（GPUI 原生目录对话框 + `ExportJobOptions` 组装；取消则 info 提示）
- [x] 重备份筛选结果 / 重备份缺失图片（复用 `collect_filters` 全量查询，后端命令现成）

理由：后端命令与筛选产物都现成，只是把三个 `warn!` 桩填实；做完则浏览页
除富文本外基本追平 Tauri。（已完成：`075ef57`，目录选择改用 GPUI 原生
对话框，未引入 `rfd` 依赖。）

### 阶段 3：内容浏览深度（已完成）

- [x] 全文预览弹窗（卡片展开模式 + 受控 `base::Dialog`，ESC/背景关闭）
- [x] 大图灯箱（独立 Entity：原图 + 滚轮缩放 + 放大拖拽 + 点击/背景/ESC 关闭；livephoto 只显示封面）

- [x] 富文本正文（`components/rich_text.rs`：分词正则复用 `weiback::utils`
  原文；链接/@/话题主题色 + `open_url`；表情行内图，失败回退原文；
  预览按段截断 200 字替代 `line_clamp`）
- [x] 单卡操作（重备份 / 原文外链 / 删除内联二次确认；删除后回调刷新当前页）
- [x] 转发原图展示（后端 `extract_standalone_images` 已把转发的图并进
  `standalone_pics`，卡片底部统一渲染；与 Tauri 一致，无需前端改动）
- [x] 跳页输入 + 日期过滤本地时区对齐（状态行页码输入，回车/按钮跳页；
  卡片时间改本地 `YYYY-MM-DD HH:MM`）

### 阶段 4：收尾（穿插做）

- [x] 关于页外链（`cx.open_url`，无需新依赖；检查更新暂缓）
- [x] 设置页：脏检查禁用按钮、路径选择器（GPUI 原生对话框，与导出页共用）、`dark_mode` 接主题（即时切换，不持久化）
- [x] 用户页进页重查登录态（`navigate` 切页时触发；设置页不重载以免丢弃未保存编辑）
- [x] 图片 LRU 缓存（`components/image_cache.rs`：`lru` crate 排序 + 字节/条目双上限；`AsyncImage` 命中即复用同一 `Arc<Image>`，DB 重读与 GPU 重传一次解决）
- [ ] 关闭确认对话框（暂缓：gpui-pre 无窗口关闭 veto API，点 X 直接关进程，做不了 Tauri 版 `onCloseRequested` 拦截；待框架支持）、更新提示横幅（暂缓：等检查更新恢复，有数据源再做）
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
