# 前端结构（`gpui-app/src/`）

> 读这篇当：加/改页面与组件、改渲染与布局、动图片管线、改关闭拦截。
> 不用读当：动 GPUI API 本身（去 `gpui.md`）；改后端命令（去 `backend.md`）。
> 涉及文件：`app.rs`、`nav.rs`、`prefs.rs`、`views/`、`components/`、`media/`
> 最后核对：2026-12-16

## 分层与叶子

```
main.rs / app.rs      组合根：唯一允许认识所有页面
views/*               页面：组合组件 + 页面自己的状态
components/*          可复用 UI：不 import crate::app，不认识具体页面
media/*               图片管线与磁盘缓存（非 UI 基础设施）
prefs / nav / runtime 叶子：零 crate 内依赖
backend/              传输层（见 backend.md）
```

`components` 一旦 import `crate::app`，页面就再也拆不动了。这条比"少写点代码"重要。

目录归属：`components/` 只放可复用视觉组件；`media/` 放图片加载/缓存/磁盘缓存
（`image_loader`、`image_cache`、`thumb_disk`），它们不认识页面和布局，
可被 `components` 与 `views` 调用，新基础设施代码不要再塞回 `components/`。

## 页面

7 页。元数据只在 `nav.rs::PAGES` 里一行一处（标题/图标/顺序）；
`app.rs` 只留"页面 → 实体"的 `match`（每页是不同 `Entity<T>`，无法表驱动）。
加一页 = 枚举变体 + `PAGES` 一行 + `match` 一臂。

重页面按职责拆，其余单文件：

| 页面 | 拆分 |
|---|---|
| `explorer/` | `mod.rs` 状态、`state.rs` 筛选 → `PostQuery` 与瀑布流列数（纯函数 + 单测）、`ops.rs` 查询/批量动作/导出任务参数、`render.rs` 元素 |
| `settings/` | `mod.rs` 生命周期与字段、`form.rs` 校验/dirty/`SettingsPatch`、`ops.rs` 同步读 store/保存/选目录、`render.rs` |
| `failures/` | `mod.rs` 状态与重试/清空、`model.rs` 纯格式化函数（`reason_label`/`media_label`/`ago`）+ 单测、`render.rs` 元素 |
| `user/` | `mod.rs` 视图与异步流程、`state.rs` 登录阶段迁移与手机号校验（纯函数 + 单测） |
| `online_backup/` | `mod.rs` 视图与异步流程、`state.rs` 页数解析/备份类型映射/忙判定（纯函数 + 单测） |
| `manage/` | `mod.rs` 状态与生命周期、`ops.rs` 任务参数构造/提交/缩略图清理、`render.rs` `CardSpec` 表/卡片/确认弹窗 |
| 其余 | `about.rs` 单文件（+ `common.rs` 小工具） |

规则：`ops.rs` / `render.rs` **不写** `mod.rs` 的字段，只调方法。否则又变成隐式约定。
任务参数构造（`TaskRequest` / 导出 `ExportJobOptions` 等）放页面 `ops.rs` 的纯函数里，
渲染闭包只调 `ops`，不就地拼选项。

设置页同步读 `config::snapshot()`，表单只保留一份 `AppConfig` 基线（不再另存缩略图快照）；
保存经 `SettingsPatch` → `config::update` 只应用表单管理的字段，`data_dir` / `db_name` /
`sdk_config` 标“重启后生效”。

## 组件拆分

- `components/` 只保留视觉组件与组件的纯展示模型；图片管线与缓存不在其中（见 `media/`）。
- `components/status_bar.rs`：底部状态栏外壳（后端三态 + 任务进度 + 计数/下载概要），
  接收 `&TaskMonitor` 渲染，不 import `crate::app`。外壳拼装归 `components/`（与 `sidebar.rs`
  对称），`task_monitor/render.rs` 只管自身状态片段。
- `components/task_monitor/`：`state.rs` 纯状态与快照差分/节流/淡出（无 gpui 依赖，含单测）、
  `render.rs` 渲染函数（接 `&TaskMonitor`，状态栏中央/右侧与侧边栏下载列表调用）、
  `mod.rs` 只做模块组织与再导出（`TaskMonitor` 本体不挂渲染方法）。
- `components/post_card/`：`model.rs` 纯展示模型、`actions.rs` 单卡动作编排 +
  点击冒泡边界契约（`isolated` 必读）、`mod.rs` 卡片状态 + 渲染 + 回调接线。

