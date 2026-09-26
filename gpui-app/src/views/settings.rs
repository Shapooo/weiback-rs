//! 设置页：开关 / 下拉 / 数字输入 / 高级设置分组。
//! 内容居中收窄；保存/重置均为 stub。

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::GroupBox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{AppContext as _, *};

use super::common::{cycle_select, is_wide};
use crate::app::QUALITIES;

pub struct SettingsView {
    per_html_input: Entity<InputState>,
    adv_backup_interval: Entity<InputState>,
    adv_other_interval: Entity<InputState>,
    adv_fetch_count: Entity<InputState>,
    adv_retry: Entity<InputState>,
    adv_timeout: Entity<InputState>,
    adv_pic_path: Entity<InputState>,
    adv_video_path: Entity<InputState>,
    adv_dev_path: Entity<InputState>,
    quality_idx: usize,
    dark_mode: bool,
    download_pics: bool,
    static_html: bool,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = |window: &mut Window, cx: &mut Context<Self>, ph: &str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        Self {
            per_html_input: text(window, cx, "每个 HTML 文件包含的微博数，默认 200"),
            adv_backup_interval: text(window, cx, "备份任务间隔（秒）"),
            adv_other_interval: text(window, cx, "其他任务间隔（秒）"),
            adv_fetch_count: text(window, cx, "单次抓取的微博数量"),
            adv_retry: text(window, cx, "接口重试次数"),
            adv_timeout: text(window, cx, "接口超时时间（秒）"),
            adv_pic_path: text(window, cx, "图片保存路径"),
            adv_video_path: text(window, cx, "视频保存路径"),
            adv_dev_path: text(window, cx, "开发者模式输出路径"),
            quality_idx: 0,
            dark_mode: false,
            download_pics: true,
            static_html: false,
        }
    }

    fn switch_row(
        id: &'static str,
        label: &'static str,
        checked: bool,
        view: &Entity<Self>,
        on_flip: impl Fn(&mut Self) -> bool + 'static,
    ) -> Switch {
        let view = view.clone();
        Switch::new(id)
            .label(label)
            .checked(checked)
            .on_click(move |new_value, _, cx: &mut App| {
                cx.update_entity(&view, |this, cx| {
                    let v = on_flip(this);
                    debug_assert_eq!(v, *new_value);
                    println!("[stub] {id} -> {new_value}");
                    cx.notify();
                });
            })
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let row =
            |id: &'static str, label: &'static str, checked: bool, flip: fn(&mut Self) -> bool| {
                Self::switch_row(id, label, checked, &view, flip)
            };

        let switches = if is_wide(window) {
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_4()
                        .child(div().flex_1().child(row(
                            "dark-mode",
                            "暗色模式",
                            self.dark_mode,
                            |this| {
                                this.dark_mode = !this.dark_mode;
                                this.dark_mode
                            },
                        )))
                        .child(div().flex_1().child(row(
                            "dl-pics",
                            "下载图片",
                            self.download_pics,
                            |this| {
                                this.download_pics = !this.download_pics;
                                this.download_pics
                            },
                        ))),
                )
                .child(row(
                    "static-html",
                    "生成纯静态 HTML（无点击放大等功能）",
                    self.static_html,
                    {
                        |this: &mut Self| {
                            this.static_html = !this.static_html;
                            this.static_html
                        }
                    },
                ))
                .into_any_element()
        } else {
            v_flex()
                .gap_3()
                .child(row(
                    "dark-mode",
                    "暗色模式",
                    self.dark_mode,
                    |this: &mut Self| {
                        this.dark_mode = !this.dark_mode;
                        this.dark_mode
                    },
                ))
                .child(row(
                    "dl-pics",
                    "下载图片",
                    self.download_pics,
                    |this: &mut Self| {
                        this.download_pics = !this.download_pics;
                        this.download_pics
                    },
                ))
                .child(row(
                    "static-html",
                    "生成纯静态 HTML（无点击放大等功能）",
                    self.static_html,
                    |this: &mut Self| {
                        this.static_html = !this.static_html;
                        this.static_html
                    },
                ))
                .into_any_element()
        };

        let quality = cycle_select(
            "pic-quality",
            &QUALITIES,
            self.quality_idx,
            cx,
            |this: &mut Self, cx| {
                this.quality_idx = (this.quality_idx + 1) % QUALITIES.len();
                println!("[stub] picture quality -> {}", QUALITIES[this.quality_idx]);
                cx.notify();
            },
        );

        let numbers = if is_wide(window) {
            h_flex()
                .gap_3()
                .child(div().flex_1().min_w(px(240.)).child(quality))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(240.))
                        .child(Input::new(&self.per_html_input)),
                )
                .into_any_element()
        } else {
            // 窄屏分支需要第二个 picker 实例：quality 只能被 child() 消费一次。
            v_flex()
                .gap_3()
                .child(Input::new(&self.per_html_input))
                .into_any_element()
        };

        let advanced_grid = if is_wide(window) {
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().child(Input::new(&self.adv_backup_interval)))
                        .child(div().flex_1().child(Input::new(&self.adv_other_interval))),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().child(Input::new(&self.adv_fetch_count)))
                        .child(div().flex_1().child(Input::new(&self.adv_retry))),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().child(Input::new(&self.adv_timeout)))
                        .child(div().flex_1().child(Input::new(&self.adv_pic_path))),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().child(Input::new(&self.adv_video_path)))
                        .child(div().flex_1().child(Input::new(&self.adv_dev_path))),
                )
                .into_any_element()
        } else {
            v_flex()
                .gap_3()
                .child(Input::new(&self.adv_backup_interval))
                .child(Input::new(&self.adv_other_interval))
                .child(Input::new(&self.adv_fetch_count))
                .child(Input::new(&self.adv_retry))
                .child(Input::new(&self.adv_timeout))
                .child(Input::new(&self.adv_pic_path))
                .child(Input::new(&self.adv_video_path))
                .child(Input::new(&self.adv_dev_path))
                .into_any_element()
        };

        h_flex()
            .justify_center()
            .child(
                v_flex()
                    .gap_4()
                    .w_full()
                    .max_w(px(760.))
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
                        h_flex()
                            .gap_2()
                            .justify_end()
                            .child(Button::new("reset-config").ghost().label("重置").on_click(
                                |_, _, _| {
                                    println!("[stub] reset config to defaults");
                                },
                            ))
                            .child(Button::new("save-config").primary().label("保存").on_click(
                                |_, _, _| {
                                    println!("[stub] save_config()");
                                },
                            )),
                    ),
            )
            .into_any_element()
    }
}
