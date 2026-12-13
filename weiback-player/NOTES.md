# 实现记录与学习笔记

这份文档记录 **livephoto 播放功能**的实现过程，重点写三件事：

1. 每一步**为什么这么做**（以及为什么不那么做）；
2. 踩到的**具体坑**：现象 → 原因 → 处置；
3. 术语与代码地图，方便你以后自己改。

进度与待办在 [`TODO.md`](./TODO.md)；本文件是**只增不改的决策日志**，认知变了就追加新条目并注明推翻哪条旧决策。

建议阅读顺序：第 1 节（问题是什么）→ 第 3 节（管线全景）→ 第 4 节（决策）→ 第 5 节（坑）。
想直接动手改代码，看第 8 节的代码地图。

---

## 1. 问题：为什么“live 图只能看静态图”

> **状态：已修复。** 本节保留的是 2026-10 的排查现场（当时的断点、当时的命令名）。
> 当前实现见第 3 节管线全景与 D12（打开即播）、K14/K15（“能解码、画面不动”的两个坑）。
> 下表中的 `BackendCommand` 枚举已在 2026-12 重构中删除，现在是 `gpui-app/src/backend/op.rs`
> 里的一批操作结构体；livephoto 走的是 `GetVideoPath`（本地路径），不是 `GetVideoBlob`。

先排除一个常见误判：**这不是“视频没下载下来”**。

排查路径（也是以后遇到同类问题的标准动作）：

| 环节 | 位置 | 结论 |
|---|---|---|
| 下载 | `weiback/src/core/post_processer.rs::handle_livephoto_video` | 已实现，独立于图片下载 |
| 落盘 | `weiback/src/storage/video_storage.rs` | `<data_dir>/videos/<host>/<file>.mov` + `video` 表 |
| 读取 | `Core::get_video_blob` → `BackendCommand::GetVideoBlob`（当时的命名） | 通道已存在，注释写着 “Reserved for the upcoming live-photo video playback” |
| 展示 | `gpui-app/src/components/lightbox.rs` | **当时的断点**。注释：`livephoto/视频当前只显示封面（后续步骤再接播放）` |

再确认一下**素材本身是什么**（实测，2026-10）：

```text
GET https://video.weibo.com/media/play?livephoto=https%3A//us.sinaimg.cn/xxxx.mov
→ 302 Location: https://livephoto.us.sinaimg.cn/xxxx.mov?Expires=...&ssig=...
→ 200, Content-Type: application/octet-stream, 1,145,836 bytes
   文件头: 00000014 'ftypqt  '          → QuickTime MOV
   视频轨: avc1 / avcC                   → H.264
   音频轨: mp4a / esds                   → AAC
   mvhd: timescale=600, duration=1461    → 2.44 秒
```

三条结论直接决定了后面所有选型：

1. **不是 HEVC**。不用赌 Windows 的 HEVC 扩展。
2. **带音轨**（AAC）。"真播放"若要声音，还得再解决音频输出；v1 明确静音。
3. **1.1MB / 2.44s / 30fps → 约 73 帧**。短片，但**绝不能全量预解**（算账见 D9）。

所以真正缺的是：**一个把 MOV 变成一帧帧像素的东西，以及一个按时间把帧推到屏幕上的节拍器**。

---

## 2. 播放器到底要自己造哪三件东西

浏览器里写 `<video src="x.mov">` 就完事，是因为浏览器替你做完了这三层：

```text
① 解封装 + 解码（demux + decode）   ← 需要编解码器
② 帧 → 纹理（GPU upload）           ← 需要图形 API；GPUI 有（RenderImage）
③ 时钟（何时显示哪一帧 / A-V 同步）  ← 需要节拍器；GPUI 没有
```

GPUI 只提供了 ②：`RenderImage`（一袋 RGBA 帧 + 每帧延迟）和它上面的 `img()`。
①③ 在 GPUI 里**完全没有对应物**（它是个编辑器 UI 框架，不是媒体框架）。

这正是本项目所有难点的根：**你以为在“加一个播放器组件”，其实是在补一层媒体栈**。

