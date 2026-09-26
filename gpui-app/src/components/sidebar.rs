//! 侧边栏导航：使用 gpui-kit 自带的 `Sidebar` 组件族。
//! 点击菜单项切换页面（雏形：终端打印，不调后端）。

use gpui_kit::component::sidebar::{
    Sidebar, SidebarFooter, SidebarGroup, SidebarHeader, SidebarMenu, SidebarMenuItem,
};
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, v_flex};
use gpui_kit::{AppContext as _, *};
use gpui_kit_assets::IconName;

use crate::app::{NavPage, WeibackApp};

impl NavPage {
    /// 每个导航项的图标（Lucide 图标集，见 gpui-kit-assets）。
    pub fn icon(&self) -> IconName {
        match self {
            NavPage::OnlineBackup => IconName::CloudDownload,
            NavPage::Explorer => IconName::Archive,
            NavPage::Manage => IconName::Database,
            NavPage::User => IconName::CircleUser,
            NavPage::Settings => IconName::Settings,
            NavPage::About => IconName::Info,
        }
    }
}

pub fn render_sidebar(app: &WeibackApp, cx: &mut Context<WeibackApp>) -> impl IntoElement {
    let current = app.current();
    let entity = cx.entity();

    let menu = SidebarMenu::new().children(NavPage::all().iter().map(|p| {
        let page = *p;
        let entity = entity.clone();
        SidebarMenuItem::new(page.title())
            .icon(page.icon())
            .active(page == current)
            .on_click(move |_, _, cx| {
                // SidebarMenuItem 的回调只有 `&mut App`，
                // 用 entity 句柄回到 WeibackApp 上更新导航状态。
                cx.update_entity(&entity, |this, cx| this.navigate(page, cx));
            })
    }));

    Sidebar::new("weiback-sidebar")
        .collapsed(app.sidebar_collapsed())
        .w(px(220.))
        .header(SidebarHeader::new().child(div().font_bold().child("WeiBack-rs")))
        .child(SidebarGroup::new("导航").child(menu))
        .footer(
            SidebarFooter::new().child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().child("UI 雏形"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("未连接后端"),
                    ),
            ),
        )
}
