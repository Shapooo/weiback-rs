//! 下载失败页的纯展示格式化：错误串分类、资源名、相对时间。
//!
//! 只依赖数据结构，不碰 gpui，因此单测跟在这里；渲染在 `render.rs`。

use weiback::media_failure::FailedMediaEntry;

/// 从错误串里提炼一个可读原因：`(文案, 是否偏严重)`。
///
/// 只做粗分类，完整错误串留在清单文件里，排查时可直接看。
pub(super) fn reason_label(error: &str) -> (&'static str, bool) {
    let lower = error.to_lowercase();
    if lower.contains("404") || lower.contains("403") || lower.contains("410") {
        ("资源不存在", true)
    } else if lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("connect")
        || lower.contains("dns")
        || lower.contains("request")
    {
        ("网络异常", false)
    } else if lower.contains("permission")
        || lower.contains("no space")
        || lower.contains("io error")
    {
        ("保存失败", true)
    } else {
        ("下载失败", false)
    }
}

/// 展示用的资源名：取路径末段；livephoto 视频的真实地址在 `?livephoto=` 里。
pub(super) fn media_label(entry: &FailedMediaEntry) -> String {
    let url = entry.url.as_str();
    if let Some(encoded) = url.split("livephoto=").nth(1) {
        let tail = encoded.rsplit("%2F").next().unwrap_or(encoded);
        return tail.to_string();
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(url)
        .to_string()
}

/// 相对时间（清单跨重启保留，绝对时间意义不大）。
pub(super) fn ago(ts: i64) -> String {
    let diff = (chrono::Utc::now().timestamp() - ts).max(0);
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86_400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86_400)
    }
}

#[cfg(test)]
mod local_tests {
    // 精确导入：`use super::*` 会把 gpui 的 `test` 宏带进来，覆盖 `#[test]`。
    use super::{media_label, reason_label};
    use weiback::media_failure::{FailedMediaEntry, MediaKind};

    #[test]
    fn reason_buckets() {
        assert_eq!(reason_label("HTTP 404 Not Found").0, "资源不存在");
        assert_eq!(reason_label("error sending request: timeout").0, "网络异常");
        assert_eq!(reason_label("I/O error: permission denied").0, "保存失败");
        assert_eq!(reason_label("something else").0, "下载失败");
    }

    #[test]
    fn livephoto_label_uses_inner_name() {
        let mut entry = FailedMediaEntry {
            url:
                "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2Fv_1.mov"
                    .to_string(),
            kind: MediaKind::Video,
            variety: None,
            post_id: Some(1),
            user_id: None,
            definition: None,
            last_error: "x".into(),
            attempts: 0,
            first_failed_at: 0,
            last_failed_at: 0,
        };
        assert_eq!(media_label(&entry), "v_1.mov");
        entry.url = "https://wx1.sinaimg.cn/large/abc.jpg?x=1".into();
        assert_eq!(media_label(&entry), "abc.jpg");
    }
}