### 解码器归谁：三种格局

| 格局 | 谁提供解码器 | 真实例子 | 你的代价 |
|---|---|---|---|
| 自带 | 打进安装包 | Chrome/Edge/Electron 自带的 `ffmpeg.dll` / `libffmpeg.so`（Chromium 用 `ffmpeg_branding="Chrome"` + `proprietary_codecs=true` 打开 H.264/AAC） | 体积 + 构建/许可 |
| 借运行时 | 别人的安装包 | Tauri 在 Windows 用 WebView2（= Edge 运行时，自带 ffmpeg）；Win10/11 基本预装 | 依赖外部组件版本 |
| 借系统 | 操作系统 | Tauri 在 macOS 用 WKWebView → AVFoundation/VideoToolbox；Linux 的 WebKitGTK → GStreamer 插件 | 三平台各写一套；系统缺就哑火 |

**关键反例**：Windows N/KN 版**没有** Media Foundation 和 H.264/AAC 编解码器（要装 Media Feature Pack）。所以"借系统"那条路在 N 版上必挂；而 Chromium 系因为自带 ffmpeg 反而不受影响。Linux 桌面同理：WebKitGTK 缺 `gst-libav` 就播不了视频——这就是"让用户自己装解码器"的真实案例。

**结论**：没有"不需要解码器"的方案，只有"解码器放在哪"的选择。跨三平台 + 要一致体验 ⇒ 自带（见 D1）。

---

## 3. 管线全景

```text
   <data_dir>/videos/host/xxx.mov
              │
              │  ffmpeg -i  (stderr 里读尺寸/旋转/时长)          ← probe.rs
              ▼
        Probe { w, h, rotation, duration }
              │  旋转换轴 + 等比缩到长边≤1280 + 宽高取偶数         ← ffmpeg.rs::target_size
              ▼
   ffmpeg -i x.mov -an -vf scale=720:1280 -r 24 -f rawvideo -pix_fmt rgba -
              │  stdout：无帧头，纯像素流，每帧 720*1280*4 字节
              │  stderr：另起线程读空（否则阻塞，见 K1）
              ▼
   FfmpegSource::next_frame() -> Option<Frame{ rgba, w, h, index }>     ← ffmpeg.rs
              │  有界通道(4) + 阻塞 send：消费多快、解码就多快           ← player.rs
              │  （注意：喂给解码器的是**文件路径**，不是视频字节，见 D10）
              ▼
   Player::poll() -> Frame | Pending | Finished                        ← player.rs
              │  按 1/fps 的节拍取
              ▼
   [gpui-app]  RenderImage::new([image::Frame(RgbaImage, Delay)])      ← P4
              │  每帧一个新 RenderImage，换帧后 window.drop_image(旧)
              ▼
            img(ImageSource::Render(arc)) → GPU 纹理 → 屏幕
```

注意两处"不是显然"的地方：

- **尺寸是我们先算好再告诉 ffmpeg 的**，不是让它自适应。因为 rawvideo 流里没有帧边界，必须精确知道每帧多少字节才能切。详见 D7/K7。
- **ffmpeg 的 stdout 和 stderr 都要主动消费**。stdout 是数据、stderr 是日志；任何一路堵住都会卡住进程。详见 K1。

---

## 4. 关键决策（重点看这一节）

每条给出：背景 → 选择 → 备选与放弃理由 → 代价 → 怎么验证。

### D1 解码器用**子进程 ffmpeg**，不用链接库

- **背景**：GPUI 无解码器；三平台发行；要用 H.264/AAC。
- **选择**：把 `ffmpeg` 当外部可执行文件，`spawn` + 管道读 `rawvideo`。
- **备选**：
  - `ffmpeg-next`（FFI 链接）：Windows 要预编译 shared + `FFMPEG_DIR`，发布带 DLL，构建期 C 依赖（本项目已为 turbojpeg 装了 cmake+nasm，再叠 FFmpeg 会劝退贡献者）。
  - Media Foundation（Windows 原生）：零打包，但只覆盖 Windows；macOS/Linux 要另写 AVFoundation/GStreamer；N 版还缺组件。
  - 纯 Rust（`openh264` + `mp4` crate）：零外部分发，但要自己处理 avcC/SPS-PPS/DPB/POC，工作量与出错面都远超收益。
