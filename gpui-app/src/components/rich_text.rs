//! 富文本：分词 → Markdown 源码 → `TextView` 行内排版（对标 Tauri 版 `ProcessedText`）。
//!
//! [`tokenize`] 为纯函数（正文 + `emoji_map` + `url_struct` + `inline_map`
//! → [`Segment]`）；[`to_markdown`] 把分段拼成 Markdown（纯文本转义，链接/@/
//! 话题/内嵌图生成链接语法，表情生成自定义图片语法）；渲染交给
//! `gpui_kit::base::TextView` 做真正的行内排版 + `max_lines` 行裁，不再按字符截断。
//! 表情图由 [`EmojiPlugin`] 以行内原子对象形式插入（加载中/失败回退原文，
//! 对标 Tauri `Emoji`）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use gpui_kit::base::{
    InlineElement, InlineRenderContext, MarkdownNode, MarkdownParseContext, MarkdownPlugin,
    TextView, markdown_ast,
};
use gpui_kit::*;
use regex::Regex;
use weiback::models::UrlStruct;
use weiback::text::{AT_EXPR, EMAIL_EXPR, EMOJI_EXPR, TOPIC_EXPR, URL_EXPR};

/// 表情成图查询：`Arc` + `Send/Sync` 是因为 `MarkdownPlugin` / `TextView` 的
/// 处理器要求线程安全的回调（实际调用仍在 UI 线程）。
type EmojiImageFn = dyn Fn(&str, &App) -> Option<Arc<Image>> + Send + Sync;
/// 内嵌图点击回调（同上，要求线程安全外壳）。
type InlinePicFn = dyn Fn(&str, &mut Window, &mut App) + Send + Sync;

/// 行内表情边长（约 1.2em，对标 Tauri 版）。
pub(crate) const EMOJI_PX: f32 = 18.0;
/// 表情图基线：顶部到字母基线的距离（18px 图，底部约 4px 落在基线之下，
/// 与文本下行部对齐；效果待真机确认）。
const EMOJI_BASELINE_PX: f32 = 14.0;
/// 卡片预览最大行数（对标 Tauri 版 `maxLines={3}`）。
const PREVIEW_MAX_LINES: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Link {
        label: String,
        url: String,
    },
    /// 正文内嵌图短链：点击进灯箱看原图（经卡片的灯箱回调）。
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

