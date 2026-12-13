//! 只用 gpui-kit 的最小播放器窗口 —— 给人眼验收用（单测看不到“动起来”）。
//!
//! ```bash
//! # 解码器：本机装了 ffmpeg 就指给它；或放进 assets/ffmpeg/<os>-<arch>/
//! WEIBACK_FFMPEG=/usr/bin/ffmpeg \
//!   cargo run -p weiback-player --example player_window -- /path/to/clip.mov
//! ```
//!
//! 交互：**点画面 / 空格** = 暂停·继续，**R** = 重播，**Esc** = 退出。
//!
//! # 这个 example 同时也是“如何把内核嵌进任意 UI”的参考实现
//!
//! 代码里只有四件事，全部是 UI 侧自己的职责，内核一行都不用改：
//!
//! 1. **阻塞活丢后台**：`Player::open`（起子进程 + 探测）走 `background_executor`。
//! 2. **唤醒**：睡到 `Player::next_deadline()`，醒来 `Player::tick(now)` 问一声。
//!    **暂停 = 不再 tick**（背压会把解码线程堵住），没有控制指令、没有状态机。
//! 3. **上纹理**：`Frame::into_rgba()` → `RgbaImage::from_raw` → `RenderImage`。
//! 4. **收纹理**：gpui-pre 的纹理图集没有淘汰机制，换帧后必须 `window.drop_image`。
//!
//! 注意第 2 点是本 crate 刻意收进内核的：换音频主时钟 / PTS 时间轴时，
//! 这个文件不需要改。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{AppContext as _, *};
use image::{Delay, Frame as ImageFrame, RgbaImage};
use weiback_player::{Failure, FailureKind, Frame, Player, PlayerState, Poll, SourceOptions};

gpui_kit::actions!(player_window, [ExitApp, TogglePause, Replay]);

/// 解码输出长边上限：示例窗口也就千把像素，再大只是白吃内存与带宽。
const VIDEO_MAX_EDGE: u32 = 1280;
/// 播放帧率（让 ffmpeg 输出 CFR，节拍交给内核）。
const VIDEO_FPS: f32 = 24.0;
/// 状态栏高度。
const STATUS_H: f32 = 38.0;

fn main() {
    let Some(input) = std::env::args().nth(1) else {
        eprintln!("用法：player_window <视频文件>");
        eprintln!(
            "  解码器：WEIBACK_FFMPEG=/usr/bin/ffmpeg，或放进 weiback-player/assets/ffmpeg/<os>-<arch>/"
        );
        std::process::exit(2);
    };
    let path = PathBuf::from(input);

    // 默认把内核的 debug 日志放出来（命中的 ffmpeg 路径、输出规格、每段失败原因），
    // 人眼验收时这些就是排障线索。`RUST_LOG=debug` 可以再放开别的模块。
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,weiback_player=debug".into()),
        )
        .init();

    let app = gpui_kit::application().with_assets(gpui_kit::assets::Assets);
    app.run(move |cx| {
        gpui_kit::init(cx);

        // 最后一个窗口关掉就退出（示例只有一个窗口）。
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(960.), px(720.)), cx)),
            ..Default::default()
        };

        gpui_kit::open_window(options, cx, move |window, cx| {
            let view = cx.new(|cx| PlayerWindow::new(path.clone(), cx));
            let weak = view.downgrade();

            // 根元素持有焦点：键盘事件才有接收者（否则绑定好的键没人派发）。
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);

            // 键盘：空格暂停/继续、R 重播、Esc 退出。
            cx.bind_keys([
                KeyBinding::new("space", TogglePause, None),
                KeyBinding::new("r", Replay, None),
                KeyBinding::new("escape", ExitApp, None),
            ]);
            cx.on_action(|_: &ExitApp, cx: &mut gpui_kit::App| cx.quit());
            let toggle = weak.clone();
            cx.on_action(move |_: &TogglePause, cx: &mut gpui_kit::App| {
                toggle.update(cx, |shell, cx| shell.toggle_pause(cx)).ok();
            });
            cx.on_action(move |_: &Replay, cx: &mut gpui_kit::App| {
                weak.update(cx, |shell, cx| shell.reload(cx)).ok();
            });

            view
        })
        .detach_and_log_err(cx);
    });
}