- **代价**：安装包 +N MB；每次播放 50~150ms 进程启动；seek 不方便。
- **验证**：`examples/probe.rs` 看解码总耗时是否远小于实时（是，见第 7 节实测）。

### D2 **绝不查 `PATH`**，只认白名单

- **背景**：用户机器上可能有别的 ffmpeg。
- **选择**：`env:WEIBACK_FFMPEG` → 开发期 assets → exe 同目录 → macOS Resources → `/usr/lib/weiback`；全失败则报错并**列出所有尝试过的路径**。
- **理由**：错版本的症状（缺解码器、参数不认、输出格式不同）极难复现，宁可明确失败。
- **代价**：安装包必须真的带上二进制（P6 的打包校验因此必须有）。

### D3 帧走 **rawvideo RGBA**，不走图片编码

- **背景**：现有图片管线是 `Image { format, bytes }` → 框架解码。
- **选择**：`-f rawvideo -pix_fmt rgba`，每帧就是 `w*h*4` 字节。
- **理由**：走 `Image` 等于每帧 PNG 编码一次。2.44s×24fps ≈ 59 帧，每帧几十毫秒 → 必然卡。rawvideo 是"零编码，直接把解码器输出搬过来"。
- **代价**：数据量大（见 D9 的账），但内存只保留 1~5 帧，可控。
- **注意**：`rgba` 的字节顺序是 R,G,B,A，正好等于 `image::RgbaImage` 的布局，UI 侧不用 swizzle。若改成 `bgra` 就要多一次通道交换。

### D4 用 `-r 24` 把 VFR **重采样成 CFR**，而不是实现 VFR 时间轴

- **背景**：真实视频的帧间隔不均匀（30fps 标称但时间戳抖动），理想播放要按每帧 PTS 调度。
- **选择**：让 ffmpeg 输出恒定帧率（`-r`），播放端只需固定节拍 `1/fps`。
- **理由**：livephoto 只有两三秒，恒定节拍照样看不出差别，却省掉整条"PTS → 时间轴 → 丢帧/补帧"的逻辑。**这是本实现最大的一处"故意简化"**。
- **代价**：极少数帧被复制/丢弃（`-r` 会做帧混合/选择）。
- **何时要推翻**：做长视频 + 音频时（音频是主时钟，视频必须按 PTS 追帧）。见 TODO P8。

### D5 **背压即节拍**：有界通道容量 4，`send` 阻塞

- **背景**：解码线程远快于播放（实测解码一段 2.4s 素材只要百毫秒级），若不限流，会瞬间把整段解完囤进内存；若用无界通道还会累积延迟。
- **选择**：`sync_channel(4)`，解码线程 `send` 阻塞。UI 取多快，解码就多快。
- **由此免费得到**："暂停"= 不再取帧（不需要控制指令、不需要共享状态机、没有竞态）。
- **代价**：UI 卡顿时会整体慢半拍（不会丢帧，也不会追平）。短片可接受。
- **替代方案（未采用）**：`try_send` + 满了丢帧。那是**长视频/音频主时钟**场景的做法（宁可丢画面也要跟上时间），现在用会白白丢内容。
- **验证**：`player.rs` 的 `poll()` 三态；灯箱里缩放/拖拽时停止取帧即为暂停。

### D6 探测复用 **`ffmpeg -i` 的 stderr**，不额外分发 ffprobe

- **选择**：解析 `Stream #0:0: Video: ..., 720x1280 [SAR 1:1 DAR 9:16], ..., 30 fps` 与 `Duration: 00:00:02.44`。
- **理由**：省一个可执行文件（ffprobe 体积与 ffmpeg 同量级）；这行输出十几年没变。
- **代价**：文本解析，需防御性写法。已用单测覆盖三类陷阱：
  1. `(avc1 / 0x31637661)` 里的十六进制不能被当成 `宽x高`（要求两侧都是 2~5 位十进制且在合理范围）；
  2. `SAR 1:1 DAR 9:16` 不含 `x`，不干扰；
  3. **display matrix 旋转**：`rotation of -90.00 degrees` 必须让宽高**互换**，否则竖屏 live 图被压扁。老封装写作 `rotate : 90`，两种都认。
