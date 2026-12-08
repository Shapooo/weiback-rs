//! This module handles the post-processing phase of a task.
//!
//! It is responsible for:
//! 1.  Extracting media metadata (images, videos, emojis, avatars) from posts.
//! 2.  Downloading media files to local storage using a [`MediaDownloader`].
//! 3.  Enriching post data (e.g., mapping emojis to local IDs).
//! 4.  Saving processed posts into the [`Storage`].

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use futures::stream::{self, StreamExt, TryStreamExt};
use tracing::{debug, info};
use url::Url;

use super::task::TaskContext;
use crate::api::ApiClient;
use crate::core::task::PostInfo;
use crate::emoji_map::EmojiMap;
use crate::error::Result;
use crate::media_downloader::MediaDownloader;
use crate::media_failure::MediaSpec;
use crate::models::{
    MixMediaInfoItem, PicInfoItem, PicInfoType, Picture, PictureDefinition, PictureMeta, Post,
    VideoMeta,
};
use crate::storage::Storage;
use crate::utils::{
    extract_all_pic_metas, extract_emojis_from_text, extract_inline_pic_ids,
    extract_standalone_images, extract_standalone_pic_ids, livephoto_video_url, pic_url_to_id,
};

/// A processor that handles media downloading and post data enrichment.
///
/// `PostProcesser` implements the logic for extracting and downloading all media
/// associated with a set of posts, ensuring they are stored locally before the
/// posts themselves are saved to the database.
#[derive(Debug, Clone)]
pub struct PostProcesser<A: ApiClient, S: Storage, D: MediaDownloader> {
    storage: S,
    downloader: D,
    emoji_map: EmojiMap<A>,
}

impl<A: ApiClient, S: Storage, D: MediaDownloader> PostProcesser<A, S, D> {
    /// Creates a new `PostProcesser` instance.
    pub fn new(storage: S, downloader: D, emoji_map: EmojiMap<A>) -> Result<Self> {
        info!("Initializing PostProcesser...");
        info!("PostProcesser initialized successfully.");
        Ok(Self {
            storage,
            downloader,
            emoji_map,
        })
    }