/// 外壳：负责“打开/重播”这件阻塞活，播放本身在 [`VideoView`] 里。
struct PlayerWindow {
    path: PathBuf,
    /// 键盘快捷键要有个焦点宿主：根元素拿住焦点，空格/R/Esc 才有地方派发。
    focus: FocusHandle,
    video: Option<Entity<VideoView>>,
    loading: bool,
    error: Option<String>,
}

impl PlayerWindow {
    fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let mut this = Self {
            path,
            focus,
            video: None,
            loading: false,
            error: None,
        };
        this.reload(cx);
        this
    }

    /// 打开 / 重播：探测与起进程都是阻塞活，统一丢到后台任务。
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        // 旧播放器立刻丢掉：它的 Drop 会停解码线程（有界，最多读半帧）。
        self.video = None;
        cx.notify();

        let path = self.path.clone();
        let name = file_name(&path);
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn(async move { Player::open(&path, options()) })
                .await;

            this.update(cx, |shell, cx| {
                shell.loading = false;
                match opened {
                    Ok(player) => shell.video = Some(cx.new(|cx| VideoView::new(player, name, cx))),
                    Err(e) => shell.error = Some(playback_error_text(&Failure::from(&e))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(video) = &self.video {
            video.update(cx, |view, cx| view.toggle_pause(cx));
        }
    }
}

impl Render for PlayerWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match (&self.video, self.loading, &self.error) {
            (Some(video), _, _) => video.clone().into_any_element(),
            (None, true, _) => notice("打开中…".to_string(), rgb(0xb0b0b8)),
            (None, false, Some(error)) => notice(error.clone(), rgb(0xff7b72)),
            (None, false, None) => notice("…".to_string(), rgb(0xb0b0b8)),
        };

        let shell = cx.entity();
        div()
            .id("player-window")
            .track_focus(&self.focus)
            .size_full()
            .bg(rgb(0x101014))
            .on_click(move |_, _, cx: &mut App| shell.update(cx, |s, cx| s.toggle_pause(cx)))
            .child(body)
    }
}

/// 播放视图：一个播放器 + 一张当前纹理 + 一条状态栏。
struct VideoView {
    player: Player,
    name: String,
    /// 当前要画的帧纹理。
    current: Option<Arc<RenderImage>>,
    /// 上一帧：等下一次 `render`（有 Window）再回收。
    stale: Option<Arc<RenderImage>>,
    /// 只给 `RenderImage` 的 `Delay` 占位，不参与节拍。
    frame_period: Duration,
    paused: bool,
    /// 已出帧数（状态栏用，顺带让“卡没卡”一眼可见）。
    frames: u64,
}

impl VideoView {
    fn new(player: Player, name: String, cx: &mut Context<Self>) -> Self {
        let frame_period = player.info().frame_period();
        let mut this = Self {
            player,
            name,
            current: None,
            stale: None,
            frame_period,
            paused: false,
            frames: 0,
        };
        this.start_loop(cx);
        this
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        cx.notify();
    }

