//! 侧边栏导航：使用 gpui-kit 自带的 `Sidebar` 组件族。
//! 点击菜单项切换 `WeibackApp` 的当前页面；底部 footer 常驻下载列表
//!（`TaskMonitor::render_sidebar_downloads`，无下载时不占位）.

use gpui_kit::component::StyledExt as _;
use gpui_kit::component::badge::Badge;
use gpui_kit::component::h_flex;
use gpui_kit::component::sidebar::{
    Sidebar, SidebarFooter, SidebarGroup, SidebarHeader, SidebarMenu, SidebarMenuItem,
};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName;

use crate::app::{NavPage, WeibackApp};
use crate::components::logo::logo;

impl NavPage {
    /// 每个导航项的图标（Lucide 图标集，见 gpui-kit-assets）。
    pub fn icon(&self) -> IconName {
        match self {
            NavPage::OnlineBackup => IconName::CloudDownload,
            NavPage::Explorer => IconName::Archive,
            NavPage::Manage => IconName::Database,
            NavPage::Failures => IconName::CircleAlert,
            NavPage::User => IconName::CircleUser,
            NavPage::Settings => IconName::Settings,
            NavPage::About => IconName::Info,
        }
    }
}

pub fn render_sidebar(app: &WeibackApp, cx: &mut Context<WeibackApp>) -> impl IntoElement {
    let current = app.current();
    let entity = cx.entity();

    // 下载失败条目数：>0 时在菜单项右侧显示徽标（数据来自常驻的失败页视图）。
    let failed_count = app.failures().read(cx).count();
    let menu = SidebarMenu::new().children(NavPage::all().iter().map(|p| {
        let page = *p;
        let entity = entity.clone();
        let mut item = SidebarMenuItem::new(page.title())
            .icon(page.icon())
            .active(page == current)
            .on_click(move |_, _, cx| {
                // SidebarMenuItem 的回调只有 `&mut App`，
                // 用 entity 句柄回到 WeibackApp 上更新导航状态。
                cx.update_entity(&entity, |this, cx| this.navigate(page, cx));
            });
        if page == NavPage::Failures && failed_count > 0 {
            item = item.suffix(move |_, _| Badge::new().count(failed_count));
        }
        item
    }));

    let collapsed = app.sidebar_collapsed();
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
    if !collapsed && let Some(downloads) = app.task_monitor().read(cx).render_sidebar_downloads(cx)
    {
        bar = bar.footer(SidebarFooter::new().child(downloads));
    }
    bar
}
