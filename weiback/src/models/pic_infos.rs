use serde::{Deserialize, Serialize};
use serde_with::{NoneAsEmptyString, serde_as};
use url::Url;

use super::{PicInfoDetail, PictureDefinition};

#[serde_as]
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct PicInfoItem {
    pub bmiddle: PicInfoDetail,
    pub large: PicInfoDetail,
    pub fid: Option<String>,
    pub focus_point: Option<FocusPoint>,
    pub largest: PicInfoDetail,
    pub mw2000: PicInfoDetail,
    pub original: PicInfoDetail,
    #[serde_as(as = "NoneAsEmptyString")]
    #[serde(default)]
    pub object_id: Option<String>,
    #[serde(default)]
    pub photo_tag: i32,
    pub pic_id: String,
    #[serde(default)]
    pub pic_status: i32,
    pub r#type: PicInfoType,
    pub thumbnail: PicInfoDetail,
    #[serde_as(as = "NoneAsEmptyString")]
    #[serde(default)]
    pub video: Option<Url>,
    pub video_object_id: Option<String>,
    #[serde_as(as = "NoneAsEmptyString")]
    #[serde(default)]
    pub video_hd: Option<Url>,
}

impl PicInfoItem {
    pub fn get_pic_url(&self, definition: PictureDefinition) -> Url {
        match definition {
            PictureDefinition::Thumbnail => self.thumbnail.url.clone(),
            PictureDefinition::Bmiddle => self.bmiddle.url.clone(),
            PictureDefinition::Large => self.large.url.clone(),
            PictureDefinition::Original => self.original.url.clone(),
            PictureDefinition::Mw2000 => self.mw2000.url.clone(),
            PictureDefinition::Largest => self.largest.url.clone(),
            PictureDefinition::RealOriginal => {
                let url_str = self.largest.url.as_str();
                let ori_url = url_str.replace("/large/", "/original/");
                Url::parse(&ori_url).expect("must be valid url")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct FocusPoint {
    pub height: f32,
    pub left: f32,
    pub top: f32,
    pub width: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub enum PicInfoType {
    #[serde(rename = "pic")]
    Pic,
    #[serde(rename = "gif")]
    Gif,
    #[serde(rename = "livephoto")]
    Livephoto,
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json};

    use super::*;
    use crate::models::PictureDefinition;

    #[test]
    fn pic_info_item_conversion() {
        // 手写小样本：字符串宽高、空串可选字段、默认 photo_tag/pic_status 与 livephoto 类型。
        let input = json!({
            "bmiddle": {
                "height": "360",
                "width": "480",
                "url": "https://wx1.sinaimg.cn/bmiddle/pid1.jpg"
            },
            "large": {
                "height": 720,
                "width": "960",
                "url": "https://wx1.sinaimg.cn/large/pid1.jpg"
            },
            "largest": {
                "height": 1080,
                "width": 1440,
                "url": "https://wx1.sinaimg.cn/large/pid1.jpg"
            },
            "mw2000": {
                "height": 2160,
                "width": 2880,
                "url": "https://wx1.sinaimg.cn/mw2000/pid1.jpg"
            },
            "original": {
                "height": 2160,
                "width": 2880,
                "url": "https://wx1.sinaimg.cn/original/pid1.jpg"
            },
            "thumbnail": {
                "height": 120,
                "width": 160,
                "url": "https://wx1.sinaimg.cn/thumbnail/pid1.jpg"
            },
            "focus_point": {
                "height": 1.0,
                "left": 0.5,
                "top": 0.25,
                "width": 2.0
            },
            "object_id": "",
            "pic_id": "pid1",
            "type": "livephoto",
            "video": "https://f.video.weibocdn.com/video.mp4",
            "video_hd": "",
            "video_object_id": "video-obj-1"
        });

        let pic: PicInfoItem = from_value(input).unwrap();

        assert_eq!(pic.pic_id, "pid1");
        assert_eq!(pic.r#type, PicInfoType::Livephoto);
        assert_eq!(pic.bmiddle.height, 360);
        assert_eq!(pic.bmiddle.width, 480);
        assert_eq!(
            pic.bmiddle.url.as_str(),
            "https://wx1.sinaimg.cn/bmiddle/pid1.jpg"
        );
        assert_eq!(pic.large.height, 720);
        assert_eq!(pic.large.width, 960);
        assert_eq!(
            pic.large.url.as_str(),
            "https://wx1.sinaimg.cn/large/pid1.jpg"
        );
        assert_eq!(
            pic.largest.url.as_str(),
            "https://wx1.sinaimg.cn/large/pid1.jpg"
        );
        assert_eq!(
            pic.mw2000.url.as_str(),
            "https://wx1.sinaimg.cn/mw2000/pid1.jpg"
        );
        assert_eq!(
            pic.original.url.as_str(),
            "https://wx1.sinaimg.cn/original/pid1.jpg"
        );
        assert_eq!(pic.thumbnail.height, 120);
        assert_eq!(pic.thumbnail.width, 160);
        assert_eq!(
            pic.focus_point,
            Some(FocusPoint {
                height: 1.0,
                left: 0.5,
                top: 0.25,
                width: 2.0,
            })
        );
        assert_eq!(pic.fid, None);
        assert_eq!(pic.object_id, None);
        assert_eq!(pic.photo_tag, 0);
        assert_eq!(pic.pic_status, 0);
        assert_eq!(
            pic.video.as_ref().map(|url| url.as_str()),
            Some("https://f.video.weibocdn.com/video.mp4")
        );
        assert_eq!(pic.video_hd, None);
        assert_eq!(pic.video_object_id.as_deref(), Some("video-obj-1"));

        assert_eq!(
            pic.get_pic_url(PictureDefinition::Large).as_str(),
            "https://wx1.sinaimg.cn/large/pid1.jpg"
        );
        assert_eq!(
            pic.get_pic_url(PictureDefinition::RealOriginal).as_str(),
            "https://wx1.sinaimg.cn/original/pid1.jpg"
        );
    }
}
