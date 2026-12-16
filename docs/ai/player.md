# livephoto 播放（`weiback-player` + 灯箱）

> 读这篇当：改播放器、灯箱播放、ffmpeg 定位或打包、livephoto 的数据缺口。
> 不用读当：只改图片浏览或普通视频封面。
> 涉及文件：`weiback-player/src/*`、`gpui-app/src/components/{video_player,lightbox}.rs`、
> `weiback/src/core/post_processer.rs`
> 最后核对：2026-12-16
> 深入：`weiback-player/NOTES.md`（决策 D1–D13、踩坑 K1–K15，只在需要时读，别预读）

## 分工

- `weiback-player`：把文件变成"按节拍可取的一帧帧 RGBA"。**不依赖 gpui、不依赖 tokio**。
  对外只认 `Player` / `PlayerState` / `Poll` / `Frame` / `VideoInfo` / `SourceOptions` /
  `Failure` / `FailureKind`。
- 节拍归内核（`Player::tick` / `next_deadline`），UI 只"睡到点、醒来问一声"；
  **暂停 = 不再 tick**（背压天然实现暂停，不需要控制指令）。
- `video_player.rs` 必须是**真 view**（`impl Render`）、被灯箱 `.child(player)` 插入，
  否则帧画不出来（见 `gpui.md` 第 1 条）。
- 灯箱交互：**打开即自动播放**；播放中点一下回封面，封面再点一下重播；
  关闭仍走 ESC / 点背景 / 关闭按钮。卡片保持静态 + LIVE 角标，不参与播放。

## 解码器定位（白名单，绝不查 `PATH`）

`WEIBACK_FFMPEG` → `weiback-player/assets/ffmpeg/<os>-<arch>/ffmpeg[.exe]`（**仅 debug 构建**认）
→ 可执行文件同目录 → macOS `Contents/Resources` → `/usr/lib/weiback`、`/usr/local/lib/weiback`。
找不到就报错并**列出所有尝试过的路径**。必须 **LGPL 构建**（本项目 Apache-2.0，捆 GPL 会被拖成 GPL）。
二进制不入库（`assets/ffmpeg/.gitignore` 全忽略），clone 后要自己放。

## 关键取舍（一句话版，理由在 NOTES）

| # | 取舍 |
|---|---|
| D1 | 用 ffmpeg **子进程**，不链接库：三平台零构建负担、崩溃隔离 |
| D3 | 输出 `rawvideo rgba`，不逐帧编码 |
| D4 | `-r 24` 把 VFR 重采样成 CFR，放弃 PTS 时间轴（livephoto 只有两三秒） |
| D5 | 有界通道(4) + 阻塞 send：**背压即节拍** |
| D7 | 目标尺寸自己算：rawvideo 无帧头，且宽高必须取偶数 |
| D9 | 每帧一个新 `RenderImage`，旧纹理手动回收 |
| D12 | 打开即播，不是"点一下才播" |
| D13 | 节拍/帧所有权/失败分类收进内核，换实现不动调用方 |

## 当前缺口（会影响验收）

- **打包未接线（P6）**：`gpui-app/Cargo.toml` 的 `[package.metadata.packager]` 里没有 ffmpeg 资源，
  CI 也没放。现状是**发出去的安装包播不了 livephoto**，只有本机开发（dev assets）能播。
- 体积 134MB（P7 待裁到个位数）；macOS 内嵌二进制必须一起签名 / 公证。
- 真机复验尚未完成（K14/K15 修完后待点）。

## 怎么验

```bash
cargo test -p weiback-player        # 23 单元 + 7 集成（缺 ffmpeg 时集成自动跳过）+ 1 doc
cargo run -p weiback-player --example probe -- clip.mov     # 探测 + 全片解码耗时
WEIBACK_FFMPEG=/usr/bin/ffmpeg cargo run -p weiback-player --example player_window -- clip.mov
```
