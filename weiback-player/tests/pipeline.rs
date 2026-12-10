//! 端到端集成测试：**需要真实 ffmpeg**。
//!
//! 没有二进制时**直接跳过**（打印一行提示后 `return`），这样 CI 里没放解码器也能绿，
//! 而本地有 assets 时又能真正跑一遍进程/管道/回收。
//!
//! 测试素材是 `testsrc` 合成画面（`-f lavfi`），一秒钟就生成一条：
//! 不把任何真实用户素材塞进仓库，也不依赖网络。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use weiback_player::{
    FfmpegSource, FrameSource, Player, PlayerState, SourceOptions, locate_ffmpeg,
};

/// 取可用的 ffmpeg；没有就返回 `None`，调用方打印跳过提示。
fn ffmpeg() -> Option<PathBuf> {
    match locate_ffmpeg() {
        Ok(bin) => Some(bin.path),
        Err(e) => {
            eprintln!("跳过集成测试：{e}");
            None
        }
    }
}

/// 用 lavfi 的 testsrc 生成一段 1 秒 / 24fps / 320x240 的素材。
fn make_clip(bin: &Path, dir: &Path, name: &str) -> PathBuf {
    let out = dir.join(name);
    let status = Command::new(bin)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=24",
            "-t",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(&out)
        .status()
        .expect("spawn ffmpeg to generate fixture");
    assert!(status.success(), "生成测试素材失败");
    out
}

/// 读到结尾，返回 (帧数, 是否每帧长度都正确)。
fn drain(source: &mut FfmpegSource) -> (usize, bool) {
    let expected = source.info().frame_len();
    let mut count = 0;
    let mut sizes_ok = true;
    while let Some(frame) = source.next_frame().expect("解码不应报错") {
        sizes_ok &= frame.rgba().len() == expected;
        count += 1;
    }
    (count, sizes_ok)
}

#[test]
fn probes_and_decodes_a_real_clip() {
    let Some(bin) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(&bin, dir.path(), "a.mov");

    let probe = weiback_player::probe::probe_file(&bin, &clip).unwrap();
    assert_eq!((probe.width, probe.height), (320, 240));
    assert_eq!(probe.rotation, 0);
    let duration = probe.duration.expect("应能探测到时长");
    assert!(
        (0.9..=1.1).contains(&duration.as_secs_f64()),
        "时长应约 1 秒，实际 {duration:?}"
    );

    let mut source = FfmpegSource::open(&clip, SourceOptions::default()).unwrap();
    assert_eq!((source.info().width, source.info().height), (320, 240));

    let started = Instant::now();
    let (count, sizes_ok) = drain(&mut source);
    let elapsed = started.elapsed();

    assert!(sizes_ok, "每帧字节数必须恒定（否则帧会错位）");
    assert!(
        (22..=26).contains(&count),
        "1 秒 24fps 应有约 24 帧，实际 {count}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "解码 1 秒短片不该花 {elapsed:?}"
    );
}

#[test]
fn truncation_ends_gracefully_instead_of_hanging() {
    let Some(bin) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(&bin, dir.path(), "b.mov");

    // 砍掉尾部：moov 在前、mdat 在后，截断会让解码中途失效
    let bytes = std::fs::read(&clip).unwrap();
    let truncated = dir.path().join("truncated.mov");
    std::fs::write(&truncated, &bytes[..bytes.len() * 2 / 3]).unwrap();

    let mut source = match FfmpegSource::open(&truncated, SourceOptions::default()) {
        Ok(s) => s,
        // 探测阶段就失败也算“优雅失败”
        Err(_) => return,
    };

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "截断文件导致读取卡死");
        match source.next_frame() {
            Ok(Some(_)) => continue,
            // 正常结束
            Ok(None) => break,
            // 报错也可接受，但必须是解码错误而不是 panic
            Err(_) => break,
        }
    }
}

#[test]
fn rewind_replays_from_frame_zero() {
    let Some(bin) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(&bin, dir.path(), "c.mov");

    let mut source = FfmpegSource::open(&clip, SourceOptions::default()).unwrap();
    let first = source.next_frame().unwrap().expect("应有首帧");
    assert_eq!(first.index(), 0);
    let _ = source.next_frame().unwrap();

    source.rewind().unwrap();
    let again = source.next_frame().unwrap().expect("重播应有首帧");
    assert_eq!(again.index(), 0, "rewind 后帧序号应归零");
    assert_eq!(again.rgba().len(), first.rgba().len());
}

#[test]
fn player_plays_to_finish_and_can_restart() {
    let Some(bin) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(&bin, dir.path(), "d.mov");

    let mut player = Player::open(&clip, SourceOptions::default()).unwrap();
    assert_eq!(player.state(), PlayerState::Playing);

    let played = drain_player(&mut player);
    assert!(played > 0, "应至少播出一帧");
    assert_eq!(player.state(), PlayerState::Finished);
    assert!(player.failure().is_none());

    player.restart().unwrap();
    assert_eq!(player.state(), PlayerState::Playing);
    let replayed = drain_player(&mut player);
    assert!(replayed > 0, "重播应能再播出帧");
}

/// 消费播放器直到结束（带超时，避免测试挂死）。
fn drain_player(player: &mut Player) -> usize {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut count = 0;
    loop {
        match player.poll() {
            weiback_player::Poll::Frame(_) => count += 1,
            weiback_player::Poll::Finished => return count,
            weiback_player::Poll::Pending => {
                assert!(Instant::now() < deadline, "播放超时");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[test]
fn tick_bootstraps_then_delivers_a_frame() {
    let Some(bin) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let clip = make_clip(&bin, dir.path(), "e.mov");

    let mut player = Player::open(&clip, SourceOptions::default()).unwrap();
    assert!(player.next_deadline().is_none(), "还没起步时不该有下一拍");

    assert!(
        matches!(player.tick(Instant::now()), weiback_player::Poll::Pending),
        "第一拍要先等一个周期"
    );
    let started = player.next_deadline().expect("起步后应给出下一拍");

    // 按内核给的节拍走：睡到点再问，直到出帧（模拟 UI 的循环）。
    let give_up = Instant::now() + Duration::from_secs(10);
    loop {
        std::thread::sleep(started.saturating_duration_since(Instant::now()));
        match player.tick(Instant::now()) {
            weiback_player::Poll::Frame(frame) => {
                assert_eq!(frame.size(), (320, 240));
                break;
            }
            weiback_player::Poll::Pending => {
                assert!(Instant::now() < give_up, "等不到首帧");
                std::thread::sleep(Duration::from_millis(5));
            }
            weiback_player::Poll::Finished => panic!("1 秒素材不该一帧都没有就结束"),
        }
    }
}

#[test]
fn garbage_file_reports_an_error() {
    let Some(bin) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let junk = dir.path().join("junk.mov");
    std::fs::write(&junk, b"this is definitely not a video").unwrap();

    let err = weiback_player::probe::probe_file(&bin, &junk).expect_err("假文件必须报错");
    let msg = err.to_string();
    assert!(!msg.is_empty());
    // 报错信息要能让人判断出是"文件坏了"，而不是别的环节
    assert!(
        msg.contains("视频") || msg.contains("解析") || msg.contains("流"),
        "错误信息应指向媒体本身：{msg}"
    );
}

#[test]
fn missing_file_is_reported_before_spawning() {
    let Some(bin) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("nope.mov");

    let err = weiback_player::probe::probe_file(&bin, &missing).expect_err("不存在的文件必须报错");
    assert_eq!(
        err.to_string(),
        format!("IO 错误（{}）：视频文件不存在", missing.display())
    );
}
