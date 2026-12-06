//! 防腐层：把微博 API 的 DTO 转成 UI 自己的展示模型。
//!
//! **唯一允许 import `weiback::models::{Post, UrlStruct}` 的文件。**
//! 上游（微博接口/解析层）字段一变，只改这里；卡片渲染与富文本分词都不认识
//! `Post` 的形状——此前卡片直接读 `info.post.text` / `.url_struct` /
//! `.retweeted_status`，一次上游改名会波及整条渲染链。
//!
//! 转换在**建卡时一次性完成**（`CardData::from_info`），渲染期只读扁平字段，
//! 不再逐层穿透 `PostInfo → Post → retweeted_status → Post`。

use std::collections::HashMap;

use chrono::{DateTime, FixedOffset, Local};
use weiback::core::task::{AttachedImage, PostInfo};
use weiback::models::{Post, UrlStruct};

/// 一条链接的结构化信息（`url_struct` 的 UI 侧等价物）。
///
/// 只需要三个字段：短链（分词时用它匹配正文）、标题（展示文案）、
/// 长链（点击目标）。其余 `object_type` / `pic_infos` 等卡片用不上。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkInfo {
    pub short_url: String,
    pub title: String,
    pub long_url: Option<String>,
}

/// 卡片渲染所需的全部数据（主帖与被转帖同构）。
#[derive(Debug, Clone)]
pub struct CardData {
    pub id: i64,
    /// 原文 id 串（空串 = 无法拼出原文链接，隐藏「原文」按钮）。
    pub idstr: String,
    /// 作者 uid；`None` = 作者信息缺失（头像点击不可用）。
    pub author_id: Option<i64>,
    /// 作者显示名（缺失时回退「未知用户」）。
    pub author: String,
    /// 本地时区的 `YYYY-MM-DD HH:MM`。
    pub time_text: String,
    pub text: String,
    pub links: Vec<LinkInfo>,
    pub avatar_id: Option<String>,
    pub emoji_map: HashMap<String, String>,
    pub inline_map: HashMap<String, String>,
    /// 独立附图（不含正文内嵌图）。
    pub images: Vec<AttachedImage>,
    pub retweeted: Option<Box<CardData>>,
}

impl CardData {
    /// 从后端查询结果构造。被转帖递归转换（微博通常只有一层，但不做假设）。
    pub fn from_info(info: &PostInfo) -> Self {
        Self {
            avatar_id: info.avatar_id.clone(),
            emoji_map: info.emoji_map.clone(),
            inline_map: info.inline_map.clone(),
            images: info.standalone_pics.clone(),
            ..from_post(&info.post)
        }
    }

    /// 是否转发帖（删除确认文案据此区分后果）。
    pub fn is_retweet(&self) -> bool {
        self.retweeted.is_some()
    }
}

fn from_post(post: &Post) -> CardData {
    let author = post.user.as_ref();
    CardData {
        id: post.id,
        idstr: post.idstr.clone(),
        author_id: author.map(|u| u.id),
        author: display_name(author.map(|u| u.screen_name.as_str())),
        time_text: short_time(post.created_at),
        text: post.text.clone(),
        links: links_of(post.url_struct.as_ref()),
        avatar_id: None,
        emoji_map: HashMap::new(),
        inline_map: HashMap::new(),
        images: Vec::new(),
        retweeted: post
            .retweeted_status
            .as_ref()
            .map(|rt| Box::new(from_post(rt))),
    }
}

fn links_of(url_struct: Option<&UrlStruct>) -> Vec<LinkInfo> {
    url_struct
        .map(|u| {
            u.0.iter()
                .map(|item| LinkInfo {
                    short_url: item.short_url.clone(),
                    title: item.url_title.clone(),
                    long_url: item.long_url.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 用户名展示（无用户时回退）。
pub fn display_name(screen_name: Option<&str>) -> String {
    screen_name
        .map(|s| s.to_string())
        .unwrap_or_else(|| "未知用户".to_string())
}

/// 短时间展示：本地时区 `YYYY-MM-DD HH:MM`（对标 Tauri 版 `toLocaleString`）。
///
/// 只收时间戳而不是整条 `Post`：展示逻辑不该依赖 DTO 的全部字段。
pub fn short_time(created_at: DateTime<FixedOffset>) -> String {
    created_at
        .with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn post_json(extra: &str) -> String {
        format!(
            r#"{{"id":7,"idstr":"7","mblogid":"Abc","text":"正文",
                "created_at":"2026-12-06T10:00:00+08:00",
                "attitudes_status":0,"deleted":false,"favorited":false{extra}}}"#
        )
    }

    fn info_of(json: &str) -> PostInfo {
        PostInfo {
            post: serde_json::from_str(json).expect("Post 可从最小 JSON 反序列化"),
            avatar_id: Some("avatar-1".into()),
            emoji_map: HashMap::from([("[doge]".to_string(), "img".to_string())]),
            standalone_pics: vec![AttachedImage::Normal { id: "pic-1".into() }],
            inline_map: HashMap::new(),
        }
    }

    /// 主帖字段一次性摊平：id / 文案 / 头像 / 表情表 / 附图。
    #[test]
    fn from_info_flattens_main_post() {
        let info = info_of(&post_json(""));
        let data = CardData::from_info(&info);
        assert_eq!(data.id, 7);
        assert_eq!(data.idstr, "7");
        assert_eq!(data.text, "正文");
        assert_eq!(data.author, "未知用户", "缺作者时回退");
        assert_eq!(data.author_id, None);
        assert_eq!(data.avatar_id.as_deref(), Some("avatar-1"));
        assert_eq!(data.images.len(), 1);
        assert_eq!(
            data.emoji_map.get("[doge]").map(String::as_str),
            Some("img")
        );
        assert!(!data.is_retweet());
        assert!(data.links.is_empty());
    }

    /// 被转帖递归转换，且内层不携带附件（附件只挂在主帖的 `PostInfo` 上）。
    #[test]
    fn retweeted_is_converted_recursively() {
        let inner = post_json("").replace("\"id\":7", "\"id\":8");
        let json = post_json(&format!(r#","retweeted_status":{inner}"#));
        let data = CardData::from_info(&info_of(&json));
        let rt = data.retweeted.as_ref().expect("应识别出转发");
        assert_eq!(rt.id, 8);
        assert!(rt.retweeted.is_none());
        assert!(rt.avatar_id.is_none());
        assert!(data.is_retweet());
    }

    /// 同一时刻的不同时区表示，展示文本必须一致（恒转本地时区）。
    #[test]
    fn short_time_normalizes_offsets() {
        let cst = FixedOffset::east_opt(8 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 6, 9, 5, 0)
            .unwrap();
        let utc = cst.with_timezone(&FixedOffset::east_opt(0).unwrap());
        let shown = short_time(cst);
        assert_eq!(shown, short_time(utc));
        assert_eq!(shown.len(), "2026-12-06 09:05".len());
    }

    #[test]
    fn display_name_falls_back() {
        assert_eq!(display_name(Some("张三")), "张三");
        assert_eq!(display_name(None), "未知用户");
    }
}