- **验证**：`probe.rs` 的 6 个单测（不需要真 ffmpeg）。

### D7 目标尺寸**我们自己算**：长边上限 + 宽高取偶数

- **理由**：
  - rawvideo 无帧头，必须预知每帧字节数（D3/K7）；
  - `max_edge=1280` 把内存与上传带宽压住（720p 一帧 3.5MB；1080p 要 8MB）；
  - **偶数**：yuv420p 的色度是 2×2 下采样，奇数尺寸缩放/转换在部分构建上会报错或半像素偏移。
- **代价**：等比缩小时会略小（不影响观感，灯箱显示尺寸本来就远小于原始）。

### D8 接口保持**同步阻塞**，不引入 async runtime

- **理由**：解码是 CPU 密集 + 阻塞 IO（读管道）。放进 tokio 反而要处处 `spawn_blocking`，还得让 gpui 的前台执行器和 tokio 互转。
- **代价**：调用方要自己安排线程（gpui-app 用后台线程/`background_executor`）。
- **收益**：crate 无 tokio/gpui 依赖，单测秒跑，将来换 Media Foundation 实现也不用改调度模型。

### D9 纹理：**每帧一个新 `RenderImage`，并手动 `drop_image`**（P4 落地）

- 账先算清：720×1280 RGBA = 3.5MB/帧；59 帧全量驻留 ≈ 208MB。**所以不能"先全解完再当动图播"**。
- GPUI 的两条路：
  - `img(ImageSource::Image(bytes))`：字节要经过图片解码器，还要编码一次 → 排除。
  - `img(ImageSource::Render(Arc<RenderImage>))`：直接吃 RGBA 帧 → 采用。`RenderImage::new(SmallVec<[image::Frame; 1]>)`，帧里带 `Delay`。
- **必须手动回收**：gpui-pre 的纹理走 `sprite_atlas`，**没有淘汰**（`img()` 的多帧动画只适合"帧数少且常驻"的 GIF）。换帧后旧纹理要 `window.drop_image(old)`，否则显存只增不减——这个坑灯箱原图已经踩过一次（`ImageSource::Image(..).remove_asset(cx)`）。
- 顺带记一条"框架能做什么"：`img()` 遇到多帧 `RenderImage` 会按 `Delay` 自动推进并请求动画帧（`elements/img.rs`）。**所以方案 B（归档期转 animated WebP）几乎零播放器代码**——它的代价是静音、体积、不能控速，以及要给存量数据批量转码。

### D10 给解码器传**本地路径**，不做 `get_video_blob` → 临时文件

- **背景**：后端原本只暴露 `get_video_blob`（整段字节）。
- **选择**：新增 `Storage::get_video_path` / `Core::get_video_path`，把磁盘绝对路径交给 ffmpeg。
- **理由**：① 少两次完整拷贝（读进内存 → 写进管道）；② ffmpeg 能自己 seek（将来做进度条的前提）；
  ③ 一帧 4.7MB 的素材，整段 800MB+ 的解码产物都走管道，只有"输入"这一次不该再复制。
- **代价**：多一个后端操作（当时叫 `BackendCommand::GetVideoPath`，重构后是
  `gpui-app/src/backend/op.rs` 的 `GetVideoPath` 结构体）；文件被删时要能返回 `None`（已实现）。
- **替代方案**：`get_video_blob` + 写临时文件 —— 省一次 API 改动，但每播一次就多一次 3MB 落盘 + 清理逻辑。

### D11 UI 侧的纹理生命周期：`current` + `stale` 双槽

- **背景**：gpui-pre 的纹理由 `sprite_atlas` 持有，**没有淘汰**；`drop_image` 必须显式调用。
  但 `drop_image` 需要 `&mut Window`，而"换帧"发生在异步 tick 回调里（那里没有 Window）。
