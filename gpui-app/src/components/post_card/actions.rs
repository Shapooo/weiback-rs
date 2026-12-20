//! 卡片内点击的冒泡边界契约 + 单卡动作编排。
//!
//! # 冒泡边界（必读）
//!
//! GPUI 的鼠标事件按绘制顺序 front→back 逐 hovered hitbox 触发、直到有人截停。
//! 卡片的交互约定只有一条：**子树内一切可交互元素必须在边界内截停，
//! 只有裸区（头像 / 正文非链接区 / 空白）冒泡到卡片级 `on_preview`**；
//! 弹窗根用 `occlude_mouse` 让身后 hitbox 报未 hover，保护 backdrop
//!（内部按下到不了它的关闭 handler；窗口级文字选择落锚不查 hover，
//! 照常工作——此处不能用 stop 截停，否则连落锚一起掐掉）。
//!
//! 为此所有卡片内点击 handler 必须经 [`isolated`] 包装（先截停再执行业务）；
//! 直接手写 `cx.stop_propagation()` 视为违规（可 grep 审计：卡片内的
//! `stop_propagation` 只应出现在本函数体内）。
//!
//! # 动作编排
//!
//! 重备份 / 删除的后端调用、删除选项构造、忙状态复位、通知与 `on_deleted`
//! 回调都在本模块；`mod.rs` 只保留卡片状态、渲染与回调接线。

use gpui_kit::*;
use tracing::{error, info};
use weiback::core::task::DeletePostOptions;

use super::PostCardView;
use crate::backend::{DeletePost, RebackupPost};
use crate::ui_bridge::{notify_error, notify_success, spawn_call};

/// 把点击 handler 包成“边界内截停”版本：先 `stop_propagation` 再执行业务。
/// 卡片内（按钮 / 缩略图 / 确认行）一切 `on_click` 都必须经此包装，
/// 否则点击会冒泡到卡片级展开（收起态）或 backdrop（弹窗内）。
/// 返回 `Fn` 以适配 kit `on_click` 的签名要求。
pub fn isolated<F>(f: F) -> impl Fn(&ClickEvent, &mut Window, &mut App)
where
    F: Fn(&ClickEvent, &mut Window, &mut App),
{
    move |event, window, cx| {
        cx.stop_propagation();
        f(event, window, cx);
    }
}

/// 重备份按钮编排：单帖入队 + 通知。闭包里只调它（经 [`isolated`] 包装）。
pub(super) fn rebackup(view: &Entity<PostCardView>, wh: gpui_kit::AnyWindowHandle, cx: &mut App) {
    let id = view.read(cx).data.id;
    spawn_call(
        wh,
        cx,
        RebackupPost::new(id),
        move |window, cx, result| match result {
            Ok(()) => {
                info!("post rebackup enqueued: id={id}");
                notify_success(window, cx, "已加入重新备份队列");
            }
            Err(e) => {
                error!("post rebackup failed to start: {e}");
                notify_error(window, cx, "重新备份失败", e);
            }
        },
    );
}

/// 删除确认（浅层/深层）编排：收确认行、构造删除选项、调用后端、
/// 成功通知并触发 `on_deleted` 刷新列表。闭包里只调它（经 [`isolated`] 包装）。
pub(super) fn delete_post(
    view: &mut PostCardView,
    deep: bool,
    wh: gpui_kit::AnyWindowHandle,
    cx: &mut Context<PostCardView>,
) {
    let id = view.data.id;
    let options = DeletePostOptions { id, deep };
    view.confirm_delete = false;
    cx.notify();
    let weak = cx.entity().downgrade();
    let on_deleted = view.on_deleted.clone();
    spawn_call(
        wh,
        cx,
        DeletePost { options },
        move |window, cx, result| match result {
            Ok(()) => {
                info!("post deleted: id={id} deep={deep}");
                notify_success(window, cx, "帖子已删除");
                if let Some(cb) = on_deleted {
                    cb(weak, window, cx);
                }
            }
            Err(e) => {
                error!("delete post failed: {e}");
                notify_error(window, cx, "删除失败", e);
            }
        },
    );
}