/// Markdown 转义：ASCII 标点前加反斜杠，使 `#`/`-`/`>` 行首、`*_[]()`
/// 等全部失去语法含义；CJK 与空白原样保留。
fn escape_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// 分段拼成 Markdown 源码：纯文本转义；链接/@/话题/内嵌图生成链接语法
///（目标用 `<>` 包裹，容纳空格与括号）；表情生成 `![原文](emoji:<id>)`，
///由 [`EmojiPlugin`] 认领渲染。
pub fn to_markdown(segments: &[Segment]) -> String {
    let mut out = String::new();
    for seg in segments {
        match seg {
            Segment::Text(t) => out.push_str(&escape_md(t)),
            Segment::Link { label, url } => {
                out.push_str(&format!("[{}](<{}>)", escape_md(label), url));
            }
            Segment::InlinePic { pic_id } => {
                out.push_str(&format!("[查看图片](<inline-pic:{pic_id}>)"));
            }
            Segment::At { name } => {
                out.push_str(&format!(
                    "[{}](<https://weibo.com/n/{name}>)",
                    escape_md(&format!("@{name}")),
                ));
            }
            Segment::Topic(t) => {
                out.push_str(&format!(
                    "[{}](<https://s.weibo.com/weibo?q={}>)",
                    escape_md(t),
                    encode_query(t),
                ));
            }
            Segment::Emoji { image_id, text } => {
                out.push_str(&format!("![{}](<emoji:{image_id}>)", escape_md(text)));
            }
        }
    }
    out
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

/// 行内表情插件：认领 `![原文](emoji:<image_id>)` 图片节点。
///
/// 成图时返回固定边长的行内原子对象（显式基线，混排不错位）；
/// 加载中 / 失败 / 无对应 Entity 时返回 `None`，框架降级显示 alt 原文
///（对标 Tauri `Emoji` 的文本回退；卡片收到成图通知后重绘即换上图片）。
struct EmojiPlugin {
    /// 表情 id → 已加载图片；由宿主提供（本模块不认识卡片，也不认识图片实体）。
    emoji_image: Arc<EmojiImageFn>,
}

impl MarkdownPlugin for EmojiPlugin {
    fn name(&self) -> &str {
        "emoji"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Image(image) = node else {
            return None;
        };
        let image_id = image.url.strip_prefix("emoji:")?.to_string();
        Some(MarkdownNode::new("emoji", image_id).text(image.alt.clone()))
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        _: &InlineRenderContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let image_id = node.data::<String>()?;
        let image = (self.emoji_image)(image_id.as_str(), cx)?;
        Some(
            InlineElement::new(
                img(ImageSource::Image(image))
                    .w(px(EMOJI_PX))
                    .h(px(EMOJI_PX)),
            )
            .with_baseline(px(EMOJI_BASELINE_PX)),
        )
    }
}

/// Markdown → `TextView`：真正的行内排版 + 可选 `max_lines` 行裁。
/// 链接点击统一路由：`inline-pic:<id>` 转调卡片的灯箱回调，其余走 `open_url`。
fn render_text_view(
    id: impl Into<ElementId>,
    markdown: String,
    emoji_image: Arc<EmojiImageFn>,
    on_inline_pic: Arc<InlinePicFn>,
    max_lines: Option<usize>,
) -> AnyElement {
    // 全文（max_lines=None）即展开态：文字可选中；缩略态不可选，保证点击展开干脆。
    let mut view = TextView::markdown(id, markdown)
        .selectable(max_lines.is_none())
        .plugin(EmojiPlugin { emoji_image })
        .on_link_click(move |url, _, window, cx| {
            if let Some(pic_id) = url.strip_prefix("inline-pic:") {
                on_inline_pic(pic_id, window, cx);
            } else {
                cx.open_url(url);
            }
        });
    if let Some(n) = max_lines {
        view = view.max_lines(n);
    }
    view.text_sm().into_any_element()
}

/// 正文渲染输入：文本 + 查表 + 两个宿主回调。
///
/// 回调化是为了让本模块不认识"卡片"：表情图怎么取、内嵌图点了做什么，
/// 都由调用方（卡片模块）决定。`render_preview`（缩略：行裁、不可选）与
/// `render_full`（全文：不限行、可选）共用一份输入，差异只由 `max_lines` 表达。
pub struct TextSource<'a> {
    pub text: &'a str,
    pub emoji_map: &'a HashMap<String, String>,
    pub url_struct: Option<&'a UrlStruct>,
    pub inline_map: &'a HashMap<String, String>,
    /// 表情 id → 已加载图片（`None` = 加载中/失败，框架回退 alt 原文）。
    pub emoji_image: Arc<EmojiImageFn>,
    /// 内嵌图点击：宿主负责打开灯箱。
    pub on_inline_pic: Arc<InlinePicFn>,
}

/// 卡片缩略正文：换行压成空格（对标 Tauri 预览）→ 分词 → Markdown →
/// `TextView`（`max_lines` 行裁，无字符截断，不会只剩省略号）。
pub fn render_preview(id: impl Into<ElementId>, src: TextSource<'_>) -> AnyElement {
    let flat = src.text.replace("\r\n", " ").replace(['\r', '\n'], " ");
    let markdown = to_markdown(&tokenize(
        &flat,
        src.emoji_map,
        src.url_struct,
        src.inline_map,
    ));
    render_text_view(
        id,
        markdown,
        src.emoji_image,
        src.on_inline_pic,
        Some(PREVIEW_MAX_LINES),
    )
}

/// 全文（预览弹窗用，不限行）：`\n` 转硬换行（对标 Tauri `pre-wrap`）
/// → 分词 → Markdown → `TextView`。
pub fn render_full(id: impl Into<ElementId>, src: TextSource<'_>) -> AnyElement {
    let normalized = src
        .text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "  \n");
    let markdown = to_markdown(&tokenize(
        &normalized,
        src.emoji_map,
        src.url_struct,
        src.inline_map,
    ));
    render_text_view(id, markdown, src.emoji_image, src.on_inline_pic, None)
}

