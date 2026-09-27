//! 富文本分段：文本 / 链接 / @ / 话题 / 表情（对标 Tauri 版 `ProcessedText`）。
//!
//! [`tokenize`] 为纯函数（正文 + `emoji_map` + `url_struct` + `inline_map`
//! → [`Segment`]）；渲染为 `flex_wrap` 行内盒：纯文本块自然换行，
//! 链接/表情为原子盒（对标 Tauri 的 inline-flex），点击走 `cx.open_url`。
//! 表情成图前/失败时回退原文（对标 Tauri `Emoji`）。

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::h_flex;
use gpui_kit::*;
use regex::Regex;
use tracing::warn;
use weiback::core::task::AttachedImage;
use weiback::models::UrlStruct;
use weiback::utils::{AT_EXPR, EMAIL_EXPR, EMOJI_EXPR, TOPIC_EXPR, URL_EXPR};

use super::post_card::{AsyncImage, OnImage};

/// 行内表情边长（约 1.2em，对标 Tauri 版）。
pub(crate) const EMOJI_PX: f32 = 18.0;
/// 卡片预览截断长度（按段原子截断，不断链接/表情中间）。
const PREVIEW_CHARS: usize = 200;

pub enum Segment {
    Text(String),
    Link {
        label: String,
        url: String,
    },
    /// 正文内嵌图短链：灯箱未做，点击仅记日志。
    InlinePic {
        pic_id: String,
    },
    /// 显示含 `@`，点开对应微博主页。
    At {
        name: String,
    },
    /// 含两侧 `#`，点开话题搜索。
    Topic(String),
    Emoji {
        image_id: String,
        text: String,
    },
}

impl Segment {
    /// 展示字符数（截断计量用）。
    fn len(&self) -> usize {
        match self {
            Segment::Text(t) => t.chars().count(),
            Segment::Link { label, .. } => label.chars().count(),
            Segment::InlinePic { .. } => "查看图片".chars().count(),
            Segment::At { name } => name.chars().count() + 1,
            Segment::Topic(t) => t.chars().count(),
            Segment::Emoji { text, .. } => text.chars().count(),
        }
    }
}

/// 组合正则：与 Tauri 版 `COMBINED_REGEX` 等价，四个分支直接复用
/// `weiback::utils` 的正则原文（URL 含内部分组，捕获编号见 [`tokenize`]）。
/// 分组：1=URL 全文，2=URL 协议（内部分组，忽略），3=@，4=话题全文，
/// 5=话题内文（内部分组，忽略），6=表情全文，7=表情内文（内部分组，忽略）。
fn combined_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(
            "({})|({})|({})|({})",
            URL_EXPR.as_str(),
            AT_EXPR.as_str(),
            TOPIC_EXPR.as_str(),
            EMOJI_EXPR.as_str(),
        ))
        .expect("rich text combined regex")
    })
}

/// 分词：URL | @ | 话题 | 表情四组（顺序与 Tauri 版 `COMBINED_REGEX` 一致），
/// 邮箱中的 `@` 片段不视为 @（同 Tauri `emailSuffixes` 逻辑）。
pub fn tokenize(
    text: &str,
    emoji_map: &HashMap<String, String>,
    url_struct: Option<&UrlStruct>,
    inline_map: &HashMap<String, String>,
) -> Vec<Segment> {
    let url_map: HashMap<&str, _> = url_struct
        .map(|u| {
            u.0.iter()
                .map(|item| (item.short_url.as_str(), item))
                .collect()
        })
        .unwrap_or_default();

    let mut email_suffixes = HashSet::new();
    for m in EMAIL_EXPR.find_iter(text) {
        if let Some(at) = AT_EXPR.find(m.as_str()) {
            email_suffixes.insert(at.as_str().to_string());
        }
    }

    let mut segments = Vec::new();
    let mut last = 0;
    for caps in combined_re().captures_iter(text) {
        let m = caps.get(0).expect("full match");
        if m.start() > last {
            segments.push(Segment::Text(text[last..m.start()].to_string()));
        }
        if let Some(url) = caps.get(1).map(|m| m.as_str()) {
            if let Some(pic_id) = inline_map.get(url) {
                segments.push(Segment::InlinePic {
                    pic_id: pic_id.clone(),
                });
            } else if let Some(item) = url_map.get(url) {
                let label = if item.url_title.is_empty() {
                    "网页链接".to_string()
                } else {
                    item.url_title.clone()
                };
                segments.push(Segment::Link {
                    label,
                    url: item.long_url.clone().unwrap_or_else(|| url.to_string()),
                });
            } else {
                segments.push(Segment::Link {
                    label: url.to_string(),
                    url: url.to_string(),
                });
            }
        } else if let Some(at) = caps.get(3).map(|m| m.as_str()) {
            if email_suffixes.contains(at) {
                segments.push(Segment::Text(at.to_string()));
            } else {
                segments.push(Segment::At {
                    // '@' 占 1 字节，按字节切安全。
                    name: at[1..].to_string(),
                });
            }
        } else if let Some(topic) = caps.get(4).map(|m| m.as_str()) {
            segments.push(Segment::Topic(topic.to_string()));
        } else if let Some(emoji) = caps.get(6).map(|m| m.as_str()) {
            match emoji_map.get(emoji) {
                Some(image_id) => segments.push(Segment::Emoji {
                    image_id: image_id.clone(),
                    text: emoji.to_string(),
                }),
                None => segments.push(Segment::Text(emoji.to_string())),
            }
        }
        last = m.end();
    }
    if last < text.len() {
        segments.push(Segment::Text(text[last..].to_string()));
    }
    segments
}

