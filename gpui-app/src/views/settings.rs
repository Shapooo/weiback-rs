//! 设置页：读写后端 `Config`。
//!
//! - 打开页面即经 `BackendClient::get_config` 加载并填充表单；
//! - 保存：将表单收集为 `Config` 经 `set_config` 落盘，成功刷新快照；
//! - 重置：将表单恢复为上次加载/保存的快照；
//! - 后端错误与数字解析错误经 `Notification` 上屏。
//!
//! 未接入（后续）：脏检查禁用按钮、路径选择器、`dark_mode` 接主题系统。

use std::time::Duration;

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{IndexPath, h_flex, v_flex};
use gpui_kit::{AppContext as _, *};
use weiback::config::Config;
use weiback::models::PictureDefinition;

use super::common::is_wide;
use crate::backend::{BackendClient, notify_error, notify_success};

/// 图片清晰度下拉（顺序与 Tauri 版一致）。
const QUALITIES: [&str; 7] = ["原始尺寸", "高", "中高", "中", "中低", "低", "缩略图"];

/// `QUALITIES` 下标 <-> `PictureDefinition` 映射（顺序与 Tauri 版一致）。
const QUALITY_DEFS: [PictureDefinition; 7] = [
    PictureDefinition::RealOriginal,
    PictureDefinition::Largest,
    PictureDefinition::Mw2000,
    PictureDefinition::Original,
    PictureDefinition::Large,
    PictureDefinition::Bmiddle,
    PictureDefinition::Thumbnail,
];

fn quality_to_idx(def: PictureDefinition) -> usize {
    QUALITY_DEFS.iter().position(|d| *d == def).unwrap_or(0)
}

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
    quality_select: Entity<SelectState<Vec<&'static str>>>,
    quality_idx: usize,
    dark_mode: bool,
    download_pics: bool,
    static_html: bool,
    /// 上次加载/保存的快照；`None` = 尚未加载成功。
    snapshot: Option<Config>,
    load_error: Option<String>,
    saving: bool,
    _subs: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = |window: &mut Window, cx: &mut Context<Self>, ph: &str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let this = Self {
            per_html_input: text(window, cx, "每个 HTML 文件包含的微博数，默认 200"),
            adv_backup_interval: text(window, cx, "备份任务间隔（秒）"),
            adv_other_interval: text(window, cx, "其他任务间隔（秒）"),
            adv_fetch_count: text(window, cx, "单次抓取的微博数量"),
            adv_retry: text(window, cx, "接口重试次数"),
            adv_timeout: text(window, cx, "接口超时时间（秒）"),
            adv_pic_path: text(window, cx, "图片保存路径"),
            adv_video_path: text(window, cx, "视频保存路径"),
            adv_dev_path: text(window, cx, "开发者模式输出路径"),
            quality_select: cx.new(|cx| {
                SelectState::new(
                    QUALITIES.to_vec(),
                    Some(IndexPath::default().row(0)),
                    window,
                    cx,
                )
            }),
            quality_idx: 0,
            dark_mode: false,
            download_pics: true,
            static_html: false,
            snapshot: None,
            load_error: None,
            saving: false,
            _subs: Vec::new(),
        };
        let mut this = this;
        this._subs.push(cx.subscribe_in(
            &this.quality_select,
            window,
            |this: &mut Self,
             _: &Entity<SelectState<Vec<&'static str>>>,
             event: &SelectEvent<Vec<&'static str>>,
             _,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Some(idx) = QUALITIES.iter().position(|s| s == value)
                {
                    this.quality_idx = idx;
                    cx.notify();
                }
            },
        ));
        spawn_load(cx.weak_entity(), window.window_handle(), cx);
        this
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

    /// 将快照写入表单（含各输入框与清晰度下拉）。
    fn apply_config(&mut self, cfg: Config, window: &mut Window, cx: &mut Context<Self>) {
        self.download_pics = cfg.download_pictures;
        self.static_html = cfg.static_html;
        self.quality_idx = quality_to_idx(cfg.picture_definition);
        let quality_idx = self.quality_idx;
        cx.update_entity(&self.quality_select.clone(), |s, cx| {
            s.set_selected_index(Some(IndexPath::default().row(quality_idx)), window, cx)
        });
        let mut set = |input: &Entity<InputState>, value: String| {
            cx.update_entity(input, |s, cx| s.set_value(value, window, cx));
        };
        set(&self.per_html_input.clone(), cfg.posts_per_html.to_string());
        set(
            &self.adv_backup_interval.clone(),
            cfg.backup_task_interval.as_secs().to_string(),
        );
        set(
            &self.adv_other_interval.clone(),
            cfg.other_task_interval.as_secs().to_string(),
        );
        set(&self.adv_fetch_count.clone(), cfg.posts_count.to_string());
        set(
            &self.adv_retry.clone(),
            cfg.sdk_config.retry_times.to_string(),
        );
        set(
            &self.adv_timeout.clone(),
            cfg.sdk_config.timeout.as_secs().to_string(),
        );
        set(
            &self.adv_pic_path.clone(),
            cfg.picture_path.to_string_lossy().into_owned(),
        );
        set(
            &self.adv_video_path.clone(),
            cfg.video_path.to_string_lossy().into_owned(),
        );
        self.snapshot = Some(cfg);
        self.load_error = None;
        cx.notify();
    }

    /// 从表单收集为 `Config`（以快照为底，只覆盖本页可编辑字段）。
    fn collect_config(&self, cx: &App) -> Result<Config, String> {
        let base = self.snapshot.clone().ok_or("设置尚未加载完成")?;
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let parse_u32 = |raw: String, name: &str| {
            raw.parse::<u32>()
                .map_err(|_| format!("{name}必须是数字，当前值：{raw:?}"))
        };
        let posts_per_html = parse_u32(text(&self.per_html_input), "每个 HTML 微博数")?;
        let backup_secs = parse_u32(text(&self.adv_backup_interval), "备份任务间隔")?;
        let other_secs = parse_u32(text(&self.adv_other_interval), "其他任务间隔")?;
        let posts_count = parse_u32(text(&self.adv_fetch_count), "单次抓取数")?;
        let retry_raw = text(&self.adv_retry);
        let retry_times = retry_raw
            .parse::<u8>()
            .map_err(|_| format!("接口重试次数必须是数字，当前值：{retry_raw:?}"))?;
        let timeout_secs = parse_u32(text(&self.adv_timeout), "接口超时时间")?;
        let mut sdk_config = base.sdk_config;
        sdk_config.retry_times = retry_times;
        sdk_config.timeout = Duration::from_secs(timeout_secs as u64);
        Ok(Config {
            download_pictures: self.download_pics,
            picture_definition: QUALITY_DEFS[self.quality_idx],
            backup_task_interval: Duration::from_secs(backup_secs as u64),
            other_task_interval: Duration::from_secs(other_secs as u64),
            posts_per_html,
            posts_count,
            static_html: self.static_html,
            picture_path: text(&self.adv_pic_path).into(),
            video_path: text(&self.adv_video_path).into(),
            sdk_config,
            ..base
        })
    }
}