    /// Checks if any image **or livephoto video** associated with a post is missing locally.
    ///
    /// 视频必须一起查：调用方（`TaskHandler`）据此决定要不要重新抓这条帖子。
    /// 只看图片的话，视频下载失败/文件被删永远不会被补全任务发现 ——
    /// 表现就是“帖子在库里、封面也有，但点开播不了”。
    pub async fn is_any_image_missing(&self, ctx: Arc<TaskContext>, post: &Post) -> Result<bool> {
        let mut all_ids = extract_standalone_pic_ids(post);
        all_ids.extend(extract_inline_pic_ids(post));

        for id in all_ids {
            let infos = self.storage.get_pictures_by_id(&id).await?;
            if infos.is_empty() {
                return Ok(true);
            }
            // Check if at least one version of this picture is saved on disk
            let mut found = false;
            for info in infos {
                if self
                    .storage
                    .picture_saved(&ctx.storage_paths(), info.meta.url())
                    .await?
                {
                    found = true;
                    break;
                }
            }
            if !found {
                return Ok(true);
            }
        }

        for url in livephoto_video_urls_of(post) {
            if !self.storage.video_saved(&ctx.storage_paths(), &url).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Enriches a raw `Post` with additional information for UI display.
    ///
    /// This includes mapping avatars, emojis, and pictures to their local identifiers.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `post` - The post to enrich.
    pub async fn build_post_info(&self, post: Post) -> Result<PostInfo> {
        let avatar_id = if let Some(user) = &post.user {
            self.storage
                .get_avatar_info(user.id)
                .await?
                .map(|info| pic_url_to_id(info.meta.url()))
                .transpose()?
        } else {
            None
        };

        let standalone_pics = extract_standalone_images(&post);

        let mut inline_map = HashMap::new();
        if let Some(url_struct) = &post.url_struct {
            for item in url_struct.0.iter() {
                if let Some(pic_info) = item.pic_infos.as_ref() {
                    inline_map.insert(item.short_url.clone(), pic_info.pic_id.clone());
                }
            }
        }

        let mut emoji_map = HashMap::new();
        if let Ok(all_emoji_map) = self.emoji_map.get_or_try_init().await {
            for emoji_text in extract_emojis_from_text(&post.text) {
                if let Some(url) = all_emoji_map.get(emoji_text)
                    && let Ok(id) = pic_url_to_id(url)
                {
                    emoji_map.insert(emoji_text.to_owned(), id);
                }
            }
            if let Some(retweeted) = &post.retweeted_status {
                for emoji_text in extract_emojis_from_text(&retweeted.text) {
                    if let Some(url) = all_emoji_map.get(emoji_text)
                        && let Ok(id) = pic_url_to_id(url)
                    {
                        emoji_map.insert(emoji_text.to_owned(), id);
                    }
                }
            }
        }

        Ok(PostInfo {
            post,
            avatar_id,
            emoji_map,
            standalone_pics,
            inline_map,
        })
    }

    /// Processes a batch of posts, downloading media and saving them to storage.
    ///
    /// This is the main entry point for persisting posts fetched from the API.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `posts` - The list of posts to process.
    #[tracing::instrument(skip(self, ctx, posts), fields(task_id = ctx.task_id, batch_size = posts.len()))]
    pub async fn process(&self, ctx: Arc<TaskContext>, posts: Vec<Post>) -> Result<()> {
        let pic_quality = ctx.config.picture_definition;
        debug!("Picture definition set to: {pic_quality:?}");

        let emoji_map = self.emoji_map.get_or_try_init().await.ok();

        self.handle_picture(ctx.clone(), &posts, pic_quality, emoji_map)
            .await?;
        self.handle_livephoto_video(ctx.clone(), &posts).await?;

        info!("Finished downloading pictures. Processing posts...");
        stream::iter(posts)
            .map(Ok)
            .try_for_each_concurrent(2, |post| async move {
                if self.need_insert(&post).await? {
                    self.storage.save_post(&post).await
                } else {
                    Ok(())
                }
            })
            .await?;

        info!("Finished processing posts for task {:?}.", ctx.task_id);
        Ok(())
    }

    /// Determines if a post needs to be inserted or updated in storage.
    async fn need_insert(&self, post: &Post) -> Result<bool> {
        Ok(is_valid_post(post) || self.storage.get_post(post.id).await?.is_none())
    }

    /// Identifies and downloads all unique pictures found in a batch of posts.
    async fn handle_picture(
        &self,
        ctx: Arc<TaskContext>,
        posts: &[Post],
        pic_quality: PictureDefinition,
        emoji_map: Option<&HashMap<String, Url>>,
    ) -> Result<()> {
        let pic_metas = extract_all_pic_metas(posts, pic_quality, emoji_map);
        info!("Found {} unique pictures to download.", pic_metas.len());

        stream::iter(pic_metas)
            .map(Ok)
            .try_for_each_concurrent(10, |meta| {
                let ctx_clone = ctx.clone();
                async move { self.download_pic_to_local(ctx_clone, meta).await }
            })
            .await?;
        Ok(())
    }

    /// Downloads a single picture and saves it to local storage.
    #[tracing::instrument(skip(self, ctx, pic_meta), fields(url = %pic_meta.url()))]
    async fn download_pic_to_local(
        &self,
        ctx: Arc<TaskContext>,
        pic_meta: PictureMeta,
    ) -> Result<()> {
        let url = pic_meta.url().to_owned();
        if self
            .storage
            .picture_saved(&ctx.storage_paths(), &url)
            .await?
        {
            debug!("Picture {url} already exists in local storage, skipping download.");
            return Ok(());
        }
        debug!("Downloading picture {url} to local storage.");
        // 下载意图随任务走：worker 失败时据此写入失败清单，重试时据此重建保存流程。
        let spec = MediaSpec::from_picture(&pic_meta);
        let storage = self.storage.clone();
        let callback = Box::new(
            move |ctx: Arc<TaskContext>,
                  blob: Bytes|
                  -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
                Box::pin(async move {
                    let pic = Picture {
                        meta: pic_meta,
                        blob,
                    };
                    storage.save_picture(&ctx.storage_paths(), &pic).await?;
                    Ok(())
                })
            },
        );

        self.downloader.download_media(ctx, spec, callback).await?;
        Ok(())
    }

    /// Identifies and downloads all unique LivePhoto videos found in a batch of posts.
    async fn handle_livephoto_video(&self, ctx: Arc<TaskContext>, posts: &[Post]) -> Result<()> {
        let video_metas = extract_livephoto_video_metas(posts);
        info!(
            "Found {} unique livephoto videos to download.",
            video_metas.len()
        );

        stream::iter(video_metas)
            .map(Ok)
            .try_for_each_concurrent(10, |meta| {
                let ctx_clone = ctx.clone();
                async move { self.download_video_to_local(ctx_clone, meta).await }
            })
            .await?;
        Ok(())
    }

    /// Downloads a single video and saves it to local storage.
    async fn download_video_to_local(
        &self,
        ctx: Arc<TaskContext>,
        video_meta: VideoMeta,
    ) -> Result<()> {
        let url = video_meta.url().to_owned();
        if self.storage.video_saved(&ctx.storage_paths(), &url).await? {
            debug!("Video {url} already exists in local storage, skipping download.");
            return Ok(());
        }
        debug!("Downloading video {url} to local storage.");
        let spec = MediaSpec::Video(video_meta.clone());
        let storage = self.storage.clone();
        let callback = Box::new(
            move |ctx: Arc<TaskContext>,
                  blob: Bytes|
                  -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
                Box::pin(async move {
                    let video = crate::models::Video {
                        meta: video_meta,
                        blob,
                    };
                    storage.save_video(&ctx.storage_paths(), &video).await?;
                    Ok(())
                })
            },
        );

        self.downloader.download_media(ctx, spec, callback).await?;
        Ok(())
    }
}

