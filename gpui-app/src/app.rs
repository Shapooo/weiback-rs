//! 根 Entity：只保留页面分发 + 侧边栏折叠状态。
//! 各页面的输入框、选项等状态由各视图 Entity 自己持有（见 `views/`）。
//!
//! 本阶段为纯 UI 雏形：不与后端 `Core` 交互，所有操作均为 stub，
//! 点击按钮 / 切换页面时仅在终端打印对应消息。

use gpui_kit::component::sidebar::SidebarToggleButton;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::components::sidebar::render_sidebar;
use crate::views::about::AboutView;
use crate::views::explorer::ExplorerView;
use crate::views::manage::ManageView;
use crate::views::online_backup::OnlineBackupView;
use crate::views::settings::SettingsView;
use crate::views::user::UserView;

/// 导航页面，与 Tauri 版路由一一对应：
/// `/online-backup` `/explorer` `/manage` `/user` `/settings` `/about`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NavPage {
    OnlineBackup,
    Explorer,
    Manage,
    User,
    Settings,
    About,
}

impl NavPage {
    pub fn all() -> &'static [NavPage] {
        &[
            NavPage::OnlineBackup,
            NavPage::Explorer,
            NavPage::Manage,
            NavPage::User,
            NavPage::Settings,
            NavPage::About,
        ]
    }

    pub fn title(&self) -> &'static str {
        match self {
            NavPage::OnlineBackup => "备 份",
            NavPage::Explorer => "内容浏览",
            NavPage::Manage => "数据维护",
            NavPage::User => "用 户",
            NavPage::Settings => "设 置",
            NavPage::About => "关 于",
        }
    }

    /// 内容区顶部大标题（与原 Tauri 版页面标题对齐）。
    pub fn page_title(&self) -> &'static str {
        match self {
            NavPage::OnlineBackup => "在线备份任务",
            NavPage::Explorer => "内容浏览与处理",
            NavPage::Manage => "全局数据维护",
            NavPage::User => "用户账号管理",
            NavPage::Settings => "设置",
            NavPage::About => "关于",
        }
    }

    pub fn route(&self) -> &'static str {
        match self {
            NavPage::OnlineBackup => "/online-backup",
            NavPage::Explorer => "/explorer",
            NavPage::Manage => "/manage",
            NavPage::User => "/user",
            NavPage::Settings => "/settings",
            NavPage::About => "/about",
        }
    }
}

/// 用户搜索框的模式：用户名 / UID（对应原 UI 输入框内的 selector）。
pub const USER_MODES: [&str; 2] = ["用户名", "UID"];
/// 备份类型（对应原 UI 的备份类型下拉）。
pub const BACKUP_TYPES: [&str; 5] = ["全部", "原创", "图片", "视频", "文章"];
/// 正文搜索模式（对应原 UI 的模糊/严格下拉）。
pub const SEARCH_MODES: [&str; 2] = ["模糊", "严格"];
/// 图片清晰度（对应原 UI 设置页的清晰度下拉）。
pub const QUALITIES: [&str; 7] = ["原始尺寸", "高", "中高", "中", "中低", "低", "缩略图"];

pub struct WeibackApp {
    current: NavPage,
    sidebar_collapsed: bool,
    online_backup: Entity<OnlineBackupView>,
    explorer: Entity<ExplorerView>,
    manage: Entity<ManageView>,
    user: Entity<UserView>,
    settings: Entity<SettingsView>,
    about: Entity<AboutView>,
}

impl WeibackApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        println!("[stub] WeibackApp created, route=/online-backup");
        Self {
            current: NavPage::OnlineBackup,
            sidebar_collapsed: false,
            online_backup: cx.new(|cx| OnlineBackupView::new(window, cx)),
            explorer: cx.new(|cx| ExplorerView::new(window, cx)),
            manage: cx.new(|_| ManageView::new()),
            user: cx.new(|cx| UserView::new(window, cx)),
            settings: cx.new(|cx| SettingsView::new(window, cx)),
            about: cx.new(|_| AboutView),
        }
    }

    pub fn navigate(&mut self, page: NavPage, cx: &mut Context<Self>) {
        if self.current != page {
            self.current = page;
            println!("[stub] navigate to {} ({})", page.title(), page.route());
            cx.notify();
        }
    }

    pub fn current(&self) -> NavPage {
        self.current
    }

    pub fn sidebar_collapsed(&self) -> bool {
        self.sidebar_collapsed
    }
}

impl Render for WeibackApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current;
        h_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(render_sidebar(self, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .p_5()
                    .gap_4()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(
                                SidebarToggleButton::new()
                                    .collapsed(self.sidebar_collapsed)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sidebar_collapsed = !this.sidebar_collapsed;
                                        println!(
                                            "[stub] sidebar collapsed={}",
                                            this.sidebar_collapsed
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_xl().font_bold().child(current.page_title())),
                    )
                    .child(match current {
                        NavPage::OnlineBackup => self.online_backup.clone().into_any_element(),
                        NavPage::Explorer => self.explorer.clone().into_any_element(),
                        NavPage::Manage => self.manage.clone().into_any_element(),
                        NavPage::User => self.user.clone().into_any_element(),
                        NavPage::Settings => self.settings.clone().into_any_element(),
                        NavPage::About => self.about.clone().into_any_element(),
                    }),
            )
    }
}
