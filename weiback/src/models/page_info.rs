use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{DisplayFromStr, NoneAsEmptyString, PickFirst, serde_as};
use url::Url;

use super::common::VideoInfo;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct PageInfo {
    pub author_id: Option<i64>,
    pub card_info: Option<Value>,
    pub content1: Option<String>,
    pub content2: Option<String>,
    pub content3: Option<String>,
    pub content4: Option<String>,
    pub media_info: Option<VideoInfo>,
    pub object_id: Option<String>,
    pub object_type: Option<String>,
    pub oid: Option<i64>,
    pub page_desc: Option<String>,
    pub page_id: Option<String>,
    pub page_pic: Option<Url>,
    pub page_title: Option<String>,
    pub page_url: Option<String>,
    pub pic_info: Option<PagePicInfo>,
    pub short_url: Option<String>,
    pub source_type: Option<String>,
    pub r#type: Option<i64>,
    pub type_icon: Option<Url>,
    pub user: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct PagePicInfo {
    pub pic_big: PicInfoDetail,
}

/// pic_info struct for page_info only, which url maybe empty
#[serde_as]
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct PicInfoDetail {
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    pub height: i32,
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    pub width: i32,
    #[serde_as(as = "NoneAsEmptyString")]
    #[serde(default)]
    pub url: Option<Url>,
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json};

    use super::*;
    use crate::api::internal::page_info::PageInfoInternal;

    #[test]
    fn page_info_conversion() {
        // 手写小样本：字符串数字、空串转 None，以及嵌套 cards 字段合并（外层优先）。
        let input = json!({
            "author_id": "12345",
            "content2": "外层内容",
            "cards": [
                {
                    "content1": "卡片标题",
                    "content2": "卡片内容应被外层覆盖",
                    "page_title": "卡片页面",
                    "short_url": ""
                }
            ],
            "object_id": "obj-1",
            "oid": "67890",
            "page_pic": "https://wx1.sinaimg.cn/large/page.jpg",
            "page_url": "",
            "pic_info": {
                "pic_big": {
                    "width": "640",
                    "height": 480,
                    "url": "https://wx1.sinaimg.cn/large/pic.jpg"
                }
            },
            "source_type": "video",
            "type": "39",
            "type_icon": "",
            "unknown_field": "ignored"
        });

        let page_info: PageInfo = from_value::<PageInfoInternal>(input).unwrap().into();

        assert_eq!(page_info.author_id, Some(12345));
        assert_eq!(page_info.oid, Some(67890));
        assert_eq!(page_info.r#type, Some(39));
        assert_eq!(page_info.content1.as_deref(), Some("卡片标题"));
        assert_eq!(page_info.content2.as_deref(), Some("外层内容"));
        assert_eq!(page_info.page_title.as_deref(), Some("卡片页面"));
        assert_eq!(page_info.object_id.as_deref(), Some("obj-1"));
        assert_eq!(page_info.source_type.as_deref(), Some("video"));
        assert_eq!(page_info.page_url, None);
        assert_eq!(page_info.short_url, None);
        assert_eq!(page_info.type_icon, None);
        assert_eq!(
            page_info.page_pic.unwrap().as_str(),
            "https://wx1.sinaimg.cn/large/page.jpg"
        );

        let pic_big = page_info.pic_info.expect("pic_info should be kept").pic_big;
        assert_eq!(pic_big.width, 640);
        assert_eq!(pic_big.height, 480);
        assert_eq!(
            pic_big.url.unwrap().as_str(),
            "https://wx1.sinaimg.cn/large/pic.jpg"
        );
    }
}
