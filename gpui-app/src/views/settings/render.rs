//! 设置页的渲染：把表单状态画出来，不做校验（校验在 `form`）。
//!
//! 动作（保存/重置/浏览目录）与状态机留在 `mod.rs`；这里只读字段。

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::Select;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::SettingsView;
use super::ops::SaveOutcome;
use crate::ui_bridge::{notify_error, notify_success};
use crate::views::common::is_wide;

impl SettingsView {
    /// 两个开关（宽屏两列、窄屏单列）。
    fn render_switches(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let row = |id: &'static str,
                   label: &'static str,
                   checked: bool,
                   flip: fn(&mut Self, &mut App) -> bool| {
            Self::switch_row(id, label, checked, &view, flip)
        };
        let dark = || {
            row(
                "dark-mode",
                "暗色模式",
                self.dark_mode,
                Self::flip_dark_mode,
            )
        };
        let html = || {
            row(
                "static-html",
                "生成纯静态 HTML（无点击放大等功能）",
                self.static_html,
                Self::flip_static_html,
            )
        };
        if is_wide(window) {
            h_flex()
                .gap_4()
                .child(div().flex_1().child(dark()))
                .child(div().flex_1().child(html()))
                .into_any_element()
        } else {
            v_flex()
                .gap_3()
                .child(dark())
                .child(html())
                .into_any_element()
        }
    }

    /// 清晰度下拉 + 每 HTML 微博数（标签常驻，宽屏两列、窄屏单列）。
    fn render_numbers(&self, window: &mut Window, _cx: &mut Context<Self>) -> AnyElement {
        v_form()
            .columns(if is_wide(window) { 2 } else { 1 })
            .child(
                field()
                    .label("图片清晰度")
                    .child(Select::new(&self.quality_select).w_full()),
            )
            .child(
                field()
                    .label("每个 HTML 文件包含的微博数")
                    .child(Input::new(&self.per_html_input)),
            )
            .into_any_element()
    }

    /// 高级设置：标签常驻的表单（宽屏两列、窄屏单列）+ 路径选择行。
    fn render_advanced(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let path_control =
            |input: &Entity<InputState>, id: &'static str| {
                let v = view.clone();
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(input)))
                    .child(Button::new(id).label("选择…").on_click(
                        move |_, window, cx: &mut App| {
                            Self::browse_path(&v, window.window_handle(), cx);
                        },
                    ))
            };
        v_form()
            .columns(if is_wide(window) { 2 } else { 1 })
            .child(
                field()
                    .label("备份任务间隔（秒）")
                    .child(Input::new(&self.adv_backup_interval)),
            )
            .child(
                field()
                    .label("其他任务间隔（秒）")
                    .child(Input::new(&self.adv_other_interval)),
            )
            .child(
                field()
                    .label("单次抓取的微博数量")
                    .description("收藏和用户微博接口单次返回的数量")
                    .child(Input::new(&self.adv_fetch_count)),
            )
            .child(
                field()
                    .label("接口重试次数")
                    .description("重启后生效")
                    .child(Input::new(&self.adv_retry)),
            )
            .child(
                field()
                    .label("接口超时时间（秒）")
                    .description("重启后生效")
                    .child(Input::new(&self.adv_timeout)),
            )
            .child(
                field()
                    .label("数据目录")
                    .description(
                        "数据库、图片、视频、会话与下载失败清单统一保存在该目录；重启后生效",
                    )
                    .child(path_control(&self.adv_data_dir, "browse-data-dir")),
            )
            .child(
                field()
                    .label("数据库文件名")
                    .description("仅文件名（不含路径），保存在数据目录下；重启后生效")
                    .child(Input::new(&self.adv_db_name)),
            )
            .into_any_element()
    }

    /// 缩略图缓存：开关 + 配额（目录固定由默认缓存目录派生，不再可配置）。
    fn render_thumb_cache(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        v_flex()
            .gap_3()
            .child(Self::switch_row(
                "thumb-cache-enabled",
                "启用缩略图磁盘缓存（冷启动免重新解码）",
                self.thumb_enabled,
                &view,
                Self::flip_thumb_enabled,
            ))
            .child(
                field()
                    .label("缓存上限（MB）")
                    .description("超限时按修改时间从旧到新自动修剪；实际清理去“数据维护”页")
                    .child(Input::new(&self.thumb_max_input)),
            )
            .into_any_element()
    }

    /// 底部重置 / 保存按钮行：表单不脏时禁用（对标 Tauri 版 `isChanged`）。
    fn render_actions(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let reset_view = view.clone();
        let save_view = view.clone();
        let disabled = !self.is_dirty(cx);
        h_flex()
            .gap_2()
            .justify_end()
            .child(
                Button::new("reset-config")
                    .ghost()
                    .label("重置")
                    .disabled(disabled)
                    .on_click(move |_, window, cx: &mut App| {
                        reset_view.update(cx, |v, cx| v.reset_form(window, cx));
                    }),
            )
            .child(
                Button::new("save-config")
                    .primary()
                    .label("保存")
                    .disabled(disabled)
                    .on_click(move |_, window, cx: &mut App| {
                        let outcome = save_view.update(cx, |v, cx| v.save_config(window, cx));
                        match outcome {
                            SaveOutcome::Saved => notify_success(window, cx, "设置已保存"),
                            SaveOutcome::Invalid(msg) => notify_error(window, cx, "设置有误", msg),
                            SaveOutcome::Failed(err) => {
                                notify_error(window, cx, "保存设置失败", err)
                            }
                        }
                    }),
            )
            .into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let switches = self.render_switches(window, cx);

        let numbers = self.render_numbers(window, cx);

        let advanced_grid = self.render_advanced(window, cx);

        let thumb_cache = self.render_thumb_cache(cx);

        let actions = self.render_actions(window, cx);

        h_flex()
            .justify_center()
            .child(
                GroupBox::new()
                    .outline()
                    .w_full()
                    .max_w(px(760.))
                    .child(
                        v_flex()
                            .gap_4()
                            .child(
                                GroupBox::new()
                                    .title("基本设置")
                                    .child(v_flex().gap_3().child(switches).child(numbers)),
                            )
                            .child(
                                GroupBox::new().title("高级设置").child(
                                    v_flex()
                                        .gap_3()
                                        .child(div().text_sm().child(
                                            "修改前确定你知道你在做什么，不当的设置可能会导致程序异常。",
                                        ))
                                        .child(advanced_grid),
                                ),
                            )
                            .child(
                                GroupBox::new()
                                    .title("缩略图缓存")
                                    .child(thumb_cache),
                            )
                            .child(actions),
                    ),
                )
            .into_any_element()
    }
}
