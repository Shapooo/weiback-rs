# 待办事项

- [ ] live 图的视频播放功能：**代码已全线接通，待真机验收**
  - 现状：**打开灯箱即自动播放**，播放中点一下回封面、封面再点一下重播；静音、只做灯箱（卡片仍是静态 + LIVE 角标）
  - 解码内核：`weiback-player`（ffmpeg 子进程 → RGBA 帧流），测试全绿
  - UI：`gpui-app/src/components/video_player.rs` + `lightbox.rs` + `GetVideoPath`（后端操作，`gpui-app/src/backend/op.rs`）
  - 数据侧缺口已修（`video_hd` 回落、`mix_media` 扫描、视频缺失判定）
  - 2026-12-12 修：灯箱里的 `VideoPlayer` 原先不是 view（没有 `impl Render`），
    `cx.notify()` 换不来任何重绘 —— “能解码、能出帧、画面不动”。现改为真 view + 灯箱
    `.child(player)` 插入（见 `weiback-player/NOTES.md` K14），待真机复验
  - 2026-12-12 再修：日志显示 `ffmpeg located` 从未出现 ⇒ 播放流程压根没启动（v1 是“点一下才播”，
    而那一段链路没有任何日志，见 K15）。交互改为打开即播，并给启动链路补齐 debug 日志
  - **进度台账见 [`weiback-player/TODO.md`](weiback-player/TODO.md)**，设计取舍与踩坑见 [`weiback-player/NOTES.md`](weiback-player/NOTES.md)
  - 剩余：① 真机点一下确认；② P6 打包接线（安装包带上 ffmpeg）；③ P7 把 134MB 通用构建裁到个位数
