# weiback-player 实施计划

目标：**在 GPUI 里把 livephoto 视频播起来**（灯箱内播放，v1 静音）。
本文是这个 crate 的唯一进度台账：做完一项勾一项，改动涉及别的 crate 时写清文件路径。

设计背景、权衡与踩坑记录见 [`NOTES.md`](./NOTES.md)（学习向，建议先读它的第 4 节“关键决策”）。

---

## 当前状态（2026-12-12）

**代码链路已全线打通，等待真机复验。**

```
微博 .mov ──ffmpeg──> RGBA 帧 ──通道──> Player ──节拍──> RenderImage ──> 灯箱
  已下载        已实测        已实测      已实测        已实现        已接线（待真机复验）
```

- 解码内核 `weiback-player`：23 单元 + 7 集成（真 ffmpeg）+ 1 doc 测试全绿
- 上游数据修正（P5）已完成，`weiback` 侧测试全绿
- UI 接线（P4）代码完成，`cargo check` / `clippy` 通过（本机沙箱靠临时跳过图标编译验证）
- **未验证**：真机打开灯箱自动播放（K14/K15 修完后待复验，见 `NOTES.md`）

## 约定（动手前先看）

1. **解码器只从白名单位置找，绝不查 `PATH`**。用户机器上的 ffmpeg 版本不可控，查 `PATH` 等于把"有时能播"引进门。见 `src/locate.rs`。
2. **只用 LGPL 构建**。项目是 Apache-2.0，捆 GPL 构建（含 libx264/x265）会把整个应用拖成 GPL。见 `assets/ffmpeg/README.md`。
3. **本 crate 不做 UI**。不认识 gpui、不引入 tokio：只把文件变成 RGBA 帧流。UI 侧负责上传纹理与交互。
4. **v1 只做灯箱**。卡片缩略图保持静态 + LIVE 角标；卡片 hover 预览要常驻进程池，留到 P8。
5. **失败要能说话**。任何一环失败都要有可读原因（找不到解码器 / 文件缺失 / 文件损坏），不能只是"点了没反应"。

## 验收标准（v1 完成 = 全部满足）

- [ ] 双击 live 图缩略图 → 灯箱打开**即自动播放** → 播完回到封面（再点一下重播）
- [ ] 播放期间内存平稳（不随帧数增长），关灯箱后回落
- [ ] 连续开关灯箱 20 次，系统里没有残留 `ffmpeg` 进程
- [ ] 缺文件 / 缺解码器 / 文件损坏 三种情况都有明确提示，且不影响其他图片浏览
- [x] `cargo clippy -p weiback-player -- -D warnings` 干净

---

## P0 · 骨架（已完成）

- [x] 新建 crate `weiback-player`，加入 workspace 成员
- [x] `Frame` / `VideoInfo` / `FrameSource` 三件套定型（`src/frame.rs`、`src/source.rs`）
- [x] `locate.rs`：白名单定位 + 命中规则可观测 + 单测
- [x] `probe.rs`：解析 `ffmpeg -i` 的 stderr 拿尺寸/旋转/时长 + 单测（含 `0x31637661` 误判、旋转换轴等用例）
- [x] `ffmpeg.rs`：子进程帧源（探测 → spawn → rawvideo 读取 → Drop 回收）
- [x] `player.rs`：有界通道 + 背压即节拍 + `Poll` 三态
- [x] `examples/probe.rs`：无 UI 的手工验证工具

## P1 · 把解码器接进来（已完成）

- [x] 放入 **LGPL** 预编译 ffmpeg：`assets/ffmpeg/<os>-<arch>/ffmpeg[.exe]`
      （实测 `n9.0.2` static 构建，`--disable-libx264 --disable-libx265`，无 `--enable-gpl`）
      产物**不入库**（`assets/ffmpeg/.gitignore` 全忽略），clone 后需自行放置