fn is_valid_post(post: &Post) -> bool {
    post.user.is_some()
        && (post
            .retweeted_status
            .as_ref()
            .map(|r| r.user.is_some())
            .unwrap_or(true))
}

/// 一条帖子里所有图片信息（`pic_infos` + `mix_media_info` 的图片项）。
///
/// 只扫 `pic_infos` 会漏掉混合媒体帖里的 livephoto —— 那些图片在
/// `mix_media_info.items[].data` 里，展示侧（`extract_standalone_images`）早就认了，
/// 下载侧却一直没认，于是这些视频从来没落过盘。
fn pic_infos_of(post: &Post) -> impl Iterator<Item = &PicInfoItem> {
    let standalone = post.pic_infos.iter().flat_map(|m| m.values());
    let mixed = post
        .mix_media_info
        .iter()
        .flat_map(|m| m.items.iter())
        .filter_map(|item| match item {
            MixMediaInfoItem::Pic { data, .. } => Some(data.as_ref()),
            MixMediaInfoItem::Video { .. } => None,
        });
    standalone.chain(mixed)
}

/// 一条帖子（含其转发原帖）里所有 livephoto 视频 URL，已去重。
fn livephoto_video_urls_of(post: &Post) -> Vec<Url> {
    let mut seen = HashSet::new();
    post_and_retweeted(post)
        .flat_map(pic_infos_of)
        .filter(|info| matches!(info.r#type, PicInfoType::Livephoto))
        .filter_map(livephoto_video_url)
        .filter(|url| seen.insert((*url).clone()))
        .cloned()
        .collect()
}

fn extract_livephoto_video_metas(posts: &[Post]) -> Vec<VideoMeta> {
    let mut metas = Vec::new();
    let mut seen_urls = HashSet::new();

    for post in posts {
        for post in post_and_retweeted(post) {
            for url in pic_infos_of(post)
                .filter(|info| matches!(info.r#type, PicInfoType::Livephoto))
                .filter_map(livephoto_video_url)
            {
                if seen_urls.insert(url.clone()) {
                    metas.push(VideoMeta {
                        url: url.clone(),
                        post_id: post.id,
                    });
                }
            }
        }
    }
    metas
}

fn post_and_retweeted(post: &Post) -> impl Iterator<Item = &Post> {
    std::iter::once(post).chain(post.retweeted_status.as_deref())
}

#[cfg(test)]
mod local_tests {
    use super::*;

    /// 用 JSON 造 `PicInfoItem`：字段多且嵌套，手写结构体太啰嗦。
    fn pic_info(kind: &str, video: Option<&str>, video_hd: Option<&str>) -> PicInfoItem {
        let detail = |name: &str| {
            serde_json::json!({
                "url": format!("https://wx.example.com/{name}.jpg"),
                "width": 720,
                "height": 1280,
            })
        };
        let value = serde_json::json!({
            "bmiddle": detail("bmiddle"),
            "large": detail("large"),
            "largest": detail("largest"),
            "mw2000": detail("mw2000"),
            "original": detail("original"),
            "thumbnail": detail("thumbnail"),
            "pic_id": "pid",
            "type": kind,
            "video": video,
            "video_hd": video_hd,
        });
        serde_json::from_value(value).expect("fixture 应能反序列化")
    }

    fn post(id: i64) -> Post {
        Post {
            id,
            idstr: id.to_string(),
            ..Default::default()
        }
    }

    fn count(metas: &[VideoMeta]) -> usize {
        metas.len()
    }

    #[test]
    fn picks_video_hd_when_video_is_absent() {
        // 只给了 video_hd 时也必须下（展示侧一直用 `video.or(video_hd)`，
        // 下载侧曾经只看 `video`，于是这类帖子永远没有视频文件）。
        let mut p = post(1);
        p.pic_infos = Some(HashMap::from([(
            "pid".to_string(),
            pic_info("livephoto", None, Some("https://wx.example.com/hd.mov")),
        )]));

        let metas = extract_livephoto_video_metas(&[p]);
        assert_eq!(count(&metas), 1);
        assert_eq!(metas[0].url.as_str(), "https://wx.example.com/hd.mov");
        assert_eq!(metas[0].post_id, 1);
    }

    #[test]
    fn prefers_video_over_video_hd() {
        let mut p = post(2);
        p.pic_infos = Some(HashMap::from([(
            "pid".to_string(),
            pic_info(
                "livephoto",
                Some("https://wx.example.com/sd.mov"),
                Some("https://wx.example.com/hd.mov"),
            ),
        )]));

        let metas = extract_livephoto_video_metas(&[p]);
        assert_eq!(count(&metas), 1);
        assert_eq!(metas[0].url.as_str(), "https://wx.example.com/sd.mov");
    }

    #[test]
    fn picks_livephoto_from_mix_media() {
        // 混合媒体帖的图片在 mix_media_info 里，旧实现完全没扫到。
        let mut p = post(3);
        p.mix_media_info = Some(crate::models::MixMediaInfo {
            items: vec![MixMediaInfoItem::Pic {
                id: "mixed".to_string(),
                data: Box::new(pic_info(
                    "livephoto",
                    Some("https://wx.example.com/mix.mov"),
                    None,
                )),
            }],
        });

        let metas = extract_livephoto_video_metas(&[p]);
        assert_eq!(count(&metas), 1);
        assert_eq!(metas[0].url.as_str(), "https://wx.example.com/mix.mov");
    }

    #[test]
    fn ignores_plain_pics_and_dedupes() {
        let mut p = post(4);
        p.pic_infos = Some(HashMap::from([
            ("a".to_string(), pic_info("pic", None, None)),
            (
                "b".to_string(),
                pic_info("livephoto", Some("https://wx.example.com/same.mov"), None),
            ),
            (
                "c".to_string(),
                // 同一条视频被两个 pic 引用（微博会复用），只应下载一次
                pic_info("livephoto", Some("https://wx.example.com/same.mov"), None),
            ),
        ]));

        let metas = extract_livephoto_video_metas(&[p]);
        assert_eq!(count(&metas), 1);
    }

    #[test]
    fn retweeted_livephoto_is_included() {
        let mut inner = post(6);
        inner.pic_infos = Some(HashMap::from([(
            "pid".to_string(),
            pic_info("livephoto", Some("https://wx.example.com/rt.mov"), None),
        )]));
        let mut outer = post(5);
        outer.retweeted_status = Some(Box::new(inner));

        let metas = extract_livephoto_video_metas(&[outer]);
        assert_eq!(count(&metas), 1);
        // post_id 记录的是真正持有媒体的那条（原帖）
        assert_eq!(metas[0].post_id, 6);
    }
}
