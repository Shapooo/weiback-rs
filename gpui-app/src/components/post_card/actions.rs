//! 单卡后端动作 + 点击冒泡边界契约。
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

use gpui_kit::*;
use weiback::core::task::DeletePostOptions;

use crate::backend::{BackendClient, BackendResult, DeletePost, RebackupPost};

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

/// 单帖重备份入队（纯后端动作；通知与编排由调用方负责）。
pub async fn rebackup_post(client: &BackendClient, id: i64) -> BackendResult<()> {
    client.call(RebackupPost::new(id)).await
}

/// 删除单帖（纯后端动作；状态复位与通知由调用方负责）。
pub async fn delete_post(client: &BackendClient, options: DeletePostOptions) -> BackendResult<()> {
    client.call(DeletePost { options }).await
}