- **选择**：换帧时把旧纹理放进 `stale` 槽；在下一次 `render(&mut self, window, ..)`（**有 Window**）
  里 `drop_image(stale)`。
- **为什么延迟一帧**：新帧正在这一帧被画出来，旧纹理此刻已无人引用，回收安全；
  反过来"换帧时立刻丢"根本拿不到 Window。
- **代价**：任一时刻内存里最多 2 张纹理（约 9MB @960×1280）——这就是"不能全量预解"的具体落点。
- **另加一条**：关灯箱时 `release()` 同时丢 `current` + `stale`，因为 Entity 被 drop 时纹理不会自动收。

### D12 交互：打开即播，点击=停止/重播，关闭只走 ESC 与背景

- **背景**：灯箱原本"点一下（未拖拽）就关闭"。
- **选择**：livephoto 才有第二态 —— **打开灯箱就自动播**（`LightboxView::new` 里就启动），
  播放中点一下=回封面，封面再点一下=重播；关闭仍走 ESC/背景/关闭按钮。
- **理由**：不让"关闭"这个动作在同一个手势上和精神模型打架。v1 曾做成"点一下才开始播"，
  结果验收时的现象是"点开就是一张静态图"——**livephoto 的第一预期是"活图"，不是"一张带播放钮的照片"**，
  多一次点击只会被当成"没播"。自动播放也不需要新的手势：播放中的点击仍然是"停"。
- **代价**：可播的图上少了一个"点图关闭"的快捷方式（但 ESC 与背景点击仍在）；
  每开一次灯箱起一次 ffmpeg（与 v1 点击播放的开销完全相同，关闭即收）。
- **延伸**：卡片缩略图仍保持静态 + LIVE 角标，不参与播放（避免列表里几十个解码进程）。

### D13 节拍归**内核**（`Player::tick` / `next_deadline`），UI 只负责唤醒

- **背景**：v1 的节拍器在 UI 里（`gpui-app/src/components/video_player.rs` 自己维护
  `deadline += period`，period 取自 `info().frame_period()`）。这让"换时间轴"变成
  调用方的破坏性变更：P8 的音频主时钟、推翻 D4 改用 PTS、追帧/丢帧策略，三项都要改 UI。
- **选择**：内核提供 `tick(now) -> Poll` 与 `next_deadline() -> Option<Instant>`。
  UI 只做两件事：睡到 deadline、醒来问一声。**暂停 = 不再 tick**（背压即暂停，D5 不变）。
- **代价**：内核多了约 60 行的 `Clock`（纯逻辑，单测覆盖：首拍等待、绝对时间无漂移、
  卡顿后对齐而不是补帧风暴、重播重置）。
- **同时收口的另外三处契约**（都是为了"换实现不动调用方"）：
  - `Frame` 字段私有，只留 `size()` / `index()` / `rgba()` / `into_rgba()`
    —— 换缓冲池、加行对齐、换像素格式时只改内核。
  - `failure() -> Option<Failure>` + `FailureKind` 取代 `last_error() -> Option<String>`
    —— "打开就失败"和"播到一半失败"共用一套分类，UI 不再匹配 `Error` 的变体形状。
  - `Error` / `PlayerState` / `FailureKind` 加 `#[non_exhaustive]`；`lib.rs` 里加编译期
    `Send` 断言（防止将来塞进个 `Rc` 把"后台 open 再搬回 UI 线程"的用法悄悄弄挂）。
- **验证**：`cargo test -p weiback-player`（23 单测 + 7 集成 + 1 doc）；
  `cargo clippy -p weiback-player -p gpui-app --all-targets -- -D warnings` 干净。

---

## 5. 踩坑清单（现象 → 原因 → 处置）

**K1 · ffmpeg 播到一半卡死**
现象：短片段正常，稍长的就卡住不动。
原因：stderr 管道缓冲区（约 64KB）写满后，ffmpeg 阻塞在写日志，不再吐数据。
处置：另起线程把 stderr 读空，只保留尾部 8KB 用于报错（`ffmpeg.rs::spawn`）。