/// 按段原子截断（不断链接/表情中间），超长补 "…"。
pub fn truncate(mut segments: Vec<Segment>, max_chars: usize) -> Vec<Segment> {
    let mut used = 0;
    let mut end = segments.len();
    for (i, seg) in segments.iter().enumerate() {
        if used + seg.len() > max_chars {
            end = i;
            break;
        }
        used += seg.len();
    }
    if end < segments.len() {
        segments.truncate(end);
        segments.push(Segment::Text("…".to_string()));
    }
    segments
}

/// 话题搜索 URL 编码（最小实现：非 unreserved 按 UTF-8 编 `%XX`）。
fn encode_query(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn link_span(id: impl Into<ElementId>, label: String, url: String, cx: &App) -> AnyElement {
    div()
        .id(id)
        .text_color(cx.theme().link)
        .underline()
        .cursor_pointer()
        .on_click(move |_, _, cx: &mut App| {
            cx.open_url(&url);
        })
        .child(label)
        .into_any_element()
}

/// 渲染分段为行内盒；`emojis` 为 `image_id → 表情 Entity`（由卡片持有）；
/// `on_image` 为内嵌图点击（灯箱），缺省时仅记日志。
pub fn render(
    segments: &[Segment],
    emojis: &HashMap<String, Entity<AsyncImage>>,
    on_image: Option<OnImage>,
    cx: &App,
) -> AnyElement {
    let mut row = h_flex().flex_wrap().items_center();
    for (i, seg) in segments.iter().enumerate() {
        let el = match seg {
            Segment::Text(t) => div().min_w_0().child(t.clone()).into_any_element(),
            Segment::Link { label, url } => {
                link_span(("rich-link", i), label.clone(), url.clone(), cx)
            }
            Segment::InlinePic { pic_id } => {
                let pic_id = pic_id.clone();
                let on_image = on_image.clone();
                div()
                    .id(("rich-inline-pic", i))
                    .text_color(cx.theme().link)
                    .underline()
                    .cursor_pointer()
                    .on_click(move |_, window, cx: &mut App| match on_image {
                        Some(ref cb) => cb(
                            AttachedImage::Normal { id: pic_id.clone() },
                            window.window_handle(),
                            cx,
                        ),
                        // TODO: 灯箱落地后改为打开原图（当前仅无回调时记日志）。
                        None => warn!("inline pic viewer (unimplemented)"),
                    })
                    .child("查看图片")
                    .into_any_element()
            }
            Segment::At { name } => link_span(
                ("rich-at", i),
                format!("@{name}"),
                format!("https://weibo.com/n/{name}"),
                cx,
            ),
            Segment::Topic(t) => link_span(
                ("rich-topic", i),
                t.clone(),
                format!("https://s.weibo.com/weibo?q={}", encode_query(t)),
                cx,
            ),
            Segment::Emoji { image_id, text } => match emojis.get(image_id) {
                Some(entity) => entity.read(cx).render_emoji(text, EMOJI_PX),
                None => div().child(text.clone()).into_any_element(),
            },
        };
        row = row.child(el);
    }
    row.into_any_element()
}

/// 卡片预览一行调用：分词 → 截断 → 渲染。
pub fn render_preview(
    text: &str,
    emoji_map: &HashMap<String, String>,
    url_struct: Option<&UrlStruct>,
    inline_map: &HashMap<String, String>,
    emojis: &HashMap<String, Entity<AsyncImage>>,
    on_image: Option<OnImage>,
    cx: &App,
) -> AnyElement {
    let segments = truncate(
        tokenize(text, emoji_map, url_struct, inline_map),
        PREVIEW_CHARS,
    );
    render(&segments, emojis, on_image, cx)
}

/// 全文一行调用：分词 → 渲染（预览弹窗用，不截断）。
pub fn render_full(
    text: &str,
    emoji_map: &HashMap<String, String>,
    url_struct: Option<&UrlStruct>,
    inline_map: &HashMap<String, String>,
    emojis: &HashMap<String, Entity<AsyncImage>>,
    on_image: Option<OnImage>,
    cx: &App,
) -> AnyElement {
    let segments = tokenize(text, emoji_map, url_struct, inline_map);
    render(&segments, emojis, on_image, cx)
}
