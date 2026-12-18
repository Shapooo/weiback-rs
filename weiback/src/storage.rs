//! This module defines the storage layer for the application.
//! It provides a unified interface (`Storage` trait) for interacting with
//! both the database (for metadata) and the file system (for media files).
//! The primary implementation is `StorageImpl`, which coordinates between
//! the SQLite database and file-system-based media storage.

pub mod database;
pub(crate) mod internal;
pub(crate) mod picture_storage;
pub mod video_storage;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{
    Stream, TryFutureExt,
    stream::{self, StreamExt},
};
use itertools::Itertools;
use picture_storage::FileSystemPictureStorage;
use sqlx::SqlitePool;
use tracing::{debug, error, info, warn};
use url::Url;

use crate::core::task::{PaginatedPosts, PostQuery};
use crate::models::{Picture, PictureMeta, Post, User, Video};
use crate::utils::pic_url_to_db_key;
use crate::{
    error::{Error, Result},
    storage::video_storage::FileSystemVideoStorage,
};
use internal::picture;
use internal::post::{self, PostInternal};
use internal::user;

/// Represents metadata and the associated file system path for a picture.
#[derive(Debug, Clone)]
pub struct PictureInfo {
    /// Metadata about the picture.
    pub meta: PictureMeta,
    /// The relative path to the picture file on the file system.
    pub path: PathBuf,
}

/// The file-system roots that media operations write to.
///
/// The storage layer needs exactly two paths — where pictures and where videos
/// live. It does not need the task system, the task id, or the whole configuration;
/// those live in `task_handler`. Handing over a narrow `StoragePaths` keeps
/// `storage` from depending on `core::task` at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoragePaths {
    /// Root directory for picture files.
    pub pictures: PathBuf,
    /// Root directory for video files.
    pub videos: PathBuf,
}

/// A trait defining the operations for storing and retrieving application data.
///
/// This trait abstracts over the underlying storage mechanisms, providing
/// methods for managing users, posts, and media (pictures and videos).
#[async_trait]
pub trait Storage: Send + Sync + Clone + 'static {
    /// Saves a user's information to the database.
    ///
    /// # Arguments
    /// * `user` - The user model to save.
    async fn save_user(&self, user: &User) -> Result<()>;

    /// Retrieves a user by their unique ID.
    ///
    /// # Arguments
    /// * `uid` - The unique identifier of the user.
    ///
    /// # Returns
    /// A `Result` containing an `Option<User>`.
    async fn get_user(&self, uid: i64) -> Result<Option<User>>;

    /// Retrieves multiple users by their unique IDs.
    ///
    /// # Arguments
    /// * `ids` - A slice of user IDs to retrieve.
    async fn get_users_by_ids(&self, ids: &[i64]) -> Result<Vec<User>>;

    /// Searches for users whose screen name starts with the given prefix.
    ///
    /// # Arguments
    /// * `prefix` - The screen name prefix to search for.
    async fn search_users_by_screen_name_prefix(&self, prefix: &str) -> Result<Vec<User>>;

    /// Saves a post to the database.
    ///
    /// # Arguments
    /// * `post` - The post model to save.
    async fn save_post(&self, post: &Post) -> Result<()>;

    /// Retrieves a post by its ID.
    ///
    /// # Arguments
    /// * `id` - The unique identifier of the post.
    ///
    /// # Returns
    /// A `Result` containing an `Option<Post>`.
    async fn get_post(&self, id: i64) -> Result<Option<Post>>;

    /// Queries posts based on various criteria.
    ///
    /// # Arguments
    /// * `query` - A `PostQuery` object containing search and filter criteria.
    ///
    /// # Returns
    /// A `Result` containing `PaginatedPosts`.
    async fn query_posts(&self, query: PostQuery) -> Result<PaginatedPosts>;

    /// Queries posts based on various criteria and returns only their IDs.
    ///
    /// # Arguments
    /// * `query` - A `PostQuery` object containing search and filter criteria.
    ///
    /// # Returns
    /// A `Result` containing a vector of post IDs.
    async fn query_all_post_ids(&self, query: PostQuery) -> Result<Vec<i64>>;

    /// Marks a post as unfavorited in the database.
    ///
    /// # Arguments
    /// * `id` - The ID of the post to mark.
    async fn mark_post_unfavorited(&self, id: i64) -> Result<()>;

    /// Marks a post as favorited in the database.
    ///
    /// # Arguments
    /// * `id` - The ID of the post to mark.
    async fn mark_post_favorited(&self, id: i64) -> Result<()>;

    /// Retrieves IDs of posts that are marked for unfavoriting.
    ///
    /// # Returns
    /// A `Result` containing a vector of post IDs.
    async fn get_posts_id_to_unfavorite(&self) -> Result<Vec<i64>>;

    /// Deletes a post and all its associated media.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `id` - The ID of the post to delete.
    /// * `deep` - If true, performs deep delete (see below). If false, performs shallow delete.
    ///
    /// Deep delete semantics:
    /// - If the post retweets another post, finds the root and deletes root + ALL posts that retweet it.
    /// - If the post is an original (no retweeted_id), deletes the post and ALL its retweets.
    ///
    /// Shallow delete semantics:
    /// - If the post has children (is being retweeted), only removes it from favorited_posts.
    /// - If the post has no children, deletes only the post itself.
    async fn delete_post(&self, paths: &StoragePaths, id: i64, deep: bool) -> Result<()>;

    /// Retrieves IDs of posts that are invalid (e.g., uid is NULL).
    ///
    /// # Arguments
    /// * `clean_retweeted_invalid` - Whether to include posts that are valid themselves
    /// but their retweeted content is invalid.
    async fn get_invalid_posts_ids(&self, clean_retweeted_invalid: bool) -> Result<Vec<i64>>;

    /// Saves a picture's content to the file system and its metadata to the database.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `picture` - The picture model containing metadata and binary data.
    async fn save_picture(&self, paths: &StoragePaths, picture: &Picture) -> Result<()>;

    /// Retrieves the absolute file system path for a given picture URL.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `url` - The URL of the picture.
    ///
    /// # Returns
    /// A `Result` containing an `Option<PathBuf>`.
    async fn get_picture_path(&self, paths: &StoragePaths, url: &Url) -> Result<Option<PathBuf>>;

    /// Retrieves information for all pictures attached to a specific post.
    ///
    /// # Arguments
    /// * `post_id` - The ID of the post.
    async fn get_attached_infos(&self, post_id: i64) -> Result<Vec<PictureInfo>>;

    /// Retrieves information for a user's primary avatar.
    ///
    /// # Arguments
    /// * `user_id` - The ID of the user.
    async fn get_avatar_info(&self, user_id: i64) -> Result<Option<PictureInfo>>;

    /// Retrieves information for all avatars associated with a user.
    ///
    /// # Arguments
    /// * `user_id` - The ID of the user.
    async fn get_avatar_infos(&self, user_id: i64) -> Result<Vec<PictureInfo>>;

    /// Finds users who have duplicate avatar entries in the database.
    ///
    /// # Returns
    /// A `Result` containing a vector of user IDs.
    async fn get_users_with_duplicate_avatars(&self) -> Result<Vec<i64>>;

    /// Retrieves picture information for a list of picture IDs.
    ///
    /// # Arguments
    /// * `ids` - A slice of picture IDs (URLs or keys).
    async fn get_pictures_by_ids(&self, ids: &[String]) -> Result<Vec<PictureInfo>>;

    /// Retrieves picture information for a specific picture ID.
    ///
    /// # Arguments
    /// * `id` - The picture ID.
    async fn get_pictures_by_id(&self, id: &str) -> Result<Vec<PictureInfo>>;

    /// Finds IDs of pictures that have duplicate entries in the database.
    ///
    /// # Returns
    /// A `Result` containing a vector of picture IDs.
    async fn get_duplicate_pic_ids(&self) -> Result<Vec<String>>;

    /// Retrieves pictures with paths in batches for cleanup operations.
    ///
    /// Returns a lazy stream that automatically handles pagination.
    // fn pictures(self: Arc<Self>) -> Pin<Box<dyn Stream<Item = Result<PictureInfo>> + Send>>;
    fn get_all_pictures(&self) -> impl Stream<Item = Result<PictureInfo>> + Send + '_;

    /// Counts the total number of pictures with paths in the database.
    async fn count_pictures(&self) -> Result<u64>;

    /// Deletes a specific picture from both the file system and the database.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `url` - The URL of the picture to delete.
    async fn delete_picture(&self, paths: &StoragePaths, url: &Url) -> Result<()>;

    /// Deletes a specific picture by URL from both the file system and the database.
    /// This is a simplified version that takes the paths directly.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `url` - The URL of the picture to delete.
    async fn delete_picture_by_url(&self, paths: &StoragePaths, url: &Url) -> Result<()>;

    /// Retrieves the binary content (blob) of a picture from the storage.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `url` - The URL of the picture.
    ///
    /// # Returns
    /// A `Result` containing an `Option<Bytes>`.
    async fn get_picture_blob(
        &self,
        paths: &StoragePaths,
        url: &Url,
    ) -> Result<Option<bytes::Bytes>>;

    /// Checks if a picture is already saved in the storage.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `url` - The URL of the picture.
    async fn picture_saved(&self, paths: &StoragePaths, url: &Url) -> Result<bool>;

    /// Saves a video's content to the file system and its metadata to the database.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `video` - The video model.
    async fn save_video(&self, paths: &StoragePaths, video: &Video) -> Result<()>;

    /// Retrieves the binary content (blob) of a video from the storage.
    ///
    /// 目前**没有生产调用方**：播放器与界面都走 [`Storage::get_video_path`]
    /// （见 `weiback-player/NOTES.md` D10），把路径交给解码器而不是搬整段字节。
    /// 保留它是 `save_video` 的读对称能力，契约由 `video_storage` 的单测覆盖；
    /// 真要用它（整段读入内存）之前先想清楚几百 MB 的代价。
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `url` - The URL of the video.
    ///
    /// # Returns
    /// A `Result` containing an `Option<Bytes>`.
    async fn get_video_blob(&self, paths: &StoragePaths, url: &Url)
    -> Result<Option<bytes::Bytes>>;

    /// Checks if a video is already saved in the storage.
    ///
    /// # Arguments
    /// * `paths` - Roots of the picture/video directories.
    /// * `url` - The URL of the video.
    async fn video_saved(&self, paths: &StoragePaths, url: &Url) -> Result<bool>;

    /// 视频在本地磁盘上的绝对路径；无数据库记录或文件缺失时为 `None`。
    ///
    /// 播放器走这条路：把路径交给解码器直接读文件，而不是先 `get_video_blob`。
    async fn get_video_path(&self, paths: &StoragePaths, url: &Url) -> Result<Option<PathBuf>>;
}

