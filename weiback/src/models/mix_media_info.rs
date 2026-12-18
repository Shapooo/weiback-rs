//! This module defines the data structures for representing mixed media information
//! within Weibo posts.
//!
//! It includes `MixMediaInfo` to hold a collection of `MixMediaInfoItem`s, which
//! can be either a picture or a video, each with its associated ID and data.
use serde::{Deserialize, Serialize};

use super::HugeInfo;
use super::PicInfoItem;

/// Represents mixed media information associated with a Weibo post.
///
/// This structure typically contains a list of items, where each item can be
/// either a picture or a video.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct MixMediaInfo {
    /// A vector of mixed media items.
    pub items: Vec<MixMediaInfoItem>,
}

/// An enum representing a single item within mixed media information.
///
/// It can be either a picture (`Pic`) or a video (`Video`), each identified by an ID
/// and containing specific data (`PicInfoItem` for pictures, `HugeInfo` for videos).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type")]
pub enum MixMediaInfoItem {
    /// A picture item in the mixed media.
    #[serde(rename = "pic")]
    Pic { id: String, data: Box<PicInfoItem> },
    /// A video item in the mixed media.
    #[serde(rename = "video")]
    Video { id: String, data: Box<HugeInfo> },
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json};

    use super::*;
    use crate::models::PicInfoType;

    fn detail(prefix: &str, name: &str, height: i32, width: i32) -> serde_json::Value {
        json!({
            "height": height,
            "width": width,
            "url": format!("https://wx1.sinaimg.cn/{prefix}/{name}.jpg"),
        })
    }

    #[test]
    fn mix_media_info_conversion() {
        // 手写小样本：混合媒体中的图片项与视频项分别反序列化为对应枚变体。
        let input = json!({
            "items": [
                {
                    "type": "pic",
                    "id": "pic-1",
                    "data": {
                        "bmiddle": detail("bmiddle", "pic-1", 360, 480),
                        "large": detail("large", "pic-1", 720, 960),
                        "largest": detail("large", "pic-1", 1080, 1440),
                        "mw2000": detail("mw2000", "pic-1", 2160, 2880),
                        "original": detail("original", "pic-1", 2160, 2880),
                        "thumbnail": detail("thumbnail", "pic-1", 120, 160),
                        "fid": "fid-1",
                        "pic_id": "pic-1",
                        "type": "gif",
                        "video": "",
                        "video_hd": ""
                    }
                },
                {
                    "type": "video",
                    "id": "video-1",
                    "data": {
                        "author_id": "123",
                        "content1": "视频标题",
                        "media_info": {
                            "password": "ignored",
                            "duration": 42,
                            "format": "mp4",
                            "h5_url": "https://weibo.com/tv/show/123",
                            "h265_mp4_hd": ""
                        },
                        "object_id": "obj-1",
                        "object_type": "video",
                        "oid": "1001",
                        "page_id": "page-1",
                        "page_pic": "https://wx1.sinaimg.cn/large/cover.jpg",
                        "page_title": "视频页",
                        "page_url": "https://video.weibo.com/show?fid=abc",
                        "pic_info": {
                            "pic_big": detail("large", "big", 360, 640),
                            "pic_middle": detail("bmiddle", "mid", 180, 320),
                            "pic_small": detail("thumbnail", "small", 90, 160)
                        },
                        "short_url": "https://t.cn/Avideox",
                        "type": "video",
                        "type_icon": "https://example.com/icon.png",
                        "warn": ""
                    }
                }
            ]
        });

        let mmi: MixMediaInfo = from_value(input).unwrap();
        assert_eq!(mmi.items.len(), 2);

        match &mmi.items[0] {
            MixMediaInfoItem::Pic { id, data } => {
                assert_eq!(id, "pic-1");
                assert_eq!(data.pic_id, "pic-1");
                assert_eq!(data.r#type, PicInfoType::Gif);
                assert_eq!(data.fid.as_deref(), Some("fid-1"));
                assert_eq!(data.video, None);
                assert_eq!(data.video_hd, None);
                assert_eq!(
                    data.thumbnail.url.as_str(),
                    "https://wx1.sinaimg.cn/thumbnail/pic-1.jpg"
                );
                assert_eq!(data.thumbnail.height, 120);
                assert_eq!(data.thumbnail.width, 160);
            }
            other => panic!("expected pic item, got {other:?}"),
        }

        match &mmi.items[1] {
            MixMediaInfoItem::Video { id, data } => {
                assert_eq!(id, "video-1");
                assert_eq!(data.author_id, "123");
                assert_eq!(data.content1, "视频标题");
                assert_eq!(data.content2, "");
                assert_eq!(data.object_id, "obj-1");
                assert_eq!(data.page_id, "page-1");
                assert_eq!(data.page_title, "视频页");
                assert_eq!(data.page_pic, "https://wx1.sinaimg.cn/large/cover.jpg");
                assert_eq!(
                    data.page_url.as_str(),
                    "https://video.weibo.com/show?fid=abc"
                );
                assert_eq!(data.short_url.as_str(), "https://t.cn/Avideox");
                assert_eq!(data.r#type, "video");
                assert_eq!(data.type_icon, "https://example.com/icon.png");
                assert_eq!(data.warn, "");
                assert_eq!(data.media_info.duration, Some(42));
                assert_eq!(data.media_info.format.as_deref(), Some("mp4"));
                assert_eq!(
                    data.media_info.h5_url.as_ref().map(|url| url.as_str()),
                    Some("https://weibo.com/tv/show/123")
                );
                assert_eq!(data.media_info.h265_mp4_hd, None);
                assert_eq!(data.pic_info.pic_big.height, 360);
                assert_eq!(data.pic_info.pic_big.width, 640);
                assert_eq!(data.pic_info.pic_middle.height, 180);
                assert_eq!(data.pic_info.pic_small.width, 160);
                assert_eq!(
                    data.pic_info.pic_small.url.as_str(),
                    "https://wx1.sinaimg.cn/thumbnail/small.jpg"
                );
            }
            other => panic!("expected video item, got {other:?}"),
        }
    }
}
