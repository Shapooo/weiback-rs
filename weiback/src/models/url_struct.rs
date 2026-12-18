use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::models::PicInfoItem;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UrlStruct(pub Vec<UrlStructItem>);

impl PartialEq for UrlStruct {
    fn eq(&self, other: &Self) -> bool {
        if self.0.len() != other.0.len() {
            return false;
        }

        for (l, r) in self.0.iter().zip(other.0.iter()) {
            if l != r {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct UrlStructItem {
    pub long_url: Option<String>,
    pub object_type: Option<String>,
    pub ori_url: String,
    pub page_id: Option<String>,
    pub short_url: String,
    pub url_title: String,
    pub url_type: UrlType,
    pub url_type_pic: Option<Url>,
    pub pic_ids: Option<String>,
    pub pic_infos: Option<PicInfoItem>,
    pub vip_gif: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum UrlType {
    Num(i32),
    Str(String),
}

impl Default for UrlType {
    fn default() -> Self {
        Self::Num(39)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json};

    use super::*;
    use crate::api::internal::url_struct::UrlStructInternal;
    use crate::models::PicInfoType;

    #[test]
    fn url_struct_conversion() {
        // 手写小样本：数组 pic_ids 取首个、空串转 None、URL 图片信息归一化与默认 url_type。
        let input = json!([
            {
                "long_url": "",
                "object_type": "web",
                "ori_url": "https://example.com/ori",
                "page_id": "page-1",
                "short_url": "https://t.cn/Ainline",
                "url_title": "示例标题",
                "url_type_pic": "",
                "pic_ids": ["id_first", "id_second"],
                "pic_infos": {
                    "id_first": {
                        "bmiddle": {
                            "height": "360",
                            "width": 480,
                            "url": "https://wx1.sinaimg.cn/wap360/id_first.gif"
                        },
                        "large": {
                            "height": 720,
                            "width": "960",
                            "url": "https://wx1.sinaimg.cn/large/id_first.gif"
                        },
                        "thumbnail": {
                            "height": 120,
                            "width": 160,
                            "url": "https://wx1.sinaimg.cn/thumbnail/id_first.gif"
                        },
                        "woriginal": {
                            "height": 1080,
                            "width": 1440,
                            "url": "https://wx1.sinaimg.cn/woriginal/id_first.gif"
                        }
                    }
                }
            },
            {
                "ori_url": "https://example.com/second",
                "short_url": "https://t.cn/Asecond",
                "url_title": "第二条",
                "url_type": 12
            }
        ]);

        let internal: UrlStructInternal = from_value(input).unwrap();
        let converted = UrlStruct::try_from(internal).unwrap();
        assert_eq!(converted.0.len(), 2);

        let first = &converted.0[0];
        assert_eq!(first.long_url, None);
        assert_eq!(first.object_type.as_deref(), Some("web"));
        assert_eq!(first.ori_url, "https://example.com/ori");
        assert_eq!(first.page_id.as_deref(), Some("page-1"));
        assert_eq!(first.short_url, "https://t.cn/Ainline");
        assert_eq!(first.url_title, "示例标题");
        assert_eq!(first.url_type, UrlType::Num(39));
        assert_eq!(first.url_type_pic, None);
        assert_eq!(first.pic_ids.as_deref(), Some("id_first"));
        assert_eq!(first.vip_gif, None);

        let pic = first.pic_infos.as_ref().expect("pic_infos should convert");
        assert_eq!(pic.pic_id, "id_first");
        assert_eq!(pic.r#type, PicInfoType::Gif);
        assert_eq!(pic.bmiddle.height, 360);
        assert_eq!(pic.bmiddle.width, 480);
        assert_eq!(
            pic.bmiddle.url.as_str(),
            "https://wx1.sinaimg.cn/wap360/id_first.gif"
        );
        assert_eq!(pic.large.height, 720);
        assert_eq!(pic.large.width, 960);
        assert_eq!(
            pic.large.url.as_str(),
            "https://wx1.sinaimg.cn/large/id_first.gif"
        );
        assert_eq!(
            pic.largest.url.as_str(),
            "https://wx1.sinaimg.cn/large/id_first.gif"
        );
        assert_eq!(
            pic.mw2000.url.as_str(),
            "https://wx1.sinaimg.cn/mw2000/id_first.gif"
        );
        assert_eq!(
            pic.original.url.as_str(),
            "https://wx1.sinaimg.cn/orj1080/id_first.gif"
        );
        assert_eq!(pic.thumbnail.height, 120);
        assert_eq!(pic.thumbnail.width, 160);
        assert_eq!(pic.photo_tag, 0);
        assert_eq!(pic.pic_status, 1);
        assert_eq!(pic.video, None);
        assert_eq!(pic.video_hd, None);
        assert_eq!(pic.video_object_id, None);

        let second = &converted.0[1];
        assert_eq!(second.url_type, UrlType::Num(12));
        assert_eq!(second.pic_ids, None);
        assert_eq!(second.pic_infos, None);
        assert_eq!(second.long_url, None);
        assert_eq!(second.url_type_pic, None);
    }
}