/// The default implementation of the `Storage` trait.
///
/// It uses a SQLite database pool for metadata management and specialized
/// file system storage handlers for pictures and videos.
#[derive(Debug, Clone)]
pub struct StorageImpl {
    db_pool: SqlitePool,
    pic_storage: FileSystemPictureStorage,
    video_storage: FileSystemVideoStorage,
}

impl StorageImpl {
    /// Creates a new `StorageImpl` instance with the given database pool.
    pub fn new(db_pool: SqlitePool) -> Self {
        info!("Storage initialized successfully.");
        StorageImpl {
            db_pool,
            pic_storage: Default::default(),
            video_storage: Default::default(),
        }
    }

    /// Recursively saves a post and its associated user and retweeted status.
    fn _save_post(&self, post: Post) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            debug!("Saving post with id: {}", post.id);
            if let Some(user) = &post.user {
                user::save_user(&self.db_pool, user)
                    .await
                    .inspect_err(|e| {
                        error!("save_user for uid={} failed: {e}", user.id);
                    })?;
            }
            if let Some(ret_post) = post.retweeted_status.as_deref() {
                self._save_post(ret_post.clone()).await?;
            }
            let post_storage: PostInternal = post.try_into().inspect_err(|e| {
                error!("convert Post to PostInternal failed: {e}");
            })?;
            post::save_post(&self.db_pool, &post_storage)
                .await
                .inspect_err(|e| {
                    error!("save_post id={} failed: {e}", post_storage.id);
                })?;
            debug!("Post with id: {} saved successfully", post_storage.id);
            Ok(())
        })
    }

    /// Retrieves a post and hydrates it with user and retweeted post.
    fn get_post(&self, id: i64) -> Pin<Box<dyn Future<Output = Result<Option<Post>>> + Send + '_>> {
        Box::pin(async move {
            if let Some(post) = post::get_post(&self.db_pool, id).await.inspect_err(|e| {
                error!("get_post(id={}) failed: {e}", id);
            })? {
                self.hydrate_post(post).await.map(Some)
            } else {
                Ok(None)
            }
        })
    }

    /// Converts a internal post representation into a full `Post` model,
    /// fetching the associated user and retweeted post from the database.
    async fn hydrate_post(&self, post: PostInternal) -> Result<Post> {
        let user = if let Some(uid) = post.uid {
            user::get_user(&self.db_pool, uid).await.inspect_err(|e| {
                error!("get_user(uid={}) failed: {e}", uid);
            })?
        } else {
            None
        };

        let retweeted_status = if let Some(retweeted_id) = post.retweeted_id {
            Some(Box::new(self.get_post(retweeted_id).await?.ok_or_else(
                || {
                    let msg = format!(
                        "inconsistent database: post {}'s retweeted post {} not found",
                        post.id, retweeted_id
                    );
                    error!("hydrate_post failed: {msg}");
                    Error::DbError(msg)
                },
            )?))
        } else {
            None
        };
        let mut post: Post = post.try_into().inspect_err(|e| {
            error!("convert PostInternal to Post failed: {e}");
        })?;
        post.retweeted_status = retweeted_status;
        post.user = user;
        Ok(post)
    }

    /// Hydrates a collection of internal posts in parallel.
    async fn hydrate_posts(&self, posts: Vec<PostInternal>) -> Vec<Post> {
        let posts = posts.into_iter().map(|p| {
            let id = p.id;
            self.hydrate_post(p).map_err(move |e| (id, e))
        });
        let (posts, errs): (Vec<_>, Vec<_>) = stream::iter(posts)
            .buffered(4)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .partition_result();

        if !errs.is_empty() {
            warn!("{} posts constructed failed", errs.len());
        }
        for (id, err) in errs {
            warn!("{id} cons failed: {err}");
        }
        posts
    }
}

