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

**3）`AsyncApp` 是 `!Send`。**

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
