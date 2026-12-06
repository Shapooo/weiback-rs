//! 设置页的渲染：把表单状态画出来，不做校验（校验在 `form`）。
//!
//! 动作（加载/保存/重置/浏览目录）与状态机留在 `mod.rs`；这里只读字段。

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::Select;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::PathField;
use super::SettingsView;
use super::ops::spawn_load;
use crate::views::common::is_wide;

impl SettingsView {
    /// 三个开关（宽屏两列、窄屏单列）。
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
        let pics = || {
            row(
                "dl-pics",
                "下载图片",
                self.download_pics,
                Self::flip_download_pics,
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
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_4()
                        .child(div().flex_1().child(dark()))
                        .child(div().flex_1().child(pics())),
                )
                .child(html())
                .into_any_element()
        } else {
            v_flex()
                .gap_3()
                .child(dark())
                .child(pics())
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
            |input: &Entity<InputState>, field_kind: PathField, id: &'static str| {
                let v = view.clone();
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(input)))
                    .child(Button::new(id).label("选择…").on_click(
                        move |_, window, cx: &mut App| {
                            Self::browse_path(&v, field_kind, window.window_handle(), cx);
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
                    .child(Input::new(&self.adv_retry)),
            )
            .child(
                field()
                    .label("接口超时时间（秒）")
                    .child(Input::new(&self.adv_timeout)),
            )
            .child(
                field()
                    .label("数据目录")
                    .description(
                        "数据库、图片、视频、会话与下载失败清单统一保存在该目录；改动后需重启应用",
                    )
                    .child(path_control(
                        &self.adv_data_dir,
                        PathField::DataDir,
                        "browse-data-dir",
                    )),
            )
            .child(
                field()
                    .label("数据库文件名")
                    .description("仅文件名（不含路径），保存在数据目录下")
                    .child(Input::new(&self.adv_db_name)),
            )
            .into_any_element()
    }

    /// 缩略图缓存：开关 + 目录 + 配额，随核心设置同按钮保存。
    fn render_thumb_cache(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let thumb_view = view.clone();
        let dir_input = self.thumb_dir_input.clone();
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
                field().label("缓存目录").child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(Input::new(&dir_input)))
                        .child(Button::new("browse-thumb-dir").label("选择…").on_click(
                            move |_, window, cx: &mut App| {
                                Self::browse_path(
                                    &thumb_view,
                                    PathField::ThumbCache,
                                    window.window_handle(),
                                    cx,
                                );
                            },
                        )),
                ),
            )
            .child(
                field()
                    .label("缓存上限（MB）")
                    .description("超限时按修改时间从旧到新自动修剪；实际清理去“数据维护”页")
                    .child(Input::new(&self.thumb_max_input)),
            )
            .into_any_element()
    }

    /// 底部重置 / 保存按钮行：表单不脏或保存中时禁用（对标 Tauri 版 `isChanged`）。
    fn render_actions(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let reset_view = view.clone();
        let save_view = view.clone();
        let save_window = window.window_handle();
        let disabled = self.saving || !self.is_dirty(cx);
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
                    .label(if self.saving {
                        "保存中…"
                    } else {
                        "保存"
                    })
                    .disabled(disabled)
                    .on_click(move |_, window, cx: &mut App| {
                        save_view.update(cx, |v, cx| v.save_config(save_window, window, cx));
                    }),
            )
            .into_any_element()
    }

    /// 快照未就绪时的加载中 / 加载失败占位。
    fn render_loading(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut col = v_flex()
            .gap_3()
            .items_center()
            .justify_center()
            .size_full()
            .child(div().child(if self.load_error.is_some() {
                "设置加载失败"
            } else {
                "正在加载设置…"
            }));
        if let Some(err) = self.load_error.clone() {
            col = col.child(div().text_sm().child(err));
            let view = cx.entity();
            let window_handle = window.window_handle();
            col = col.child(
                Button::new("retry-load-config")
                    .primary()
                    .label("重试")
                    .on_click(move |_, _, cx: &mut App| {
                        spawn_load(view.downgrade(), window_handle, cx);
                    }),
            );
        }
        col.into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 快照未就绪：加载中 / 加载失败占位。
        if self.snapshot.is_none() {
            return self.render_loading(window, cx);
        }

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
