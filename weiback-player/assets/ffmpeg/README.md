# 内置 ffmpeg 放置目录

播放内核**不查 PATH**，只认这几处（顺序见 `src/locate.rs`）。开发期把二进制放这里即可：

```
weiback-player/assets/ffmpeg/<os>-<arch>/ffmpeg[.exe]
```

`<os>-<arch>` 取 Rust 的 `std::env::consts::OS` / `ARCH`：

| 平台 | 目录 |
|---|---|
| Windows x64 | `windows-x86_64/ffmpeg.exe` |
| macOS Apple Silicon | `macos-aarch64/ffmpeg` |
| macOS Intel | `macos-x86_64/ffmpeg` |
| Linux x64 | `linux-x86_64/ffmpeg` |

## 用哪一份

**必须是 LGPL 构建**（不带 `--enable-gpl`）。本项目是 Apache-2.0，一旦捆进 GPL 构建
（含 libx264/libx265 等），整个应用会被拖进 GPL，与项目许可冲突。

只需要解码 H.264/AAC，LGPL 构建完全够用，这点必须守住。

## 开发期获取（阶段 P1，先用现成产物）

```bash
# 例：BtbN 的 LGPL shared/static 构建（选 latest，平台对应）
# https://github.com/BtbN/FFmpeg-Builds/releases  → ffmpeg-master-latest-win64-lgpl.zip
unzip ffmpeg-master-latest-win64-lgpl.zip
cp ffmpeg-master-latest-win64-lgpl/bin/ffmpeg.exe \
   weiback-player/assets/ffmpeg/windows-x86_64/
```

验证：

```bash
# 无 UI：探测 + 全片解码耗时
cargo run -p weiback-player --example probe -- "/path/to/clip.mov"

# 有 UI：gpui-kit 窗口里真的播起来（人眼验收）
cargo run -p weiback-player --example player_window -- "/path/to/clip.mov"
```

也可以临时用环境变量指向任意 ffmpeg（调试用）：

```bash
WEIBACK_FFMPEG=/usr/bin/ffmpeg cargo run -p weiback-player --example probe -- clip.mov
```

## 发布期（阶段 P6/P7）

届时替换为自裁构建（`--disable-everything` + 只留 h264/mov/scale），
产物通常个位数 MB，并随安装包分发：

- Windows：与 `weiback-gpui.exe` 同目录
- macOS：`.app/Contents/Resources/`
- Linux：`/usr/lib/weiback/`

二进制本身不入库（见 `.gitignore`），由 CI 构建或发布流程提供。