## 状态与刷新

- 每页一个 `Entity`；`TaskMonitor` 由 `app.rs` 注入（全局任务/下载状态、`is_busy`、`has_pending`）。
  它只管状态与展示，**不负责调度**——调度在 `weiback` 的 `TaskManager` 与 backend actor。
  渲染是自由函数（`task_monitor::render_*`），状态由 `TaskMonitor` 自身方法维护。
- 没有 router：`WeibackApp.current: NavPage`。
- 视图常驻内存、切换不重建 → **进页要主动重查**，都在 `app.rs::navigate`
  （经私有 `on_enter` 穷举 `match` 分发，不写 `_ => {}`，新增页面时编译器强制确认进页行为）：
  explorer 首次查询、failures reload、user refresh。设置页故意不重载（避免丢弃未保存的编辑）。
- 通知统一走 `ui_bridge::{notify_error, notify_success, notify_info, notify_error_sticky}`；
  任务失败与媒体失败用 sticky（需用户手动关），其余自动消失。

## 下载失败页（`views/failures/`）

- 数据来自 `call(ListFailedMedia)`；动作是 `call(ClearFailedMedia)` 与
  `call(StartTask(TaskRequest::RetryFailedMedia))`，本页不碰文件。
- 侧边栏徽标：`count() > 0` 时显示数字，值由 `app.rs` 读 `FailuresView::count()` 填进 `SidebarModel`。
- 页面：统计行（共 N 项 · 图片 x · 视频 y）+「全部重试 / 清空列表 / 刷新」+ 行内「重试 / 忽略」。
- 行内：类型、资源名（hover 看完整 URL）、原因、重试次数、相对时间；
  原因由 `reason_label` 按错误串归类（资源不存在 / 网络异常 / 保存失败 / 下载失败）。
- 本页 busy 或全局 `TaskMonitor::is_busy()` 时全部按钮禁用；`observe` 检测 busy 由真转假 → 自动重查。
- 失败通知走 sticky 且 3 秒节流（`TaskMonitor::should_notice_error`），文案指向本页。

## 图片管线（`media/`，三段，别绕开）

1. `media::image_loader`：在途去重（同 `(blob_id, full)` 只发一次请求）+ 分发；完成时按宿主策略刷新
2. `media::image_cache`：内存 LRU；同 id 复用同一 `Arc`，框架侧纹理也随之命中
3. `media::thumb_disk`：磁盘缓存（默认 512MB，按 mtime 修剪，目录由 `prefs::default_thumb_dir()` 派生）；懒生成：内存 → 磁盘 → Actor 取原图再落盘；开关/上限每次从 `config::store` 唯一副本读

`AsyncImage` 是普通 entity（**不是 view**），三态 加载中/成图/失败。
刷新时机由宿主决定：卡片实现 `ImageLoadObserver` 做 60ms 尾缘合并，灯箱/独立头像直接 `notify` 自己。
尺寸：卡片显示 `async_image::{THUMB_PX, AVATAR_PX}`（70/36），解码目标 `THUMB_EDGE_*`（140/72，hidpi）。

## 布局

- 列表滚动：`ScrollableElement`（`.overflow_y_scrollbar().id(..)`）；`ScrollbarMode::Scrolling` 在 `main.rs` 设。
- 内容浏览是**近似**瀑布流：等分列 + 轮转分配（flex-wrap 会让同行等高）。真 masonry 要手写列。
  列数计算是纯函数 `explorer::state::column_count(viewport_w, card_count)`：只收数值，不接
  `&Window`，`render` 传 `window.viewport_size().width`。
- 表单控件：kit `Select` 用 `SelectState::new(vec, Some(IndexPath::default().row(i)))`，
  再 `subscribe_in` 收 `SelectEvent::Confirm`。

## 关闭与退出

`TaskMonitor::has_pending`（任务在跑，或下载在队列/进行中）驱动 `close_guard.rs` 的**同步** veto；
用户确认后置 `confirmed` 再 `cx.quit()`（二次放行，防各平台退出路径重复拦截）。
退出不需要保存任何东西：配置 / session / DB 都是写穿。

## 测试放哪

纯函数进 `state.rs` / `form.rs` / `model.rs` / `acl.rs`：时间归一、截断、筛选映射、校验、角标、`tokenize`。
渲染不测；要验收就跑 `cargo run -p gpui-app`。
