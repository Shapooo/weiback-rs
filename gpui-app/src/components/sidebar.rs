//! 侧边栏导航：使用 gpui-kit 自带的 `Sidebar` 组件族。
//!
//! 只认两样输入：[`SidebarModel`]（当前页 / 徽标数 / 折叠态 / 下载列表）
//! 与 `on_nav` 回调。**不认识 `WeibackApp`，也不认识任何具体页面**——此前它
//! 直接 import 组合根模块，并 `failures().read(cx)` 穿透到失败页内部计数，
//! 构成"通用组件反向依赖组合根"的环。徽标数现在由组合根算好放进模型。

use std::rc::Rc;

use gpui_kit::component::StyledExt as _;
use gpui_kit::component::badge::Badge;
use gpui_kit::component::h_flex;
use gpui_kit::component::sidebar::{
    Sidebar, SidebarFooter, SidebarGroup, SidebarHeader, SidebarMenu, SidebarMenuItem,
};
use gpui_kit::*;

use crate::components::logo::logo;
use crate::components::task_monitor::{TaskMonitor, render_sidebar_downloads};
use crate::nav::{NavPage, PAGES};

/// 侧边栏一帧所需的全部数据（由组合根组装）。
pub struct SidebarModel {
    pub current: NavPage,
    pub collapsed: bool,
    /// 「下载失败」菜单项右上角的徽标数。
    pub failed_count: usize,
    /// 底部常驻下载列表的数据源。
    pub monitor: Entity<TaskMonitor>,
}

/// 导航点击回调：`(目标页, window, app)`，由组合根提供（内部转 `navigate`）。
pub type OnNav = Rc<dyn Fn(NavPage, &mut Window, &mut App)>;

pub fn render_sidebar(model: SidebarModel, on_nav: OnNav, cx: &mut App) -> impl IntoElement {
    let menu = SidebarMenu::new().children(PAGES.iter().map(|meta| {
        let page = meta.page;
        let on_nav = on_nav.clone();
        let mut item = SidebarMenuItem::new(page.nav_title())
            .icon(meta.icon)
            .active(page == model.current)
            .on_click(move |_, window, cx| on_nav(page, window, cx));
        if page == NavPage::Failures && model.failed_count > 0 {
            let count = model.failed_count;
            item = item.suffix(move |_, _| Badge::new().count(count));
        }
        item
    }));

    let collapsed = model.collapsed;
    let mut bar = Sidebar::new("weiback-sidebar")
        .collapsed(collapsed)
        .w(px(220.))
        .header({
            let header = SidebarHeader::new();
            if collapsed {
                // 窄栏（48px）：kit 不代收 header，只能应用侧分支；只留居中 logo。
                header.child(h_flex().w_full().justify_center().child(logo(20.)))
            } else {
                header.child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(div().font_bold().child("WEI"))
                        .child(logo(20.))
                        .child(div().font_bold().child("BACK")),
                )
            }
        })
        .child(SidebarGroup::new("导航").child(menu));
    // 下载列表回到左侧底部：窄栏下无位可排（进度见底部状态栏），直接不画。
    if !collapsed && let Some(downloads) = render_sidebar_downloads(model.monitor.read(cx), cx) {
        bar = bar.footer(SidebarFooter::new().child(downloads));
    }
    bar
}
