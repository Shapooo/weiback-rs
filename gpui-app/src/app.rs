//! 根 Entity：只保留页面分发 + 侧边栏折叠状态。
//! 各页面的输入框、选项等状态由各视图 Entity 自己持有（见 `views/`）。

use gpui_kit::component::sidebar::SidebarToggleButton;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit_assets::IconName;
use tracing::debug;

use crate::backend::BackendStatus;

use crate::components::sidebar::render_sidebar;
use crate::components::task_monitor::TaskMonitor;
use crate::views::about::AboutView;
use crate::views::explorer::ExplorerView;
use crate::views::failures::FailuresView;
use crate::views::manage::ManageView;
use crate::views::online_backup::OnlineBackupView;
use crate::views::settings::SettingsView;
use crate::views::user::UserView;

/// 导航页面。`Failures` 是 GPUI 版新增的「下载失败」页。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NavPage {
    OnlineBackup,
    Explorer,
    Manage,
    Failures,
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
            NavPage::Failures,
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
            NavPage::Failures => "下载失败",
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
            NavPage::Failures => "下载失败重试",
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
            NavPage::Failures => "/failures",
            NavPage::User => "/user",
            NavPage::Settings => "/settings",
            NavPage::About => "/about",
        }
    }
}

pub struct WeibackApp {
    current: NavPage,
    sidebar_collapsed: bool,
    /// 主窗口句柄：导航切换等无 `Window` 上下文处经它回前景（如用户页重查的通知）。
    window_handle: AnyWindowHandle,
    /// 后端启停状态：状态栏左侧常驻显示（`main.rs` 初始化时传入）。
    backend_status: BackendStatus,
    monitor: Entity<TaskMonitor>,
    online_backup: Entity<OnlineBackupView>,
    explorer: Entity<ExplorerView>,
    manage: Entity<ManageView>,
    failures: Entity<FailuresView>,
    user: Entity<UserView>,
    settings: Entity<SettingsView>,
    about: Entity<AboutView>,
}

impl WeibackApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, backend_status: BackendStatus) -> Self {
        debug!("WeibackApp created, route=/online-backup");
        let monitor = cx.new(|_| TaskMonitor::new());
        Self {
            current: NavPage::OnlineBackup,
            sidebar_collapsed: false,
            window_handle: window.window_handle(),
            backend_status,
            monitor: monitor.clone(),
            online_backup: cx.new(|cx| OnlineBackupView::new(window, cx, monitor.clone())),
            explorer: cx.new(|cx| ExplorerView::new(window, cx, monitor.clone())),
            manage: cx.new(|cx| ManageView::new(monitor.clone(), cx)),
            failures: cx.new(|cx| FailuresView::new(window, cx, monitor.clone())),
            user: cx.new(|cx| UserView::new(window, cx)),
            settings: cx.new(|cx| SettingsView::new(window, cx)),
            about: cx.new(|_| AboutView),
        }
    }

    pub fn navigate(&mut self, page: NavPage, cx: &mut Context<Self>) {
        if self.current != page {
            self.current = page;
            debug!("navigate to {} ({})", page.title(), page.route());
            if page == NavPage::Explorer {
                // GPUI 视图常驻内存，构造时不再自动查询：首次进内容浏览页才查
                // 第 1 页，避免启动即在后台拉起整页图片（查询 → 建卡 →
                // `AsyncImage::new` 起拉取）造成卡顿。
                let handle = self.window_handle;
                let view = self.explorer.clone();
                ExplorerView::ensure_first_query(&view, handle, cx);
            }
            if page == NavPage::Failures {
                // 常驻视图不会重建：进页重查一次，任务/外部改动都能看到。
                self.failures.update(cx, |v, cx| v.reload(cx));
            }
            if page == NavPage::User {
                // GPUI 视图常驻内存，切换显示不会重建：进用户页主动重查，
                // 对标 Tauri 版 `User.tsx` 进页 `checkLoginState`。
                // 设置页不重载，避免丢弃用户未保存的编辑。
                let handle = self.window_handle;
                self.user.update(cx, |v, cx| v.refresh(handle, cx));
            }
            cx.notify();
        }
    }

    pub fn current(&self) -> NavPage {
        self.current
    }

    pub fn sidebar_collapsed(&self) -> bool {
        self.sidebar_collapsed
    }

    pub fn failures(&self) -> Entity<FailuresView> {
        self.failures.clone()
    }

    pub fn task_monitor(&self) -> Entity<TaskMonitor> {
        self.monitor.clone()
    }

    /// 底部窄状态栏（对标 story StatusBar Application 节）：
    /// 左 = 后端状态，中 = 任务进度环 + 描述，右 = 计数 / 下载概要；常驻不断行。
    fn render_status_bar(&self, cx: &App) -> impl IntoElement {
        let monitor = self.monitor.read(cx);
        let mut bar = StatusBar::new()
            .w_full()
            .left(self.render_backend_state(cx));
        if let Some(center) = monitor.render_task_center() {
            bar = bar.child(center);
        }
        if let Some(right) = monitor.render_task_right() {
            bar = bar.right(right);
        }
        bar.into_any_element()
    }

    /// 状态栏左侧：后端连接状态（Application 节的 Connected 位）。
    fn render_backend_state(&self, cx: &App) -> AnyElement {
        let row = h_flex().items_center().gap_1();
        match &self.backend_status {
            BackendStatus::Running => row
                .child(Icon::new(IconName::Check).xsmall())
                .child("已连接")
                .into_any_element(),
            BackendStatus::Error { .. } => row
                .text_color(cx.theme().danger)
                .child(Icon::new(IconName::TriangleAlert).xsmall())
                .child("后端异常")
                .into_any_element(),
        }
    }
}

impl Render for WeibackApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current;
        h_flex()
            .size_full()
            .relative()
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
                                        debug!("sidebar collapsed={}", this.sidebar_collapsed);
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_xl().font_bold().child(current.page_title())),
                    )
                    .child(div().flex_1().min_h_0().child(match current {
                        NavPage::OnlineBackup => self.online_backup.clone().into_any_element(),
                        NavPage::Explorer => self.explorer.clone().into_any_element(),
                        NavPage::Manage => self.manage.clone().into_any_element(),
                        NavPage::Failures => self.failures.clone().into_any_element(),
                        NavPage::User => self.user.clone().into_any_element(),
                        NavPage::Settings => self.settings.clone().into_any_element(),
                        NavPage::About => self.about.clone().into_any_element(),
                    }))
                    .child(self.render_status_bar(cx)),
            )
    }
}