- [x] `cargo run -p weiback-player --example probe -- <clip.mov>` 跑通（命中规则 `dev-assets`）
- [x] 用**真微博 livephoto** 复测：1080×1440 竖屏 → 输出 960×1280，比例正确、未被压扁
- [x] 实测数据记入 NOTES 第 7 节：7.1s / 172 帧 / 每帧 4.7MiB / 整段解码 1.09s（约 6.6× 实时）
- [x] 顺带修复：shared 构建只拷 `ffmpeg.exe` 没带 DLL 时错误看不懂
      → 新增 `Error::Binary`，对 `ERROR_MOD_NOT_FOUND(126)` 直接提示"缺 avcodec-*.dll"

## P2 · 帧源健壮性（基本完成）

- [x] 半帧/截断文件：集成测试 `truncation_ends_gracefully_instead_of_hanging`（截断到 2/3，能正常结束不卡死）
- [x] ffmpeg 立刻失败（假文件）：`garbage_file_reports_an_error`，错误信息指向媒体本身
- [x] 文件不存在：`missing_file_is_reported_before_spawning`（不 spawn，直接一句"视频文件不存在"）
- [x] `rewind()` 语义：重启进程，帧序号归零（`rewind_replays_from_frame_zero`）
- [x] Drop 回收验证：跑完测试 + 连续 5 次播放后 `tasklist` 无残留 `ffmpeg.exe`
- [ ] `-threads 1` 对首帧延迟的影响（可选，未做）

## P3 · Player 播放语义（已完成）

- [x] `poll()` 三态在 UI 侧确认够用（灯箱只用了 `Frame/Pending/Finished`）
- [x] `restart()` 不会叠加解码线程（`stop()` join 旧线程后再起）
- [x] 失败态：`state() == Failed` + `failure()` 取分类与原因，UI 显示"这个 live 图播不了：…"

## P4 · GPUI 集成（代码完成，待人工验收）

- [x] 新增 `gpui-app/src/components/video_player.rs`：
  - [x] 帧 → `Arc<RenderImage>`（`image::Frame::from_parts(buffer, 0, 0, delay)`）
  - [x] 渲染走 `img(ImageSource::Render(arc))`，等比适配 + 缩放
  - [x] 换帧时 `window.drop_image(旧帧)`（`stale` 槽位延迟一帧回收）
  - [x] 节拍由内核给（`Player::tick` / `next_deadline`），UI 只负责"睡到点、醒来问一声"（D13）
  - [x] 解码不占 UI 线程：`poll()` 非阻塞；`Player::open` 走 `background_executor`
- [x] `lightbox.rs`：`AttachedImage::LivePhoto` 分支
  - [x] 封面 + 居中播放按钮（仅在已停止/失败时作为覆盖层出现）
  - [x] 打开灯箱即自动播放；播放中点击回封面；ESC/背景/关闭按钮仍关闭（D12）
  - [x] `Finished`/`Failed` → 自动回封面并释放纹理
  - [x] 失败文案：`Locate` → “未找到视频解码器（安装包可能不完整）”；其它 → “这个 live 图播不了：…”
- [x] 关闭灯箱统一释放纹理：`LightboxView::evict_all_textures`（`explorer::close_lightbox` 调用）
- [x] 后端操作：`GetVideoPath`（`gpui-app/src/backend/op.rs`；已取代占位未用的 `GetVideoBlob`）
- [ ] **真机手工验收**（`cargo run -p gpui-app` → 打开 live 图 → 确认自动播放）
- [x] 人眼验收工具 `examples/player_window.rs`：只用 gpui-kit 的最小播放窗口
      （点画面/空格 暂停·继续，R 重播，Esc 退出），不依赖 gpui-app、不碰后端：
      `WEIBACK_FFMPEG=/usr/bin/ffmpeg cargo run -p weiback-player --example player_window -- <clip>`
- [ ] 观察连续开关 20 次后的内存/进程（对应验收标准第 3 条）

## P5 · 上游数据一致性（已完成）

均已落地在 `weiback` crate，并补了 5 个单测（`post_processer::local_tests`）：

