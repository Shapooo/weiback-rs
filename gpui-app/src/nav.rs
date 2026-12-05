//! 页面清单（叶子模块：只依赖 gpui 侧的类型，不依赖 crate 内任何模块）。
//!
//! 一个页面在这里**只声明一次**：枚举变体 + [`PAGES`] 里一行元数据。
//! 导航标题、内容区大标题、侧边栏图标、菜单顺序全部读这张表——此前它们散在
//! `app.rs`（`all`/`title`/`page_title`/`route`）+ `sidebar.rs`（`icon`）+
//! 渲染 `match` 里，加一个页面要改 6 处且极易漏。
//!
//! 唯一留在 `app.rs` 的是"页面 → 实体"的 `match`：那里必须是具体类型
//! （每个页面是不同 `Entity<T>`），无法表驱动。

use gpui_kit_assets::IconName;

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

/// 单个页面的静态元数据。字段与渲染位置一一对应，不重复定义。
pub struct PageMeta {
    pub page: NavPage,
    /// 侧边栏菜单文字。
    pub nav_title: &'static str,
    /// 内容区顶部大标题。
    pub heading: &'static str,
    /// 侧边栏图标（Lucide 图标集，见 gpui-kit-assets）。
    pub icon: IconName,
}

/// 全部页面，顺序即侧边栏顺序。
pub const PAGES: &[PageMeta] = &[
    PageMeta {
        page: NavPage::OnlineBackup,
        nav_title: "备 份",
        heading: "在线备份任务",
        icon: IconName::CloudDownload,
    },
    PageMeta {
        page: NavPage::Explorer,
        nav_title: "内容浏览",
        heading: "内容浏览与处理",
        icon: IconName::Archive,
    },
    PageMeta {
        page: NavPage::Manage,
        nav_title: "数据维护",
        heading: "全局数据维护",
        icon: IconName::Database,
    },
    PageMeta {
        page: NavPage::Failures,
        nav_title: "下载失败",
        heading: "下载失败重试",
        icon: IconName::CircleAlert,
    },
    PageMeta {
        page: NavPage::User,
        nav_title: "用 户",
        heading: "用户账号管理",
        icon: IconName::CircleUser,
    },
    PageMeta {
        page: NavPage::Settings,
        nav_title: "设 置",
        heading: "设置",
        icon: IconName::Settings,
    },
    PageMeta {
        page: NavPage::About,
        nav_title: "关 于",
        heading: "关于",
        icon: IconName::Info,
    },
];

impl NavPage {
    /// 本页的元数据（`PAGES` 为有限集合，找不到即表漏行了）。
    pub fn meta(self) -> &'static PageMeta {
        PAGES
            .iter()
            .find(|m| m.page == self)
            .expect("every NavPage must be listed in nav::PAGES")
    }

    pub fn nav_title(self) -> &'static str {
        self.meta().nav_title
    }

    pub fn heading(self) -> &'static str {
        self.meta().heading
    }
}