#[async_trait]
impl Storage for StorageImpl {
    async fn get_user(&self, uid: i64) -> Result<Option<User>> {
        user::get_user(&self.db_pool, uid).await.inspect_err(|e| {
            error!("get_user(uid={}) failed: {e}", uid);
        })
    }

    async fn get_users_by_ids(&self, ids: &[i64]) -> Result<Vec<User>> {
        user::get_users_by_ids(&self.db_pool, ids)
            .await
            .inspect_err(|e| {
                error!("get_users_by_ids(ids.len={}) failed: {e}", ids.len());
            })
    }

    async fn search_users_by_screen_name_prefix(&self, prefix: &str) -> Result<Vec<User>> {
        user::search_users_by_screen_name_prefix(&self.db_pool, prefix)
            .await
            .inspect_err(|e| {
                error!(
                    "search_users_by_screen_name_prefix(prefix={}) failed: {e}",
                    prefix
                );
            })
    }

    async fn save_post(&self, post: &Post) -> Result<()> {
        self._save_post(post.clone()).await
    }

    async fn get_post(&self, id: i64) -> Result<Option<Post>> {
        self.get_post(id).await
    }

    async fn query_posts(&self, query: PostQuery) -> Result<PaginatedPosts> {
        let (posts_internal, total_items) = post::query_posts(&self.db_pool, query)
            .await
            .inspect_err(|e| {
                error!("query_posts failed: {e}");
            })?;
        let posts = self.hydrate_posts(posts_internal).await;
        Ok(PaginatedPosts { posts, total_items })
    }

    async fn query_all_post_ids(&self, query: PostQuery) -> Result<Vec<i64>> {
        post::query_all_post_ids(&self.db_pool, query)
            .await
            .inspect_err(|e| {
                error!("query_all_post_ids failed: {e}");
            })
    }

    async fn save_user(&self, user: &User) -> Result<()> {
        user::save_user(&self.db_pool, user).await.inspect_err(|e| {
            error!("save_user(uid={}) failed: {e}", user.id);
        })
    }

    async fn mark_post_unfavorited(&self, id: i64) -> Result<()> {
        post::mark_post_unfavorited(&self.db_pool, id)
            .await
            .inspect_err(|e| {
                error!("mark_post_unfavorited(id={}) failed: {e}", id);
            })
    }

    async fn mark_post_favorited(&self, id: i64) -> Result<()> {
        post::mark_post_favorited(&self.db_pool, id)
            .await
            .inspect_err(|e| {
                error!("mark_post_favorited(id={}) failed: {e}", id);
            })
    }

    async fn get_posts_id_to_unfavorite(&self) -> Result<Vec<i64>> {
        post::get_posts_id_to_unfavorite(&self.db_pool)
            .await
            .inspect_err(|e| {
                error!("get_posts_id_to_unfavorite failed: {e}");
            })
    }

