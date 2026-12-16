//! 全局维护页的任务参数构造与动作编排。
//!
//! 选项如何构造、提交后如何置忙/清忙、缩略图缓存如何异步清理与刷新统计都在这里；
//! 页面与渲染只决定"点哪个按钮调哪个 op"。构造器为纯函数，可单测。

use gpui_kit::{AnyWindowHandle, App};
use weiback::core::task::{CleanupPicturesOptions, ResolutionPolicy};
use weiback::core::{CleanupInvalidPostsOptions, TaskRequest};

use super::{BusySlot, ManageView};
use crate::components::thumb_disk::{self, format_bytes};
use crate::ui_bridge::{notify_error, notify_success, submit_task_action};

/// 重复图片清理：按所选清晰度策略。
pub(super) fn cleanup_pictures(policy: ResolutionPolicy) -> TaskRequest {
    TaskRequest::CleanupPictures(CleanupPicturesOptions { policy })
}

/// 失效头像清理。
pub(super) fn cleanup_outdated_avatars() -> TaskRequest {
    TaskRequest::CleanupOutdatedAvatars
}

/// 失效微博清理：`deep` 为真时连带清理被转发的失效内容。
pub(super) fn cleanup_invalid_posts(deep: bool) -> TaskRequest {
    TaskRequest::CleanupInvalidPosts(CleanupInvalidPostsOptions {
        clean_retweeted_invalid: deep,
    })
}

/// 失效图片清理。
pub(super) fn cleanup_invalid_pictures() -> TaskRequest {
    TaskRequest::CleanupInvalidPictures
}

/// 提交长任务并绑定本页的忙标记：置忙 → 入队 → 统一通知 → 清忙。
pub(super) fn submit_task(
    view: &gpui_kit::Entity<ManageView>,
    wh: AnyWindowHandle,
    cx: &mut App,
    request: TaskRequest,
    slot: BusySlot,
) {
    submit_task_action(
        view,
        wh,
        cx,
        request,
        move |v| v.set_busy(slot),
        |v| v.clear_busy(),
    );
}

/// 缩略图缓存清理：本地瞬时 IO，不走后端 Actor；直接删目录、上屏结果并刷新统计。
pub(super) fn clear_thumb_cache(
    view: &gpui_kit::Entity<ManageView>,
    wh: AnyWindowHandle,
    cx: &mut App,
) {
    view.update(cx, |v, cx| {
        v.set_busy(BusySlot::ThumbCache);
        cx.notify();
    });
    let done = view.clone();
    cx.spawn(async move |cx| {
        let result = thumb_disk::clear().await;
        let stats = thumb_disk::stats().await;
        cx.update(|cx| {
            let _ = wh.update(cx, |_, window, cx| match &result {
                Ok(freed) => notify_success(
                    window,
                    cx,
                    format!(
                        "缩略图缓存已清空：{} 个文件，释放 {}",
                        freed.files,
                        format_bytes(freed.bytes)
                    ),
                ),
                Err(e) => notify_error(window, cx, "清理缩略图缓存失败", e),
            });
            done.update(cx, |v, cx| {
                v.apply_thumb_stats(stats);
                v.clear_busy();
                cx.notify();
            });
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    // 精确导入：`use super::*` 会把 gpui 的 `test` 宏带进来，覆盖 `#[test]`。
    use super::{
        cleanup_invalid_pictures, cleanup_invalid_posts, cleanup_outdated_avatars, cleanup_pictures,
    };
    use weiback::core::TaskRequest;
    use weiback::core::task::ResolutionPolicy;

    #[test]
    fn builds_cleanup_pictures_request() {
        match cleanup_pictures(ResolutionPolicy::Highest) {
            TaskRequest::CleanupPictures(o) => {
                assert!(matches!(o.policy, ResolutionPolicy::Highest))
            }
            other => panic!("unexpected: {other:?}"),
        }
        match cleanup_pictures(ResolutionPolicy::Lowest) {
            TaskRequest::CleanupPictures(o) => {
                assert!(matches!(o.policy, ResolutionPolicy::Lowest))
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn maps_deep_flag_to_clean_retweeted_invalid() {
        match cleanup_invalid_posts(false) {
            TaskRequest::CleanupInvalidPosts(o) => assert!(!o.clean_retweeted_invalid),
            other => panic!("unexpected: {other:?}"),
        }
        match cleanup_invalid_posts(true) {
            TaskRequest::CleanupInvalidPosts(o) => assert!(o.clean_retweeted_invalid),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn builds_single_variant_cleanup_requests() {
        assert!(matches!(
            cleanup_outdated_avatars(),
            TaskRequest::CleanupOutdatedAvatars
        ));
        assert!(matches!(
            cleanup_invalid_pictures(),
            TaskRequest::CleanupInvalidPictures
        ));
    }
}