- [x] 统一视频 URL 口径：`utils::livephoto_video_url()`（`video` 优先、回落 `video_hd`），
      下载侧与展示侧共用，杜绝"UI 说有视频、下载侧没下"
- [x] 下载侧扫 `mix_media_info` 里的 livephoto（原先只扫 `post.pic_infos`）
- [x] `is_any_image_missing` 纳入视频缺失判断
      → 现有「补全缺失图片/媒体」任务（`rebackup_missing_images`）**自动**会补视频，无需新任务
- [x] 新增 `Storage::get_video_path` / `Core::get_video_path`：给播放器**本地路径**而不是字节
- [ ] 对真实账号跑一次补全任务，确认历史 live 图的视频被补齐（需在你的环境执行）

## P6 · 发行接线（未开始）

- [ ] `gpui-app/Cargo.toml` 的 `[package.metadata.packager]` 增加 ffmpeg 资源：
  - [ ] Windows：与 exe 同目录（`binaries`/`resources` 视 packager 版本行为，实测确认落点）
  - [ ] macOS：`.app/Contents/Resources/`
  - [ ] Linux：`/usr/lib/weiback/`
- [ ] macOS 签名/公证：内嵌 ffmpeg **必须一起签名**，否则 Gatekeeper 直接杀
- [ ] `NOTICE`/关于页：写明 ffmpeg 版本、LGPL、源码获取方式
- [ ] 安装包体积实测并记录（当前是 134MB 通用静态构建，P7 后应降到个位数）

## P7 · 自裁 ffmpeg（体积收口）

- [ ] CI 三平台构建脚本：
      `--disable-everything --enable-demuxer=mov --enable-decoder=h264 --enable-parser=h264 --enable-protocol=file --enable-filter=scale,crop --disable-gpl --disable-nonfree`
      ⚠️ 别学某些精简构建把 filter 全关掉：我们依赖 `scale`（rawvideo 必须预知帧尺寸）
- [ ] 产物版本自检（`ffmpeg -version` 记日志，便于排障）
- [ ] 用 `--example probe` 回归三条素材：竖屏、横屏、带旋转元数据
- [ ] 更新 `assets/ffmpeg/README.md` 与发布文档

## P8 · 之后（明确不在 v1 范围）

- [ ] 音频：`-vn -f s16le -ac 2 -ar 48000` + rodio/cpal，做音画时钟（届时 D5 的“背压即节拍”要改成音频主时钟 + 视频追帧/丢帧）
- [ ] 真 seek / 进度条：`-ss` 重开或换链接库方案
- [ ] 循环播放（`Player::restart()` 已具备，UI 未接）
- [ ] 普通视频帖（`VideoCover` 的 `h5_url`，可能是 mp4/m3u8，需要 HLS demux）
- [ ] 卡片 hover 预览：常驻进程池 + 预解码首帧
- [ ] 导出 HTML：把 `.mov` 转 H.264 mp4（浏览器对 MOV 支持不稳，导出的站点现在即使有文件也播不了）
- [ ] 换实现：`FrameSource` 接 Media Foundation / VideoToolbox 做硬件解码快路径

---

## 已知风险

| 风险 | 影响 | 应对 |
|---|---|---|
| 用户装的是残缺安装包 | 全部 live 图不能播 | P6 打包校验 + 启动自检日志；`Error::Binary` 已能提示缺 DLL |
| 存量归档里视频压根没下（P5 修的缺口） | “播放器做了但没用” | P5 已修；建议上线前跑一次补全任务 |
| 每帧换纹理的开销 | 高分辨率下掉帧 | `max_edge=1280` 封顶；必要时降 fps |
| 子进程被杀软拦 | 播放失败且原因不明 | 签名 + 失败态提示带 stderr 尾部 |
| macOS 公证漏签内嵌二进制 | 发版被拒/闪退 | P6 用 `codesign --deep` 后的校验脚本 |
| 本机沙箱无法编译 gpui-app（缺 rc.exe） | 只能做代码级验证 | 已临时跳过图标编译完成 `check`+`clippy`；真机验收待你做 |