    async fn get_picture_blob(&self, paths: &StoragePaths, url: &Url) -> Result<Option<Bytes>> {
        self.pic_storage
            .get_picture_blob(&paths.pictures, &self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!("get_picture_blob(url={}) failed: {e}", url);
            })
    }

    async fn save_picture(&self, paths: &StoragePaths, picture: &Picture) -> Result<()> {
        self.pic_storage
            .save_picture(&paths.pictures, &self.db_pool, picture)
            .await
            .inspect_err(|e| {
                error!("save_picture(url={}) failed: {e}", picture.meta.url());
            })
    }

    async fn picture_saved(&self, paths: &StoragePaths, url: &Url) -> Result<bool> {
        self.pic_storage
            .picture_saved(&paths.pictures, &self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!("picture_saved(url={}) failed: {e}", url);
            })
    }

    async fn get_video_blob(&self, paths: &StoragePaths, url: &Url) -> Result<Option<Bytes>> {
        self.video_storage
            .get_video_blob(&paths.videos, &self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!("get_video_blob(url={}) failed: {e}", url);
            })
    }

    async fn save_video(&self, paths: &StoragePaths, video: &Video) -> Result<()> {
        self.video_storage
            .save_video(&paths.videos, &self.db_pool, video)
            .await
            .inspect_err(|e| {
                error!("save_video(url={}) failed: {e}", video.meta.url());
            })
    }

    async fn get_video_path(&self, paths: &StoragePaths, url: &Url) -> Result<Option<PathBuf>> {
        self.video_storage
            .get_video_absolute_path(&paths.videos, &self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!("get_video_path(url={}) failed: {e}", url);
            })
    }

    async fn video_saved(&self, paths: &StoragePaths, url: &Url) -> Result<bool> {
        self.video_storage
            .video_saved(&paths.videos, &self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!("video_saved(url={}) failed: {e}", url);
            })
    }

    async fn get_picture_path(&self, paths: &StoragePaths, url: &Url) -> Result<Option<PathBuf>> {
        let url = &pic_url_to_db_key(url);
        let path = picture::get_picture_path(&self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!("get_picture_path(url={}) failed: {e}", url);
            })?;
        Ok(path.map(|p| paths.pictures.join(p)))
    }

    async fn get_attached_infos(&self, post_id: i64) -> Result<Vec<PictureInfo>> {
        picture::get_pictures_by_post_id(&self.db_pool, post_id)
            .await
            .inspect_err(|e| {
                error!("get_attached_infos(post_id={}) failed: {e}", post_id);
            })
    }

    async fn get_avatar_info(&self, user_id: i64) -> Result<Option<PictureInfo>> {
        picture::get_avatar_by_user_id(&self.db_pool, user_id)
            .await
            .inspect_err(|e| {
                error!("get_avatar_info(user_id={}) failed: {e}", user_id);
            })
    }

    async fn get_avatar_infos(&self, user_id: i64) -> Result<Vec<PictureInfo>> {
        picture::get_avatars_by_user_id(&self.db_pool, user_id)
            .await
            .inspect_err(|e| {
                error!("get_avatar_infos(user_id={}) failed: {e}", user_id);
            })
    }

    async fn get_users_with_duplicate_avatars(&self) -> Result<Vec<i64>> {
        picture::get_users_with_duplicate_avatars(&self.db_pool)
            .await
            .inspect_err(|e| {
                error!("get_users_with_duplicate_avatars failed: {e}");
            })
    }

    async fn get_pictures_by_ids(&self, ids: &[String]) -> Result<Vec<PictureInfo>> {
        picture::get_pictures_by_ids(&self.db_pool, ids)
            .await
            .inspect_err(|e| {
                error!("get_pictures_by_ids(ids.len={}) failed: {e}", ids.len());
            })
    }

    async fn get_pictures_by_id(&self, id: &str) -> Result<Vec<PictureInfo>> {
        picture::get_pictures_by_id(&self.db_pool, id)
            .await
            .inspect_err(|e| {
                error!("get_pictures_by_id(id={}) failed: {e}", id);
            })
    }

    async fn get_duplicate_pic_ids(&self) -> Result<Vec<String>> {
        picture::get_duplicate_pic_ids(&self.db_pool)
            .await
            .inspect_err(|e| {
                error!("get_duplicate_pic_ids failed: {e}");
            })
    }

    fn get_all_pictures(&self) -> impl Stream<Item = Result<PictureInfo>> + Send + '_ {
        const BATCH_SIZE: u64 = 100;
        let storage = self.clone();
        stream::unfold(
            (storage, 0u64, Vec::new(), false), // state：storage, offset, buffer, finished
            |(storage, offset, mut buffer, mut finished)| async move {
                if finished && buffer.is_empty() {
                    return None;
                }

                if buffer.is_empty() && !finished {
                    match picture::get_pictures_batch(&storage.db_pool, offset, BATCH_SIZE).await {
                        Ok(pics) => {
                            if pics.len() < BATCH_SIZE as usize {
                                finished = true;
                            }
                            if pics.is_empty() {
                                return None;
                            }
                            buffer = pics;
                        }
                        Err(e) => return Some((Err(e), (storage, offset, buffer, true))),
                    }
                }

                if !buffer.is_empty() {
                    let pic = buffer.remove(0);
                    let next_offset = if buffer.is_empty() {
                        offset + BATCH_SIZE
                    } else {
                        offset
                    };
                    Some((Ok(pic), (storage, next_offset, buffer, finished)))
                } else {
                    None
                }
            },
        )
    }

    async fn count_pictures(&self) -> Result<u64> {
        picture::count_pictures(&self.db_pool)
            .await
            .inspect_err(|e| {
                error!("count_pictures failed: {e}");
            })
    }

    async fn delete_picture(&self, paths: &StoragePaths, url: &Url) -> Result<()> {
        self.pic_storage
            .delete_picture(&paths.pictures, &self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!("delete_picture(url={}) failed: {e}", url);
            })
    }

    async fn delete_picture_by_url(&self, paths: &StoragePaths, url: &Url) -> Result<()> {
        let picture_path = paths.pictures.clone();
        // Get the relative path from database
        if let Some(relative_path) = picture::get_picture_path(&self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!(
                    "delete_picture_by_url get_picture_path(url={}) failed: {e}",
                    url
                );
            })?
        {
            let absolute_path = picture_path.join(relative_path);
            // Try to delete the file, tolerate if it doesn't exist
            let _ = tokio::fs::remove_file(&absolute_path).await;
        }
        // Delete from database
        picture::delete_picture_by_url(&self.db_pool, url)
            .await
            .inspect_err(|e| {
                error!("delete_picture_by_url(url={}) failed: {e}", url);
            })
    }

    async fn delete_post(&self, paths: &StoragePaths, id: i64, deep: bool) -> Result<()> {
        let picture_path = paths.pictures.clone();
        let video_path = paths.videos.clone();

        let Some(post) = post::get_post(&self.db_pool, id).await.inspect_err(|e| {
            error!("delete_post(id={}, deep={}) get_post failed: {e}", id, deep);
        })?
        else {
            return Ok(());
        };

        if deep {
            // Deep delete: delete the root and all related posts in the tree
            let root_id = post.retweeted_id.unwrap_or(post.id);
            let mut ids = post::get_retweet_ids(&self.db_pool, root_id)
                .await
                .inspect_err(|e| {
                    error!(
                        "delete_post deep get_retweet_ids(root_id={}) failed: {e}",
                        root_id
                    );
                })?;
            ids.push(root_id);

            self.pic_storage
                .batch_delete_posts_pictures(&picture_path, &self.db_pool, &ids)
                .await
                .inspect_err(|e| {
                    error!(
                        "delete_post deep batch_delete_posts_pictures(ids={:?}) failed: {e}",
                        ids
                    );
                })?;
            self.video_storage
                .batch_delete_posts_videos(&video_path, &self.db_pool, &ids)
                .await
                .inspect_err(|e| {
                    error!(
                        "delete_post deep batch_delete_posts_videos(ids={:?}) failed: {e}",
                        ids
                    );
                })?;
            post::batch_delete_posts(&self.db_pool, &ids)
                .await
                .inspect_err(|e| {
                    error!(
                        "delete_post deep batch_delete_posts ids={:?} failed: {e}",
                        ids
                    );
                })
        } else {
            // Shallow delete: only delete if no children, otherwise just unfavorite
            if post::has_retweets(&self.db_pool, id)
                .await
                .inspect_err(|e| {
                    error!("delete_post shallow has_retweets(id={}) failed: {e}", id);
                })?
            {
                // Post has children, only remove from favorited_posts
                post::mark_post_unfavorited(&self.db_pool, id)
                    .await
                    .inspect_err(|e| {
                        error!(
                            "delete_post shallow mark_post_unfavorited(id={}) failed: {e}",
                            id
                        );
                    })?;
                return Ok(());
            }

            // Post has no children, delete only itself
            self.pic_storage
                .delete_post_pictures(&picture_path, &self.db_pool, id)
                .await
                .inspect_err(|e| {
                    error!(
                        "delete_post shallow delete_post_pictures(id={}) failed: {e}",
                        id
                    );
                })?;
            self.video_storage
                .delete_post_videos(&video_path, &self.db_pool, id)
                .await
                .inspect_err(|e| {
                    error!(
                        "delete_post shallow delete_post_videos(id={}) failed: {e}",
                        id
                    );
                })?;
            post::delete_post(&self.db_pool, id).await.inspect_err(|e| {
                error!("delete_post shallow delete_post(id={}) failed: {e}", id);
            })
        }
    }

    async fn get_invalid_posts_ids(&self, clean_retweeted_invalid: bool) -> Result<Vec<i64>> {
        post::get_invalid_posts_ids(&self.db_pool, clean_retweeted_invalid)
            .await
            .inspect_err(|e| {
                error!(
                    "get_invalid_posts_ids(clean_retweeted_invalid={}) failed: {e}",
                    clean_retweeted_invalid
                );
            })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        path::Path,
    };

    use chrono::DateTime;
    use futures::TryStreamExt;
    use itertools::Itertools;
    use tempfile::TempDir;
    use tokio::fs::read_to_string;

    use super::*;
    use crate::{
        api::{favorites::FavoritesSucc, profile_statuses::ProfileStatusesSucc},
        config::{CoreConfig, CorePaths},
        models::{PictureDefinition, Post, User, VideoMeta},
    };

    async fn setup_storage() -> StorageImpl {
        let db_pool = SqlitePool::connect(":memory:").await.unwrap();
        sqlx::migrate!().run(&db_pool).await.unwrap();
        StorageImpl {
            db_pool,
            pic_storage: Default::default(),
            video_storage: Default::default(),
        }
    }

    async fn create_test_posts() -> Vec<Post> {
        let favorites = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/favorites.json");
        let s = read_to_string(favorites).await.unwrap();
        let favs = serde_json::from_str::<FavoritesSucc>(s.as_str()).unwrap();
        let mut favs: Vec<Post> = favs
            .favorites
            .into_iter()
            .map(|p| p.status.try_into())
            .collect::<Result<_>>()
            .unwrap();
        let profile_statuses =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/profile_statuses.json");
        let statuses = serde_json::from_str::<ProfileStatusesSucc>(
            read_to_string(profile_statuses).await.unwrap().as_str(),
        )
        .unwrap();
        let statuses: Vec<Post> = statuses
            .cards
            .into_iter()
            .filter_map(|c| c.mblog.map(|p| p.try_into()))
            .collect::<Result<_>>()
            .unwrap();
        favs.extend(statuses);
        favs
    }

    fn setup_paths() -> (StoragePaths, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let config = CoreConfig {
            data_dir: temp_dir.path().to_path_buf(),
            ..Default::default()
        };
        (CorePaths::from(&config).storage, temp_dir)
    }

    fn create_test_picture(post_id: i64, name: &str) -> Picture {
        let url = format!("http://example.com/pic_{name}.jpg");
        Picture {
            meta: PictureMeta::attached(&url, post_id, PictureDefinition::Large).unwrap(),
            blob: Bytes::from_static(b"test_image_data"),
        }
    }

    fn create_test_video(post_id: i64) -> Video {
        let url = format!(
            "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2Fvideo_{}.mov",
            post_id
        );
        Video {
            meta: VideoMeta::new(&url, post_id).unwrap(),
            blob: Bytes::from_static(b"test_video_data"),
        }
    }

    /// The fixture reuses some users with different signed avatar URLs.
    /// User rows are keyed by id, so comparisons ignore URL query signatures.
    fn normalize_avatar_urls(user: &mut User) {
        let placeholder = Url::parse("https://example.com/avatar.jpg").unwrap();
        user.avatar_hd = placeholder.clone();
        user.avatar_large = placeholder.clone();
        user.profile_image_url = placeholder;
    }

    fn normalize_post(post: &mut Post) {
        if let Some(user) = post.user.as_mut() {
            normalize_avatar_urls(user);
        }
        if let Some(retweeted) = post.retweeted_status.as_deref_mut() {
            normalize_post(retweeted);
        }
    }

    fn assert_post_eq(actual: &Post, expected: &Post) {
        let mut actual = actual.clone();
        let mut expected = expected.clone();
        normalize_post(&mut actual);
        normalize_post(&mut expected);
        assert_eq!(actual, expected);
    }

    async fn create_test_users() -> Vec<User> {
        create_test_posts()
            .await
            .into_iter()
            .filter_map(|p| p.user)
            .unique_by(|u| u.id)
            .collect()
    }

    #[tokio::test]
    async fn test_user_functions() {
        let storage = setup_storage().await;
        let users = create_test_users().await;
        for user in users.iter() {
            storage.save_user(user).await.unwrap();
        }

        // Test get_users_by_ids
        let user_ids: Vec<i64> = users.iter().map(|u| u.id).collect();
        let fetched_users = storage.get_users_by_ids(&user_ids).await.unwrap();
        assert_eq!(fetched_users.len(), users.len());
        assert_eq!(
            fetched_users.iter().map(|u| u.id).collect::<HashSet<_>>(),
            users.iter().map(|u| u.id).collect::<HashSet<_>>()
        );

        // Test search_users_by_screen_name_prefix
        let first_user = users.first().expect("fixture should contain users");
        let prefix: String = first_user.screen_name.chars().take(3).collect();
        assert_eq!(prefix.chars().count(), 3);
        let searched_users = storage
            .search_users_by_screen_name_prefix(&prefix)
            .await
            .unwrap();
        assert!(
            searched_users.iter().any(|user| user.id == first_user.id),
            "search should include the fixture user used to build the prefix"
        );
        for user in searched_users {
            assert!(
                user.screen_name
                    .to_lowercase()
                    .starts_with(&prefix.to_lowercase())
            );
        }
    }

    #[tokio::test]
    async fn test_search_users_by_screen_name_prefix_multibyte() {
        let storage = setup_storage().await;
        let make_user = |id: i64, screen_name: &str| {
            let avatar = Url::parse("https://tvax1.sinaimg.cn/avatar.jpg").unwrap();
            User {
                avatar_hd: avatar.clone(),
                avatar_large: avatar.clone(),
                domain: String::new(),
                following: false,
                follow_me: false,
                id,
                profile_image_url: avatar,
                screen_name: screen_name.to_string(),
            }
        };
        let target = make_user(1, "微博测试用户");
        let other = make_user(2, "微信测试用户");
        storage.save_user(&target).await.unwrap();
        storage.save_user(&other).await.unwrap();

        let prefix: String = target.screen_name.chars().take(3).collect();
        assert_eq!(prefix, "微博测");
        let searched = storage
            .search_users_by_screen_name_prefix(&prefix)
            .await
            .unwrap();
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].id, target.id);
        assert_eq!(searched[0].screen_name, "微博测试用户");
    }

    #[tokio::test]
    async fn test_save_and_get_favorites() {
        let storage = setup_storage().await;
        let posts = create_test_posts().await;
        let posts = posts
            .into_iter()
            .map(|p| (p.id, p))
            .collect::<HashMap<i64, Post>>();
        let favorited_posts = posts
            .iter()
            .filter(|(_, p)| p.favorited)
            .map(|(id, p)| (*id, p))
            .collect::<HashMap<i64, &Post>>();
        assert!(!favorited_posts.is_empty());

        for post in posts.values() {
            storage.save_post(post).await.unwrap();
        }

        let query = PostQuery {
            user_id: None,
            start_date: None,
            end_date: None,
            search_term: None,
            is_favorited: true,
            reverse_order: false,
            page: 1,
            posts_per_page: 1_000_000_000,
        };
        let paginated_posts = storage.query_posts(query).await.unwrap();
        assert_eq!(
            paginated_posts.total_items,
            favorited_posts.len() as u64,
            "query total_items should match favorited posts"
        );
        assert_eq!(
            paginated_posts.posts.len(),
            favorited_posts.len(),
            "query should return every favorited post"
        );

        let fetched_ids = paginated_posts
            .posts
            .iter()
            .map(|p| p.id)
            .collect::<HashSet<_>>();
        assert_eq!(
            fetched_ids,
            favorited_posts.keys().copied().collect::<HashSet<_>>()
        );
        for fetched in &paginated_posts.posts {
            assert!(fetched.favorited);
            let original = favorited_posts
                .get(&fetched.id)
                .unwrap_or_else(|| panic!("unexpected post returned: {}", fetched.id));
            assert_post_eq(fetched, original);
        }
    }

    #[tokio::test]
    async fn test_get_posts() {
        let storage = setup_storage().await;
        let posts = create_test_posts().await;

        let mut expected_posts = HashMap::new();
        for post in &posts {
            if let Some(ret) = post.retweeted_status.as_deref() {
                expected_posts.insert(ret.id, ret.clone());
            }
            expected_posts.insert(post.id, post.clone());
            storage.save_post(post).await.unwrap();
        }
        let mut expected_ids = expected_posts.keys().copied().collect::<Vec<_>>();
        assert!(!expected_ids.is_empty());
        expected_ids.sort_unstable();
        let ascending_ids = expected_ids.clone();
        expected_ids.reverse();

        let mut query = PostQuery {
            user_id: None,
            start_date: None,
            end_date: None,
            search_term: None,
            is_favorited: false,
            reverse_order: false,
            page: 1,
            posts_per_page: 1_000_000,
        };
        let fetched_posts = storage.query_posts(query.clone()).await.unwrap();
        assert_eq!(fetched_posts.total_items, expected_ids.len() as u64);
        assert_eq!(
            fetched_posts.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            expected_ids
        );
        for fetched in &fetched_posts.posts {
            assert_post_eq(fetched, &expected_posts[&fetched.id]);
        }

        query.reverse_order = true;
        let fetched_posts_rev = storage.query_posts(query).await.unwrap();
        assert_eq!(fetched_posts_rev.total_items, expected_ids.len() as u64);
        assert_eq!(
            fetched_posts_rev
                .posts
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            ascending_ids
        );
        for fetched in &fetched_posts_rev.posts {
            assert_post_eq(fetched, &expected_posts[&fetched.id]);
        }
    }

    #[tokio::test]
    async fn test_get_ones_posts() {
        let storage = setup_storage().await;
        let posts = create_test_posts().await;
        let uid = 1401527553;
        let mut expected_posts = HashMap::new();
        for post in &posts {
            if let Some(ret) = post.retweeted_status.as_deref() {
                expected_posts.insert(ret.id, ret.clone());
            }
            expected_posts.insert(post.id, post.clone());
            storage.save_post(post).await.unwrap();
        }
        let expected_posts = expected_posts
            .into_iter()
            .filter(|(_, p)| p.user.as_ref().is_some_and(|u| u.id == uid))
            .collect::<HashMap<_, _>>();
        let mut expected_ids = expected_posts.keys().copied().collect::<Vec<_>>();
        assert!(!expected_ids.is_empty());
        expected_ids.sort_unstable();
        let ascending_ids = expected_ids.clone();
        expected_ids.reverse();

        let mut query = PostQuery {
            user_id: Some(uid),
            start_date: None,
            end_date: None,
            search_term: None,
            is_favorited: false,
            reverse_order: false,
            page: 1,
            posts_per_page: 1_000_000,
        };
        let fetched_posts = storage.query_posts(query.clone()).await.unwrap();
        assert_eq!(fetched_posts.total_items, expected_ids.len() as u64);
        assert_eq!(
            fetched_posts.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            expected_ids
        );
        for fetched in &fetched_posts.posts {
            assert_post_eq(fetched, &expected_posts[&fetched.id]);
        }

        query.reverse_order = true;
        let fetched_posts_rev = storage.query_posts(query).await.unwrap();
        assert_eq!(fetched_posts_rev.total_items, expected_ids.len() as u64);
        assert_eq!(
            fetched_posts_rev
                .posts
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            ascending_ids
        );
    }

    #[tokio::test]
    async fn test_favorites_logic() {
        let storage = setup_storage().await;
        let posts = create_test_posts().await;

        let mut favorited = HashSet::new();
        let mut not_favorited = HashSet::new();
        for post in posts {
            if post.favorited {
                favorited.insert(post.id);
            } else {
                not_favorited.insert(post.id);
            }
            storage.save_post(&post).await.unwrap();
        }
        assert!(!favorited.is_empty());
        assert!(!not_favorited.is_empty());

        let mut expected_favorited_desc = favorited.iter().copied().collect::<Vec<_>>();
        expected_favorited_desc.sort_unstable();
        expected_favorited_desc.reverse();

        let query = PostQuery {
            user_id: None,
            start_date: None,
            end_date: None,
            search_term: None,
            is_favorited: true,
            reverse_order: false,
            page: 1,
            posts_per_page: 2,
        };
        let paginated_posts = storage.query_posts(query).await.unwrap();
        assert_eq!(paginated_posts.total_items, favorited.len() as u64);
        assert_eq!(
            paginated_posts
                .posts
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            expected_favorited_desc[..2]
        );

        let mut to_unfav = storage.get_posts_id_to_unfavorite().await.unwrap();
        assert_eq!(to_unfav.iter().copied().collect::<HashSet<_>>(), favorited);
        to_unfav.sort_unstable();

        let mut remaining = favorited.clone();
        for id in to_unfav.iter().take(favorited.len() / 3) {
            storage.mark_post_unfavorited(*id).await.unwrap();
            remaining.remove(id);
            assert!(!storage.get_post(*id).await.unwrap().unwrap().favorited);
        }

        let mut remaining_ids = storage.get_posts_id_to_unfavorite().await.unwrap();
        remaining_ids.sort_unstable();
        let mut expected_remaining = remaining.iter().copied().collect::<Vec<_>>();
        expected_remaining.sort_unstable();
        assert_eq!(remaining_ids, expected_remaining);

        let mut marked_favorited = Vec::new();
        for id in not_favorited.iter().take(not_favorited.len() / 3) {
            storage.mark_post_favorited(*id).await.unwrap();
            marked_favorited.push(*id);
        }
        for id in &marked_favorited {
            assert!(storage.get_post(*id).await.unwrap().unwrap().favorited);
            remaining.insert(*id);
        }

        let mut remaining_ids = storage.get_posts_id_to_unfavorite().await.unwrap();
        remaining_ids.sort_unstable();
        let mut expected_remaining = remaining.iter().copied().collect::<Vec<_>>();
        expected_remaining.sort_unstable();
        assert_eq!(remaining_ids, expected_remaining);
    }

    #[tokio::test]
    async fn test_media_and_delete_post() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths(); // _temp_dir keeps the dir alive

        let mut posts = create_test_posts().await;
        let post = posts.remove(0);
        storage.save_post(&post).await.unwrap();

        let picture = create_test_picture(post.id, "post_pic");
        let video = create_test_video(post.id);

        // Test save_picture and picture_saved
        storage.save_picture(&paths, &picture).await.unwrap();
        assert!(
            storage
                .picture_saved(&paths, picture.meta.url())
                .await
                .unwrap()
        );

        // Test save_video and video_saved
        storage.save_video(&paths, &video).await.unwrap();
        assert!(storage.video_saved(&paths, video.meta.url()).await.unwrap());

        // Test get_picture_blob
        let blob = storage
            .get_picture_blob(&paths, picture.meta.url())
            .await
            .unwrap();
        assert_eq!(blob.as_deref(), Some(&b"test_image_data"[..]));

        // Test get_video_blob
        let blob = storage
            .get_video_blob(&paths, video.meta.url())
            .await
            .unwrap();
        assert_eq!(blob.as_deref(), Some(&b"test_video_data"[..]));

        // Test get_picture_path
        let path = storage
            .get_picture_path(&paths, picture.meta.url())
            .await
            .unwrap();
        assert!(path.is_some());
        assert!(path.unwrap().exists());

        // Test get_attached_infos
        let infos = storage.get_attached_infos(post.id).await.unwrap();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].meta.url(), picture.meta.url());

        // Test delete_post
        storage.delete_post(&paths, post.id, true).await.unwrap();
        assert!(storage.get_post(post.id).await.unwrap().is_none());
        // Check if picture is also deleted
        assert!(
            !storage
                .picture_saved(&paths, picture.meta.url())
                .await
                .unwrap()
        );
        // Check if video is also deleted
        assert!(!storage.video_saved(&paths, video.meta.url()).await.unwrap());
    }

    #[tokio::test]
    async fn test_picture_queries_and_delete() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();
        let users = create_test_users().await;
        let user1 = users.first().unwrap();
        storage.save_user(user1).await.unwrap();

        // Setup Avatar
        let avatar_pic = Picture {
            meta: PictureMeta::Avatar {
                url: Url::parse("http://example.com/avatar.jpg").unwrap(),
                user_id: user1.id,
            },
            blob: Bytes::from_static(b"avatar_data"),
        };
        storage.save_picture(&paths, &avatar_pic).await.unwrap();

        // Test get_avatar_info and get_avatar_infos
        let avatar_info = storage.get_avatar_info(user1.id).await.unwrap();
        assert!(avatar_info.is_some());
        assert_eq!(avatar_info.unwrap().meta.url(), avatar_pic.meta.url());

        let avatar_infos = storage.get_avatar_infos(user1.id).await.unwrap();
        assert_eq!(avatar_infos.len(), 1);

        // Test get_users_with_duplicate_avatars
        let avatar_pic_2 = Picture {
            meta: PictureMeta::Avatar {
                url: Url::parse("http://example.com/avatar2.jpg").unwrap(),
                user_id: user1.id,
            },
            blob: Bytes::from_static(b"avatar_data_2"),
        };
        storage.save_picture(&paths, &avatar_pic_2).await.unwrap();
        let duplicate_users = storage.get_users_with_duplicate_avatars().await.unwrap();
        assert_eq!(duplicate_users, vec![user1.id]);

        // Setup attached pictures with same ID
        let post_id = 12345;
        let pic1_id = "test_pic_id".to_string();
        let pic1_url = format!("http://example.com/large/{}.jpg", pic1_id);
        let pic1 = Picture {
            meta: PictureMeta::attached(&pic1_url, post_id, PictureDefinition::Large).unwrap(),
            blob: Bytes::from_static(b"data1"),
        };
        let pic2_url = format!("http://example.com/thumb/{}.jpg", pic1_id);
        let pic2 = Picture {
            meta: PictureMeta::attached(&pic2_url, post_id, PictureDefinition::Thumbnail).unwrap(),
            blob: Bytes::from_static(b"data2"),
        };
        storage.save_picture(&paths, &pic1).await.unwrap();
        storage.save_picture(&paths, &pic2).await.unwrap();

        // Test get_pictures_by_id (singular id, plural results)
        let pic_infos = storage.get_pictures_by_id(&pic1_id).await.unwrap();
        assert_eq!(pic_infos.len(), 2);

        // Test get_pictures_by_ids (plural ids)
        let pic_infos = storage
            .get_pictures_by_ids(std::slice::from_ref(&pic1_id))
            .await
            .unwrap();
        assert_eq!(pic_infos.len(), 2);

        // Test get_duplicate_pic_ids
        let dup_ids = storage.get_duplicate_pic_ids().await.unwrap();
        assert!(dup_ids.contains(&pic1_id));

        // Test delete_picture
        storage
            .delete_picture(&paths, pic1.meta.url())
            .await
            .unwrap();
        assert!(
            !storage
                .picture_saved(&paths, pic1.meta.url())
                .await
                .unwrap()
        );
        // The other pic with the same id should still be there
        assert!(
            storage
                .picture_saved(&paths, pic2.meta.url())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn test_get_all_pictures_empty() {
        let storage = setup_storage().await;

        // Collect all pictures from empty database
        let pictures: Vec<_> = storage.get_all_pictures().try_collect().await.unwrap();

        assert!(pictures.is_empty());
    }

    #[tokio::test]
    async fn test_get_all_pictures_multiple_batches() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        // Save more pictures than BATCH_SIZE (100) to test batching
        let post_id = 1002i64;
        let num_pictures = 250;
        for i in 0..num_pictures {
            let url = format!("http://example.com/batch_pic_{}.jpg", i);
            let picture = Picture {
                meta: PictureMeta::attached(&url, post_id, PictureDefinition::Large).unwrap(),
                blob: Bytes::from(format!("batch_image_data_{}", i)),
            };
            storage.save_picture(&paths, &picture).await.unwrap();
        }

        // Test get_all_pictures returns all pictures
        let pictures: Vec<_> = storage
            .get_all_pictures()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();

        assert_eq!(pictures.len(), num_pictures);
    }

    #[tokio::test]
    async fn test_get_all_pictures_with_avatars() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        // Create a user with avatar
        let users = create_test_users().await;
        let user = users.first().unwrap();
        storage.save_user(user).await.unwrap();

        // Save avatar
        let avatar = Picture {
            meta: PictureMeta::Avatar {
                url: Url::parse("http://example.com/avatar_test.jpg").unwrap(),
                user_id: user.id,
            },
            blob: Bytes::from_static(b"avatar_data"),
        };
        storage.save_picture(&paths, &avatar).await.unwrap();

        // Save some attached pictures
        let post_id = 1003i64;
        let pic = Picture {
            meta: PictureMeta::attached(
                "http://example.com/attached.jpg",
                post_id,
                PictureDefinition::Large,
            )
            .unwrap(),
            blob: Bytes::from_static(b"attached_data"),
        };
        storage.save_picture(&paths, &pic).await.unwrap();

        // Test get_all_pictures returns both avatar and attached pictures
        let pictures: Vec<_> = storage.get_all_pictures().try_collect().await.unwrap();

        // Should have 1 avatar + 1 attached = 2 pictures
        assert_eq!(pictures.len(), 2);
    }

    #[tokio::test]
    async fn test_delete_picture_by_url_exists() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        // Save a picture
        let url = "http://example.com/delete_test.jpg";
        let picture = Picture {
            meta: PictureMeta::attached(url, 9999, PictureDefinition::Large).unwrap(),
            blob: Bytes::from_static(b"test_image_data"),
        };
        storage.save_picture(&paths, &picture).await.unwrap();

        // Verify it exists
        assert!(
            storage
                .picture_saved(&paths, picture.meta.url())
                .await
                .unwrap()
        );

        // Delete the picture
        storage
            .delete_picture_by_url(&paths, picture.meta.url())
            .await
            .unwrap();

        // Verify it's deleted
        assert!(
            !storage
                .picture_saved(&paths, picture.meta.url())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn test_delete_picture_by_url_file_not_exists() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        // Save a picture
        let url = "http://example.com/delete_test_no_file.jpg";
        let picture = Picture {
            meta: PictureMeta::attached(url, 9998, PictureDefinition::Large).unwrap(),
            blob: Bytes::from_static(b"test_image_data"),
        };
        storage.save_picture(&paths, &picture).await.unwrap();
        assert!(
            storage
                .picture_saved(&paths, picture.meta.url())
                .await
                .unwrap()
        );

        // Manually delete the file from filesystem (but keep database record)
        let path = storage
            .get_picture_path(&paths, picture.meta.url())
            .await
            .unwrap();
        if let Some(p) = path {
            tokio::fs::remove_file(&p).await.unwrap();
            // Verify file is gone but database record exists
            assert!(!p.exists());
        }

        // Delete via delete_picture_by_url (should tolerate missing file)
        storage
            .delete_picture_by_url(&paths, picture.meta.url())
            .await
            .unwrap();

        // Verify database record is deleted
        assert!(
            !storage
                .picture_saved(&paths, picture.meta.url())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn test_delete_picture_by_url_not_exists() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        // Try to delete a picture that doesn't exist
        let url = Url::parse("http://example.com/nonexistent.jpg").unwrap();

        // Should not panic, just succeed
        storage.delete_picture_by_url(&paths, &url).await.unwrap();
    }

    #[tokio::test]
    async fn test_query_posts_date_filter_and_pagination() {
        let storage = setup_storage().await;
        let specs = [
            (10, "2024-01-01T00:00:00+00:00"),
            (11, "2024-01-02T00:00:00+00:00"),
            (12, "2024-01-03T00:00:00+00:00"),
            (13, "2024-01-04T00:00:00+00:00"),
            (14, "2024-01-05T00:00:00+00:00"),
        ];
        let mut posts = HashMap::new();
        for (id, created_at) in specs {
            let post = Post {
                created_at: DateTime::parse_from_rfc3339(created_at).unwrap(),
                ..make_post(id, &format!("post {id}"), None)
            };
            storage.save_post(&post).await.unwrap();
            posts.insert(id, post);
        }

        let mut query = PostQuery {
            user_id: None,
            start_date: None,
            end_date: None,
            search_term: None,
            is_favorited: false,
            reverse_order: false,
            page: 1,
            posts_per_page: 2,
        };

        let page1 = storage.query_posts(query.clone()).await.unwrap();
        assert_eq!(page1.total_items, 5);
        assert_eq!(
            page1.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![14, 13]
        );
        assert_post_eq(&page1.posts[0], &posts[&14]);
        assert_post_eq(&page1.posts[1], &posts[&13]);

        query.page = 2;
        let page2 = storage.query_posts(query.clone()).await.unwrap();
        assert_eq!(page2.total_items, 5);
        assert_eq!(
            page2.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![12, 11]
        );
        assert_post_eq(&page2.posts[0], &posts[&12]);
        assert_post_eq(&page2.posts[1], &posts[&11]);

        query.page = 3;
        let page3 = storage.query_posts(query.clone()).await.unwrap();
        assert_eq!(page3.total_items, 5);
        assert_eq!(
            page3.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![10]
        );

        query.page = 1;
        query.reverse_order = true;
        let reversed = storage.query_posts(query.clone()).await.unwrap();
        assert_eq!(reversed.total_items, 5);
        assert_eq!(
            reversed.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![10, 11]
        );

        query.reverse_order = false;
        query.posts_per_page = 10;
        query.start_date = Some(
            DateTime::parse_from_rfc3339("2024-01-02T00:00:00+00:00")
                .unwrap()
                .timestamp(),
        );
        let from_start = storage.query_posts(query.clone()).await.unwrap();
        assert_eq!(from_start.total_items, 4);
        assert_eq!(
            from_start.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![14, 13, 12, 11]
        );

        query.end_date = Some(
            DateTime::parse_from_rfc3339("2024-01-04T00:00:00+00:00")
                .unwrap()
                .timestamp(),
        );
        let within_range = storage.query_posts(query.clone()).await.unwrap();
        assert_eq!(within_range.total_items, 3);
        assert_eq!(
            within_range.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![13, 12, 11]
        );

        query.start_date = None;
        let until_end = storage.query_posts(query).await.unwrap();
        assert_eq!(until_end.total_items, 4);
        assert_eq!(
            until_end.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![13, 12, 11, 10]
        );
    }

    /// Helper to create a simple post for testing.
    fn make_post(id: i64, text: &str, retweeted_id: Option<Box<Post>>) -> Post {
        Post {
            id,
            text: text.to_string(),
            idstr: id.to_string(),
            mblogid: format!("mblog_{}", id),
            retweeted_status: retweeted_id,
            created_at: DateTime::parse_from_rfc3339("2024-01-01T00:00:00+00:00").unwrap(),
            ..Default::default()
        }
    }

    /// Test shallow delete: deleting a root post (has children) only unfavorites it.
    #[tokio::test]
    async fn test_delete_post_shallow_root_with_children() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        // Create a root post
        let root = make_post(100, "root post", None);
        storage.save_post(&root).await.unwrap();

        // Create a retweet of the root
        let retweet = make_post(101, "retweet", Some(Box::new(root.clone())));
        storage.save_post(&retweet).await.unwrap();

        // Mark root as favorited
        storage
            .save_post(&Post {
                favorited: true,
                ..root.clone()
            })
            .await
            .unwrap();
        assert!(
            storage
                .get_posts_id_to_unfavorite()
                .await
                .unwrap()
                .contains(&root.id)
        );

        // Shallow delete on root with children — should only unfavorite
        storage.delete_post(&paths, root.id, false).await.unwrap();

        // Root should still exist, with all other fields intact, but unfavorited
        let stored_root = storage
            .get_post(root.id)
            .await
            .unwrap()
            .expect("root post should remain after shallow delete");
        assert!(!stored_root.favorited);
        assert_eq!(stored_root.text, root.text);
        assert_eq!(stored_root.mblogid, root.mblogid);
        assert_eq!(stored_root.created_at, root.created_at);
        // No longer queued for remote unfavorite
        assert!(
            !storage
                .get_posts_id_to_unfavorite()
                .await
                .unwrap()
                .contains(&root.id)
        );

        // Retweet should still exist and still point at the root
        let stored_retweet = storage
            .get_post(retweet.id)
            .await
            .unwrap()
            .expect("retweet should remain after shallow delete");
        assert_eq!(stored_retweet.text, retweet.text);
        assert_eq!(
            stored_retweet
                .retweeted_status
                .as_ref()
                .expect("retweet should keep its original post")
                .id,
            root.id
        );
    }

    /// Test shallow delete: deleting a leaf post (no children) actually deletes it.
    #[tokio::test]
    async fn test_delete_post_shallow_leaf() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        // Create a root post
        let root = make_post(200, "root post", None);
        storage.save_post(&root).await.unwrap();

        // Create a retweet of the root
        let retweet = make_post(201, "retweet", Some(Box::new(root.clone())));
        storage.save_post(&retweet).await.unwrap();

        // Shallow delete on leaf (retweet) — should delete the retweet
        storage
            .delete_post(&paths, retweet.id, false)
            .await
            .unwrap();

        // Retweet should be gone
        assert!(storage.get_post(retweet.id).await.unwrap().is_none());
        // Root should still exist
        assert!(storage.get_post(root.id).await.unwrap().is_some());
    }

    /// Test deep delete: deleting a retweet should delete the root and all its retweets.
    #[tokio::test]
    async fn test_delete_post_deep_retweet() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        // Create a root post
        let root = make_post(300, "root post", None);
        storage.save_post(&root).await.unwrap();

        // Create two retweets of the root
        let retweet1 = make_post(301, "retweet 1", Some(Box::new(root.clone())));
        let retweet2 = make_post(302, "retweet 2", Some(Box::new(root.clone())));
        storage.save_post(&retweet1).await.unwrap();
        storage.save_post(&retweet2).await.unwrap();

        // Deep delete on retweet1 — should delete root + all retweets
        storage
            .delete_post(&paths, retweet1.id, true)
            .await
            .unwrap();

        // All posts should be gone
        assert!(storage.get_post(root.id).await.unwrap().is_none());
        assert!(storage.get_post(retweet1.id).await.unwrap().is_none());
        assert!(storage.get_post(retweet2.id).await.unwrap().is_none());
    }

    /// Test deep delete: deleting a root should delete root and all its retweets.
    #[tokio::test]
    async fn test_delete_post_deep_root() {
        let storage = setup_storage().await;
        let (paths, _temp_dir) = setup_paths();

        let root = make_post(400, "root post", None);
        storage.save_post(&root).await.unwrap();

        let retweet1 = make_post(401, "retweet 1", Some(Box::new(root.clone())));
        let retweet2 = make_post(402, "retweet 2", Some(Box::new(root.clone())));
        storage.save_post(&retweet1).await.unwrap();
        storage.save_post(&retweet2).await.unwrap();

        // Deep delete on root
        storage.delete_post(&paths, root.id, true).await.unwrap();

        // All posts should be gone
        assert!(storage.get_post(root.id).await.unwrap().is_none());
        assert!(storage.get_post(retweet1.id).await.unwrap().is_none());
        assert!(storage.get_post(retweet2.id).await.unwrap().is_none());
    }
}
