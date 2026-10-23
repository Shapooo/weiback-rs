# 待办事项

- [ ] live 图的视频播放功能：**代码已全线接通，待真机验收**
  - 现状：灯箱里点一下播放、播放中再点回封面；静音、只做灯箱（卡片仍是静态 + LIVE 角标）
  - 解码内核：`weiback-player`（ffmpeg 子进程 → RGBA 帧流），测试全绿
  - UI：`gpui-app/src/components/video_player.rs` + `lightbox.rs` + `BackendCommand::GetVideoPath`
  - 数据侧缺口已修（`video_hd` 回落、`mix_media` 扫描、视频缺失判定）
  - **进度台账见 [`weiback-player/TODO.md`](weiback-player/TODO.md)**，设计取舍与踩坑见 [`weiback-player/NOTES.md`](weiback-player/NOTES.md)
  - 剩余：① 真机点一下确认；② P6 打包接线（安装包带上 ffmpeg）；③ P7 把 134MB 通用构建裁到个位数