/// 经 Actor 加载配置并填充表单（打开页面 / 重试时调用）。
fn spawn_load(
    view: WeakEntity<SettingsView>,
    window_handle: gpui_kit::AnyWindowHandle,
    cx: &mut App,
) {
    let client: BackendClient = cx.read_global(|c: &BackendClient, _| c.clone());
    cx.spawn(async move |cx| {
        let result = client.get_config().await;
        cx.update(|cx| {
            let _ = window_handle.update(cx, |_, window, cx| match result {
                Ok(cfg) => {
                    let _ = view.update(cx, |v, cx| v.apply_config(cfg, window, cx));
                }
                Err(e) => {
                    let _ = view.update(cx, |v, cx| {
                        v.load_error = Some(e.clone());
                        cx.notify();
                    });
                    notify_error(window, cx, "加载设置失败", &e);
                }
            });
        });
    })
    .detach();
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 加载中 / 加载失败占位。
        if self.snapshot.is_none() {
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
            return col.into_any_element();
        }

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

        let quality = Select::new(&self.quality_select).w_full();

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
            v_flex()
                .gap_3()
                .child(Select::new(&self.quality_select).w_full())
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

        let busy = self.saving;
        let save_view = view.clone();
        let reset_view = view.clone();
        let save_window = window.window_handle();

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
                                h_flex()
                                    .gap_2()
                                    .justify_end()
                                    .child(
                                        Button::new("reset-config")
                                            .ghost()
                                            .label("重置")
                                            .disabled(busy)
                                            .on_click(move |_, window, cx: &mut App| {
                                                cx.update_entity(&reset_view, |v, cx| {
                                                    if let Some(cfg) = v.snapshot.clone() {
                                                        v.apply_config(cfg, window, cx);
                                                    }
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new("save-config")
                                            .primary()
                                            .label(if busy { "保存中…" } else { "保存" })
                                            .disabled(busy)
                                            .on_click(move |_, window, cx: &mut App| {
                                        let cfg = match cx
                                            .update_entity(&save_view, |v, cx| v.collect_config(cx))
                                        {
                                            Ok(cfg) => cfg,
                                            Err(msg) => {
                                                notify_error(window, cx, "设置有误", &msg);
                                                return;
                                            }
                                        };
                                        let client: BackendClient =
                                            cx.read_global(|c: &BackendClient, _| c.clone());
                                        cx.update_entity(&save_view, |v, cx| {
                                            v.saving = true;
                                            cx.notify();
                                        });
                                        let done_view = save_view.clone();
                                        cx.spawn(async move |cx| {
                                            let result = client.set_config(cfg.clone()).await;
                                            cx.update(|cx| {
                                                let _ = save_window.update(cx, |_, window, cx| {
                                                    match result {
                                                        Ok(()) => {
                                                            done_view.update(cx, |v, cx| {
                                                                v.snapshot = Some(cfg);
                                                                v.saving = false;
                                                                cx.notify();
                                                            });
                                                            notify_success(
                                                                window,
                                                                cx,
                                                                "设置已保存",
                                                            );
                                                        }
                                                        Err(e) => {
                                                            done_view.update(cx, |v, cx| {
                                                                v.saving = false;
                                                                cx.notify();
                                                            });
                                                            notify_error(
                                                                window,
                                                                cx,
                                                                "保存设置失败",
                                                                &e,
                                                            );
                                                        }
                                                    }
                                                });
                                            });
                                        })
                                        .detach();
                                    }),
                            ),
                    ),
                ),
            )
            .into_any_element()
    }
}