#[cfg(test)]
mod tests {
    // 精确导入：`use super::*` 会把 gpui 的 `test` 宏带进来，覆盖 `#[test]`。
    use std::collections::HashMap;

    use super::{Segment, to_markdown, tokenize};

    fn texts(segs: &[Segment]) -> Vec<&str> {
        segs.iter()
            .filter_map(|s| match s {
                Segment::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    fn plain(text: &str) -> Vec<Segment> {
        tokenize(text, &HashMap::new(), None, &HashMap::new())
    }

    #[test]
    fn plain_text_stays_one_segment() {
        let segs = plain("今天天气不错");
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0], Segment::Text("今天天气不错".into()));
    }

    #[test]
    fn mention_is_split_out() {
        let segs = plain("你好@张三 再见");
        assert!(segs.contains(&Segment::At {
            name: "张三".into()
        }));
        assert!(texts(&segs).contains(&"你好"));
        assert!(texts(&segs).contains(&" 再见"));
    }

    /// 邮箱里的 `@` 不是 @人：分词必须依赖邮箱预先扫描的结果。
    #[test]
    fn email_at_is_not_a_mention() {
        let segs = plain("联系 a@b.com 谢谢");
        assert!(
            !segs.iter().any(|s| matches!(s, Segment::At { .. })),
            "邮箱中的 @ 不应被识别为 @人：{segs:?}"
        );
    }

    #[test]
    fn topic_is_recognized() {
        let segs = plain("看 #今天也很棒# 吧");
        assert!(segs.contains(&Segment::Topic("#今天也很棒#".into())));
    }

    /// 命中的 URL 若在内嵌图表里，转成可点开的图片而不是外链。
    #[test]
    fn url_in_inline_map_becomes_picture() {
        let url = "https://wx1.sinaimg.cn/a.jpg";
        let inline_map = HashMap::from([(url.to_string(), "pic-1".to_string())]);
        let segs = tokenize(&format!("图 {url} 完"), &HashMap::new(), None, &inline_map);
        assert!(segs.contains(&Segment::InlinePic {
            pic_id: "pic-1".into()
        }));
    }

    /// 未登记的内嵌图仍是普通外链（不能让未知 URL 变成空白）。
    #[test]
    fn unknown_url_stays_link() {
        let url = "https://example.com/hello";
        let segs = plain(url);
        assert!(matches!(
            segs.as_slice(),
            [Segment::Link { url: got, .. }] if got == url
        ));
    }

    /// 已知表情转成 Emoji；未知的方括号文本原样保留。
    #[test]
    fn emoji_known_and_unknown() {
        let map = HashMap::from([("[doge]".to_string(), "img-doge".to_string())]);
        let known = tokenize("好[doge]", &map, None, &HashMap::new());
        assert!(known.contains(&Segment::Emoji {
            image_id: "img-doge".into(),
            text: "[doge]".into(),
        }));

        let unknown = tokenize("好[unknown]", &map, None, &HashMap::new());
        assert!(!unknown.iter().any(|s| matches!(s, Segment::Emoji { .. })));
        assert!(texts(&unknown).iter().any(|t| t.contains("[unknown]")));
    }

    /// Markdown 渲染：标点要转义（否则 `#` / `*` 会被当成语法），
    /// 表情走自定义图片语法交给插件认领。
    #[test]
    fn markdown_escapes_and_formats() {
        let md = to_markdown(&[
            Segment::Text("a*b".into()),
            Segment::Emoji {
                image_id: "img".into(),
                text: "[doge]".into(),
            },
        ]);
        assert!(md.starts_with(r"a\*b"), "标点必须转义：{md}");
        // alt 文本同样要转义，否则 `]` 会提前结束图片语法。
        assert!(
            md.contains(r"![\[doge\]](<emoji:img>)"),
            "表情语法不对：{md}"
        );
    }
}
