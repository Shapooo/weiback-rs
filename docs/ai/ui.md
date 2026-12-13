# 前端结构（`gpui-app/src/`）

> 读这篇当：加/改页面与组件、改渲染与布局、动图片管线、改关闭拦截。
> 不用读当：动 GPUI API 本身（去 `gpui.md`）；改后端命令（去 `backend.md`）。
> 涉及文件：`app.rs`、`nav.rs`、`prefs.rs`、`views/`、`components/`
> 最后核对：2026-12-13（0d64e4a）

## 分层与叶子

```
main.rs / app.rs      组合根：唯一允许认识所有页面
views/*               页面：组合组件 + 页面自己的状态
components/*          可复用 UI：不 import crate::app，不认识具体页面
prefs / nav / runtime 叶子：零 crate 内依赖
backend/              传输层（见 backend.md）
```

`components` 一旦 import `crate::app`，页面就再也拆不动了。这条比"少写点代码"重要。

## 页面

7 页。元数据只在 `nav.rs::PAGES` 里一行一处（标题/图标/顺序）；
`app.rs` 只留"页面 → 实体"的 `match`（每页是不同 `Entity<T>`，无法表驱动）。
加一页 = 枚举变体 + `PAGES` 一行 + `match` 一臂。

三个重页面按职责拆，其余单文件：

| 页面 | 拆分 |
|---|---|
| `explorer/` | `mod.rs` 状态、`state.rs` 筛选 → `PostQuery`（纯函数）、`ops.rs` 查询与批量动作、`render.rs` 元素 |
| `settings/` | `mod.rs` 生命周期与字段、`form.rs` 校验/dirty/合成 `Config`、`ops.rs` 加载保存、`render.rs` |
| `failures/` | `mod.rs` 状态与重试/清空、`render.rs` + 纯格式化函数（`reason_label`/`media_label`/`ago`） |
| 其余 | `online_backup.rs` / `manage.rs` / `user.rs` / `about.rs` 单文件（+ `common.rs` 小工具） |

规则：`ops.rs` / `render.rs` **不写** `mod.rs` 的字段，只调方法。否则又变成隐式约定。

## 状态与刷新

- 每页一个 `Entity`；`TaskMonitor` 由 `app.rs` 注入（全局任务/下载状态、`is_busy`、`has_pending`）。
- 没有 router：`WeibackApp.current: NavPage`。
- 视图常驻内存、切换不重建 → **进页要主动重查**，都在 `app.rs::navigate`：
  explorer 首次查询、failures reload、user refresh。设置页故意不重载（避免丢弃未保存的编辑）。
- 通知统一走 `ui_bridge::{notify_error, notify_success, notify_info, notify_error_sticky}`；
  任务失败与媒体失败用 sticky（需用户手动关），其余自动消失。

## 图片管线（三段，别绕开）

1. `image_loader`：在途去重（同 `(blob_id, full)` 只发一次请求）+ 分发；完成时按宿主策略刷新
2. `image_cache`：内存 LRU；同 id 复用同一 `Arc`，框架侧纹理也随之命中
3. `thumb_disk`：磁盘缓存（默认 512MB，按 mtime 修剪）；懒生成：内存 → 磁盘 → Actor 取原图再落盘

`AsyncImage` 是普通 entity（**不是 view**），三态 加载中/成图/失败。
刷新时机由宿主决定：卡片实现 `ImageLoadObserver` 做 60ms 尾缘合并，灯箱/独立头像直接 `notify` 自己。
尺寸：卡片显示 `async_image::{THUMB_PX, AVATAR_PX}`（70/36），解码目标 `THUMB_EDGE_*`（140/72，hidpi）。

## 布局

- 列表滚动：`ScrollableElement`（`.overflow_y_scrollbar().id(..)`）；`ScrollbarMode::Scrolling` 在 `main.rs` 设。
- 内容浏览是**近似**瀑布流：等分列 + 轮转分配（flex-wrap 会让同行等高）。真 masonry 要手写列。
- 表单控件：kit `Select` 用 `SelectState::new(vec, Some(IndexPath::default().row(i)))`，
  再 `subscribe_in` 收 `SelectEvent::Confirm`。

## 关闭与退出

`TaskMonitor::has_pending`（任务在跑，或下载在队列/进行中）驱动 `close_guard.rs` 的**同步** veto；
用户确认后置 `confirmed` 再 `cx.quit()`（二次放行，防各平台退出路径重复拦截）。
退出不需要保存任何东西：配置 / session / DB 都是写穿。

## 测试放哪

纯函数进 `state.rs` / `form.rs` / `model.rs` / `acl.rs`：时间归一、截断、筛选映射、校验、角标、`tokenize`。
渲染不测；要验收就跑 `cargo run -p gpui-app`。