**K2 · 点一下 live 图，屏幕闪一下黑框**
现象：Windows 上短暂出现控制台窗口。
原因：GUI 进程（`windows_subsystem = "windows"`）拉起控制台程序，系统会新建控制台。
处置：`creation_flags(CREATE_NO_WINDOW)`，集中在 `cmd.rs`，探测与解码共用。

**K3 · 反复开关灯箱后系统里一堆 ffmpeg.exe**
原因：子进程未回收；`Child` 不 `wait` 会留僵尸。
处置：`Drop` 里 `kill` + `wait`，并 join stderr 线程；`Player::stop()` 先丢接收端让解码线程退出。

**K4 · 末尾出现"半帧"**
现象：最后一帧字节数不足 `w*h*4`。
原因：进程退出时管道里剩半帧，或 `read` 被中断。
处置：循环 `read` 直到装满；`Interrupted` 重试；不足一帧按"结束"处理（记 warn，不 panic）。

**K5 · 帧周期算出来是 39.999999ms**
原因：`f64` 的 `1.0/25.0` 不精确。
处置：按**微秒取整**（`Duration::from_micros`）。这类误差用累加式 sleep 会变成可见漂移；UI 侧一律用**绝对时间**推进（`next_deadline += period`），而不是 `sleep(period)` 循环。

**K6 · 奇数尺寸的缩放报错/偏移**
原因：yuv420p 色度 2×2 下采样。
处置：目标宽高强制偶数（`& !1`，且不小于 2）。

**K7 · 帧错位（画面像被斜切）**
原因：rawvideo 流没有帧边界，读少/读多一个字节都会让后续所有帧错位。
处置：长度恒定校验（`examples/probe.rs` 里直接 `assert_eq!`）；尺寸必须与 ffmpeg 的 scale 参数完全一致。

**K8 · 首帧要等一会儿**
原因：进程启动 + demux + 首帧解码。
处置：`Player::open` 里同步完成探测与 spawn（错误能立刻返回）；UI 在首帧到达前继续显示封面，不要黑屏。

**K9 · 暂停后"又闪了几帧才停"**
原因：通道里已缓冲的帧。
处置：容量设 4（约 160ms）；暂停即停止取帧，缓冲随后自然排空。

**K10 · 显存只涨不降**
原因：gpui-pre 纹理缓存无淘汰。
处置：换帧即 `drop_image`；关灯箱时再 drop 一次当前帧（幂等）。

**K11 · `image::Frame::new` 只收一个参数**
现象：`RenderImage` 组装时编译报 `this function takes 1 argument but 2 were supplied`。
原因：image 0.25 的 `Frame::new(buffer)` 不带延迟；要同时指定延迟用
`Frame::from_parts(buffer, left, top, delay)`。
处置：`from_parts(buffer, 0, 0, Delay::from_numer_denom_ms(period_ms, 1))`。

**K12 · gpui-kit 的类型不在 `gpui_kit::*` 里**
现象：`cannot find type Icon` / `no method named with_size`。
原因：`Icon` 在 `gpui_kit::component::Icon`，`IconName` 在 `gpui_kit_assets::IconName`，
而 `with_size` / `.small()` 来自扩展 trait `Sizable`（必须 `use ... as _` 才生效）。
处置：三行 import 一个都不能少 —— 这是 kit 的常见坑，以后用任何组件先翻 `ref/gpui-kit/crates/story`。

**K13 · 沙箱里 `cargo check -p gpui-app` 挂在 build.rs**
现象：`icon resource compile failed: The system cannot find the path specified`。
原因：`winresource` 找 Windows SDK 的 `rc.exe` 要靠注册表，沙箱把 `reg.exe` 拦了。
处置：临时给 build.rs 加一个"看到环境变量就 return"的开关，验证完**立刻还原**（本次已还原）。
真正发版不受影响，只是本机验证路径受限；结论：能用 `check`+`clippy` 覆盖类型错误，
但"点一下真的能播"只能真机验 —— **K13 的代价后来以 K14 的形式兑现了**。

