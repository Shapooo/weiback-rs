# GPUI 事实（gpui-kit 0.13 / gpui-pre 0.3.16）

> 读这篇当：要写或改任何 GPUI 代码，尤其是"渲染不更新""显存只涨不降""类型对不上"。
> 不用读当：只改 Rust 侧逻辑或文档。
> 涉及文件：`gpui-app/src/**`；上游源码是 cargo registry 里的 `gpui-kit-0.13.0`
> 最后核对：2026-12-16（gpui-kit 0.13 / gpui-pre 0.3.16）

## 依赖

- 只依赖 `gpui-kit = "0.13"`（要全量图标再加 `gpui-kit-assets = "0.13"`），
  它 re-export 匹配版本的 GPUI（`use gpui_kit::*`）。
  **不要再加 `gpui` 依赖**——两个版本混用会出现无法解释的类型不匹配。
- 图标要全量 Lucide 目录时用 `gpui-kit-assets::AllAssets`（kit 默认只嵌入组件内部用到的那几个）。
- 底层是 **gpui-pre fork**（kit 0.13 → gpui 0.3.16），不是 crates.io 上的旧版 gpui。API 差异按 fork 算。

## 0.13 升级时踩到的四处

| 变更 | 现状 |
|---|---|
| `WindowBounds::centered` 新增首参 `Option<DisplayId>` | 主窗口与 player 示例各传 `None` |
| `open_window` 改为异步返回 `Task` | 主窗口 `.await.expect`；示例 `detach_and_log_err` 并补 `move` |
| 日期组件底层由 chrono 换成 **jiff** | `Date` → Unix 秒要 `TimeZone::UTC.to_timestamp(..).as_second()`（`jiff` 是直接依赖） |
| `on_scroll_wheel` 废弃 | 改名 `on_scroll` |

## 三条最容易踩的

**1）`cx.notify()` 只重绘 view。**

重绘判定沿 dispatch tree：`prepaint_view` 只为"实现 `Render` **且**被当作元素插入"的实体登记 view 节点。
普通 entity（父视图在 `render` 里把它当方法调）`notify` 只会通知 observer + 标脏窗口，
**不会重画任何东西**——livephoto 的"能解码、画面一动不动"就是这么来的。

反过来也成立：父视图重绘**不重跑子 view 的 `render`**（prepaint 按 view 缓存），
所以传进去的状态变了，要 `cx.notify()` 那个子 view（本项目 `VideoPlayer::set_stage` 就是这么做的）。

**2）框架纹理没有淘汰。**

`ImageSource::Image(..)` / `Render(..)` 进 `sprite_atlas` 后不回收。换图要显式
`window.drop_image(old)`（需要 `&mut Window`，所以在 `render` 里回收上一帧，`stale` 槽）
或 `ImageSource::Image(..).remove_asset(cx)`（灯箱原图用这个）。

**4）禁止嵌套 `Entity::update`（同一 entity 二次租借直接 panic）。**

`Entity::update` 期间该 entity 被 lease 住；在它的回调或 `&mut self, cx: &mut Context<Self>`
方法里再对**同一个** entity 调 `view.update(cx, ..)` / `cx.entity().update(cx, ..)`
（包括经 `ui_bridge::submit_task_action` 间接调用）会 panic：
`cannot update <T> while it is already being updated`（`entity_map.rs` `double_lease_panic`）。
点击类 handler 统一写成关联函数 `fn foo(view: &Entity<Self>, wh: AnyWindowHandle, window: &mut Window, cx: &mut App)`，
`on_click(move |_, window, cx: &mut App| Self::foo(&view, wh, window, cx))` 直接调：
读状态用 `view.read(cx)` 并在同一条语句/块里取完 owned 值释放借用，写状态只在最外层
`view.update(cx, ..)` 一次（`submit_task_action` 内部已负责置忙/清忙的 update）。
`render` 里闭包捕获的 `cx.entity()` 只能给**延迟执行**的回调（`on_click` / `spawn`）用，不能在 `render` 当场 update。

同样的 lease 也罩住 `cx.subscribe` / `cx.observe` / `cx.listener` 的回调：它们由
`invoke_subscriber*` / `invoke_observer*` / `invoke_listener` 以 `subscriber.update(...)` 形式调用，
所以回调里拿 `cx.entity()` 再 `view.read(cx)` / `view.update(cx)` 同样会 panic；
回调里只能直接改 `&mut Self` 字段、`cx.notify()`，或起延迟任务（`spawn_call` / `cx.spawn`）。
`WeakEntity::update` 返回 `Result`（实体已销毁或失败返回 `Err`），只有强 `Entity::update`
才 panic；但强 entity 若正处于某个 update 中同样 panic。

另外，事件回调（`on_click` / `on_mouse_*`）执行时当前窗口已从 `cx.windows` 取出：
此时对**同一窗口**调 `window_handle.update(cx, ..)` 会返回 `Err("window not found")`
（被 `let _ =` 吞掉，表现为提示/聚焦/清理静默不生效）；要操作窗口请用回调给你的
`&mut Window`，或 `window.defer(cx, ..)` / 已 spawn 的异步回调里再 update。

**5）`AsyncApp` 是 `!Send`。**

不能丢进 `tokio::spawn`。方向是反的：tokio 侧算完 → 事件通道 → 前台 `cx.spawn` 里 `cx.update(..)`。
`AnyWindowHandle` 是 `Copy + Send`，可以跨线程带走，再 `handle.update(cx, ..)` 回前台。

## 其他常用事实

- `Entity::update` 直接返回 `R`；只有 `WeakEntity::update` 返回 `Result`。
- `Context::subscribe` 回调 4 个参数 `(view, entity, event, cx)`；`subscribe_in` 5 个（多 `window`）。
- 窗口关闭可被否决：`window.on_window_should_close(cx, |window, cx| -> bool)` 是**同步**的，
  返回 `false` 即取消平台关闭请求。要弹确认框就在这个回调里弹，里面不能 await。
- `img()` 吃 `Image { format, bytes, id }`；`format` 是 gpui-pre 的 `ImageFormat`，
  从 `image::ImageFormat` **显式映射**（`media::image_loader::kit_format`），不要靠 `From`。
  `id` 必须稳定（本项目用 `blob_id + 字节长度 + full`），否则同图重解会多一份常驻纹理。
- `AsyncApp::update` / `read_global` 直接返回值，不是 `Result`。
- 找组件 API 看 gpui-kit 源码（`ref/gpui-kit/crates/story/...` 仅在本地有 checkout 时可用；
  组件路径如 `gpui_kit::component::Icon`、`IconName` 在 `gpui_kit_assets`、
  `with_size`/`.small()` 来自 `Sizable` 需 `use ... as _`）。