    /// 循环：睡到内核给的下一拍，tick 一次，重绘。
    fn start_loop(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let wait = this
                    .update(cx, |view, _| view.next_wait())
                    .unwrap_or(Duration::ZERO);
                cx.background_executor().timer(wait).await;

                let keep_going = this
                    .update(cx, |view, cx| view.advance(cx))
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn next_wait(&self) -> Duration {
        if self.paused {
            // 暂停时没有“下一拍”可等，用一个短的轮询间隔（恢复才够快）。
            return Duration::from_millis(50);
        }
        self.player
            .next_deadline()
            .map_or(Duration::ZERO, |deadline| {
                deadline.saturating_duration_since(Instant::now())
            })
    }

    /// 取一帧并安排下一拍；返回 `false` 表示播完/播挂。
    fn advance(&mut self, cx: &mut Context<Self>) -> bool {
        // 暂停：不 tick。解码线程会被满通道堵住，恢复时从缓冲那一帧继续。
        if self.paused {
            return true;
        }

        match self.player.tick(Instant::now()) {
            Poll::Frame(frame) => {
                let (width, height) = frame.size();
                if let Some(texture) = frame_to_texture(frame, self.frame_period) {
                    self.stale = self.current.replace(texture);
                    self.frames += 1;
                    if self.frames == 1 {
                        // 终端也给一句：窗口一闪而过时也能确认“真的出帧了”。
                        tracing::info!("首帧 {width}×{height}，开始播放");
                    }
                }
                cx.notify();
                true
            }
            // 未到下一拍，或生产者还没解出来：继续等。
            Poll::Pending => true,
            Poll::Finished => {
                tracing::info!("播放结束：{} 帧（{:?}）", self.frames, self.player.state());
                cx.notify();
                false
            }
        }
    }

    fn status(&self) -> String {
        let info = self.player.info();
        let state = match self.player.state() {
            PlayerState::Playing => "播放中",
            PlayerState::Finished => "已播完",
            PlayerState::Failed => "播放失败",
            _ => "…",
        };
        let mut line = format!(
            "{} · {}×{} @{:.0}fps · {} 帧 · {}{}",
            self.name,
            info.width,
            info.height,
            info.fps,
            self.frames,
            state,
            if self.paused { " · 已暂停" } else { "" },
        );
        if let Some(failure) = self.player.failure() {
            line.push_str(&format!(" · {}", failure.message()));
        }
        line
    }
}

impl Render for VideoView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // 上一帧到这里才回收：它已被新帧替换，不再被绘制。
        if let Some(old) = self.stale.take() {
            let _ = window.drop_image(old);
        }

        let viewport = window.viewport_size();
        let max_w = f32::from(viewport.width) * 0.92;
        let max_h = (f32::from(viewport.height) - STATUS_H) * 0.94;

        let picture = match self.current.clone() {
            Some(texture) => {
                let size = texture.size(0);
                let (w, h) = (size.width.0 as f32, size.height.0 as f32);
                let fit = (max_w / w).min(max_h / h).min(1.0);
                img(ImageSource::Render(texture))
                    .w(px(w * fit))
                    .h(px(h * fit))
                    .into_any_element()
            }
            None => notice("解码中…".to_string(), rgb(0xb0b0b8)),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(picture),
            )
            .child(
                div()
                    .h(px(STATUS_H))
                    .w_full()
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .bg(rgb(0x1a1a20))
                    .text_size(px(12.))
                    .text_color(rgb(0x9a9aa2))
                    .child(self.status())
                    .child(
                        div()
                            .ml_auto()
                            .child("点画面/空格 暂停 · R 重播 · Esc 退出"),
                    ),
            )
    }
}

/// 一帧 RGBA → 单帧 `RenderImage`（`Delay` 只是占位）。
fn frame_to_texture(frame: Frame, period: Duration) -> Option<Arc<RenderImage>> {
    let (width, height, rgba) = frame.into_rgba();
    let buffer = RgbaImage::from_raw(width, height, rgba)?;
    let delay = Delay::from_numer_denom_ms(period.as_millis().max(1) as u32, 1);
    Some(Arc::new(RenderImage::new(vec![ImageFrame::from_parts(
        buffer, 0, 0, delay,
    )])))
}

fn options() -> SourceOptions {
    SourceOptions {
        max_edge: VIDEO_MAX_EDGE,
        fps: VIDEO_FPS,
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn notice(text: String, color: Rgba) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(color)
        .child(text)
        .into_any_element()
}

/// 失败 → 用户能看懂的一句话（分类与主程序一致，避免示例和真实 UI 说两套话）。
fn playback_error_text(failure: &Failure) -> String {
    match failure.kind() {
        FailureKind::Locate | FailureKind::Binary => {
            format!("未找到可用的视频解码器：\n\n{}", failure.message())
        }
        _ => format!("这个视频播不了：{}", failure.message()),
    }
}