**K14 · 灯箱里"能解码、能出帧，画面一动不动"，日志无报错**
现象：点一下播放后停在封面/“解码中…”，全程零告警；同一个文件
`examples/player_window` 播得正常，所以第一反应会怀疑解码或路径。
原因：`VideoPlayer` 当时**不是 view**（没有 `impl Render`），灯箱是在自己的 `render` 里
把它当普通方法调（`vp.render(window, max_w, max_h, scale)`）。而 gpui 的重绘判定只认
dispatch tree 里的 view：`prepaint_view`（`view.rs` `set_view_id`）只为“实现 `Render`
且作为元素插入”的实体登记 view 节点，`mark_view_dirty` 再沿这条路径上溯。
非 view 实体的 `cx.notify()` 只做两件事——通知 observers、把窗口标脏——**没有任何视图重绘**。
于是每帧纹理造出来就被下一帧顶进 `stale`，从未被画出去；`Finished` 后的“回封面”也没机会跑
（`settle_playback` 在灯箱的 `render` 里）。日志干净是因为解码侧真的没失败，而
`debug!("video playback start")` 被主程序的默认过滤（`warn,weiback=info,weiback_gpui=info`）挡住了。
处置：`VideoPlayer` 实现 `Render`，灯箱改为 `player.clone().into_any_element()` 插入；
可用盒子与缩放用 `VideoPlayer::set_stage(max_w, max_h, scale, cx)` 告知（**变化时才 notify**：
父视图重绘不会自动带上子 view，子 view 的 prepaint 是缓存复用的）。
判据：example 能播的唯一结构差异就是 `VideoView` 实现了 `Render`，两者形状对齐才说明是同一件事。
欠账：`AsyncImage` 仍是“非 view + notify 自己”（`image_loader::dispatch` 的 `owner: None` 分支），
灯箱原图首次加载同样只靠偶然的整窗重绘（缩放/开关窗）才显现，属于同一坑的另一处，未修。

**K15 · “日志里没有任何报错” ≠ “有东西失败了”**
现象：K14 修完后复验，日志只有 `lightbox open: … live=true` 与 `image ready: … full=true`，
依旧“点开是一张静态图”，零告警。
原因：两条相互掩盖的空白——① v1 交互是“点一下才播”（D12），不点就**什么都不发生**；
② 从 `start_playback` 到 `Player::open` 之间**一行日志都没有**：`GetVideoPath` 返回
`Ok(None)`、`Err`、`Player::open` 失败全部只写进 UI 文案（`play_error`），不进日志。
于是“没启动”和“启动失败”在日志里长得一模一样。
判据：`locate_ffmpeg` 在 debug 级打 `ffmpeg located: <path> (<source>)`。
**日志里没有这一行，就说明解码器根本没被拉起**，问题在“没启动”而不是“解不动”。
处置：① 交互改为打开即播（D12 改版）；② 启动链路补齐 debug 日志
（`playback requested` / `path resolved` / `player opened` / `open failed` / `video missing`），
把“UI 文案”和“日志”两份都说清楚——UI 文案给用户，日志给排障。

---

## 6. 术语小词典

| 术语 | 含义 | 在本项目里的位置 |
|---|---|---|
| demux / 解封装 | 把 MOV 容器拆成视频轨、音频轨、时间戳 | ffmpeg 内部 |
| rawvideo | ffmpeg 的一种输出格式：不带帧头，纯像素字节流 | `-f rawvideo` |
| CFR / VFR | 恒定帧率 / 可变帧率 | D4 |
| yuv420p | 常见像素格式，色度 2×2 下采样 → 宽高最好为偶数 | K6 |
| display matrix | 视频的显示旋转元数据（手机竖拍常见） | D6 |
| SAR / DAR | 像素宽高比 / 显示宽高比 | D6 解析时要绕开 |
| RenderImage | gpui 的"已就绪图像"：一袋 RGBA 帧 + 每帧 Delay | D9 |
| sprite_atlas | gpui 的纹理图集；**无淘汰** | K10 |
| 背压 | 消费慢就把生产者堵住，而不是丢掉或无限缓冲 | D5 |
| PTS | 帧的显示时间戳 | D4 未来要用 |

