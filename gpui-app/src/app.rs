//! 组合根：页面分发 + 侧边栏状态。
//!
//! 这里是唯一允许"认识所有页面"的地方：每个页面是不同 `Entity<T>`，所以
//! "页面 → 实体"的 `match` 必须留在这里；页面的标题与图标则统一来自
//! [`crate::nav::PAGES`]，不在此重复。各页面的输入框、选项等状态由各视图
//! Entity 自己持有（见 `views/`）。

use std::rc::Rc;

use gpui_kit::component::sidebar::SidebarToggleButton;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit_assets::IconName;
use tracing::debug;

use crate::backend::BackendStatus;
use crate::components::sidebar::{OnNav, SidebarModel, render_sidebar};
use crate::components::task_monitor::{TaskMonitor, render_task_center, render_task_right};
use crate::nav::NavPage;
use crate::views::about::AboutView;
use crate::views::explorer::ExplorerView;
use crate::views::failures::FailuresView;
use crate::views::manage::ManageView;
use crate::views::online_backup::OnlineBackupView;
use crate::views::settings::SettingsView;
use crate::views::user::UserView;

pub struct WeibackApp {
    current: NavPage,
    sidebar_collapsed: bool,
    /// 主窗口句柄：导航切换等无 `Window` 上下文处经它回前景（如用户页重查的通知）。
    window_handle: AnyWindowHandle,
    /// 后端启停状态在 `TaskMonitor` 里（由 `BackendEvent::Status` 推送），
    /// 状态栏就地读，不再由 `main.rs` 传一个只在启动时有效的快照。
    monitor: Entity<TaskMonitor>,
    online_backup: Entity<OnlineBackupView>,
    explorer: Entity<ExplorerView>,
    manage: Entity<ManageView>,
    failures: Entity<FailuresView>,
    user: Entity<UserView>,
    settings: Entity<SettingsView>,
    about: Entity<AboutView>,
    /// 侧边栏点击回调：持弱引用回到自身，避免 `Entity` ↔ `Rc` 成环。
    /// 只建一次（不是每帧新建），侧边栏只认这个闭包，不认识 `WeibackApp`。
    on_nav: OnNav,
}

impl WeibackApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        debug!("WeibackApp created, page={:?}", NavPage::OnlineBackup);
        let monitor = cx.new(|_| TaskMonitor::new());
        let weak = cx.entity().downgrade();
        let on_nav: OnNav = Rc::new(move |page, _window, cx| {
            if let Some(this) = weak.upgrade() {
                this.update(cx, |app, cx| app.navigate(page, cx));
            }
        });
        Self {
            current: NavPage::OnlineBackup,
            sidebar_collapsed: false,
            window_handle: window.window_handle(),
            monitor: monitor.clone(),
            online_backup: cx.new(|cx| OnlineBackupView::new(window, cx, monitor.clone())),
            explorer: cx.new(|cx| ExplorerView::new(window, cx, monitor.clone())),
            manage: cx.new(|cx| ManageView::new(monitor.clone(), cx)),
            failures: cx.new(|cx| FailuresView::new(window, cx, monitor.clone())),
            user: cx.new(|cx| UserView::new(window, cx)),
            settings: cx.new(|cx| SettingsView::new(window, cx)),
            about: cx.new(|_| AboutView),
            on_nav,
        }
    }

    pub fn navigate(&mut self, page: NavPage, cx: &mut Context<Self>) {
        if self.current != page {
            self.current = page;
            debug!("navigate to {} ({:?})", page.heading(), page);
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

    pub fn task_monitor(&self) -> Entity<TaskMonitor> {
        self.monitor.clone()
    }

    /// 当前页面的实体（唯一需要具体类型的地方，无法表驱动）。
    fn page_content(&self, page: NavPage) -> AnyElement {
        match page {
            NavPage::OnlineBackup => self.online_backup.clone().into_any_element(),
            NavPage::Explorer => self.explorer.clone().into_any_element(),
            NavPage::Manage => self.manage.clone().into_any_element(),
            NavPage::Failures => self.failures.clone().into_any_element(),
            NavPage::User => self.user.clone().into_any_element(),
            NavPage::Settings => self.settings.clone().into_any_element(),
            NavPage::About => self.about.clone().into_any_element(),
        }
    }

    /// 底部窄状态栏（对标 story StatusBar Application 节）：
    /// 左 = 后端状态，中 = 任务进度环 + 描述，右 = 计数 / 下载概要；常驻不断行。
    fn render_status_bar(&self, cx: &App) -> impl IntoElement {
        let monitor = self.monitor.read(cx);
        let mut bar = StatusBar::new()
            .w_full()
            .left(self.render_backend_state(cx));
        if let Some(center) = render_task_center(monitor) {
            bar = bar.child(center);
        }
        if let Some(right) = render_task_right(monitor) {
            bar = bar.right(right);
        }
        bar.into_any_element()
    }

    /// 状态栏左侧：后端连接状态（Application 节的 Connected 位）。
    fn render_backend_state(&self, cx: &App) -> AnyElement {
        let row = h_flex().items_center().gap_1();
        match self.monitor.read(cx).backend_status() {
            BackendStatus::Running => row
                .child(Icon::new(IconName::Check).xsmall())
                .child("已连接")
                .into_any_element(),
            // actor 捕获到 panic：请求已失败，进程还活着。诚实提示需重启，
            // 而不是继续显示"已连接"。
            BackendStatus::Crashed => row
                .text_color(cx.theme().danger)
                .child(Icon::new(IconName::TriangleAlert).xsmall())
                .child("后端异常（需重启）")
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
        // 徽标数据在这里取（组合根知道所有页面），侧边栏只收结果。
        let failed_count = self.failures.read(cx).count();
        let sidebar = SidebarModel {
            current,
            collapsed: self.sidebar_collapsed,
            failed_count,
            monitor: self.monitor.clone(),
        };
        h_flex()
            .size_full()
            .relative()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(render_sidebar(sidebar, self.on_nav.clone(), cx))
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
                            .child(div().text_xl().font_bold().child(current.heading())),
                    )
                    .child(div().flex_1().min_h_0().child(self.page_content(current)))
                    .child(self.render_status_bar(cx)),
            )
    }
}