---

## 7. 实测记录

| 日期 | 素材 | 结论 |
|---|---|---|
| 2026-10-23 | 微博 livephoto 测试地址（`?livephoto=` 302 后的 .mov） | `ftypqt`；H.264(avc1/avcC) + AAC(mp4a/esds)；2.44s；1,145,836 字节；需要带 UA/Referer 才不 403（HEAD 会被拒，GET 正常） |
| 2026-10-23 | 单元 + 集成测试 | 17 单元 + 6 集成（真 ffmpeg 子进程）+ 1 doc，全绿（当时的快照；D13 加 `Clock` 后为 23 + 7） |
| 2026-10-23 | **真微博 livephoto**（`000BrpQq...csUn0k01.mov`，2.9MB） | 探测 1080×1440 / 7.1s / rotation 0；输出 960×1280 @24fps；**172 帧**、每帧 4,915,200 字节（4.69MiB）；整段解码 **1.09s**（约 6.6× 实时）。若全量缓存需 806MiB —— 这就是必须流式的实证 |
| 2026-10-23 | 进程回收 | 跑完 6 个集成测试 + 连续 5 次全片播放后，`tasklist` 无残留 `ffmpeg.exe` |
| 2026-10-23 | 内置 ffmpeg | `n9.0.2` static（mingw），`--disable-libx264 --disable-libx265`、无 `--enable-gpl` → LGPL，134MB（P7 待裁剪） |

---

## 8. 代码地图（想改什么看哪里）

| 文件 | 职责 | 改动风险 |
|---|---|---|
| `src/lib.rs` | crate 文档 + 导出 | 低 |
| `src/error.rs` | 四类错误（定位/探测/解码/IO），决定 UI 话术 | 低 |
| `src/locate.rs` | ffmpeg 白名单定位 | 中（打包布局变了要同步） |
| `src/cmd.rs` | 命令构造：`-nostdin` + Windows 不弹窗 | 低 |
| `src/probe.rs` | stderr 解析：尺寸/旋转/时长 | **中高**（文本解析，改 ffmpeg 版本要回归） |
| `src/ffmpeg.rs` | 子进程生命周期、rawvideo 读取、目标尺寸计算 | **高**（并发/进程/IO） |
| `src/player.rs` | 有界通道、节拍（`Clock` / `tick` / `next_deadline`）、失败快照、重播 | 中 |
| `src/source.rs` | `FrameSource` 抽象（换实现就动这里） | 低 |
| `examples/probe.rs` | 无 UI 验证工具 | 低 |
| `examples/player_window.rs` | 有 UI 人眼验收：gpui-kit 单窗口播放（同时是“如何嵌入任意 UI”的参考实现）；dev 依赖，不影响 lib | 低 |

上游相关（不在本 crate，但功能上线必须一起动，见 TODO P5）：

- `weiback/src/core/post_processer.rs`（livephoto 视频下载与缺失判定）
- `weiback/src/utils.rs`（`AttachedImage::LivePhoto` 的 URL 选取）
- `gpui-app/src/components/lightbox.rs`（播放入口）
- `gpui-app/src/backend/op.rs`（`GetVideoPath` 操作；`backend.rs` 已拆成 `backend/` 目录）

---

## 9. 自己继续的四条命令

```bash
# 1. 逻辑单测（不需要 ffmpeg 二进制）
cargo test -p weiback-player

# 2. 有素材时的手工验证：探测 + 全片解码耗时
cargo run -p weiback-player --example probe -- "/path/to/clip.mov"

# 3. 用任意 ffmpeg 临时试（跳过 assets 目录）
WEIBACK_FFMPEG=/usr/bin/ffmpeg cargo run -p weiback-player --example probe -- clip.mov

# 4. 人眼验收：gpui-kit 窗口里真的播（点画面/空格 暂停，R 重播，Esc 退出）
WEIBACK_FFMPEG=/usr/bin/ffmpeg cargo run -p weiback-player --example player_window -- clip.mov
```
