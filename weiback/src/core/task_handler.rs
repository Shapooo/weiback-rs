//! This module implements the high-level logic for all application tasks.
//!
//! The [`TaskHandler`] coordinates between the [`ApiClient`], [`Storage`], [`Exporter`],
//! and [`PostProcesser`] to fulfill requests such as:
//! - Backing up a user's entire post history.
//! - Synchronizing favorited posts.
//! - Exporting saved posts to HTML.
//! - Cleaning up redundant media or invalid avatars.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use futures::{
    pin_mut,
    stream::{self, StreamExt, TryStreamExt},
};
use tokio::{fs, time::sleep};
use tracing::{debug, error, info, warn};
use url::Url;

use super::post_processer::PostProcesser;
use super::task::{
    BackupFavoritesOptions, BackupUserPostsOptions, CleanupInvalidPostsOptions,
    CleanupPicturesOptions, DeletePostOptions, ExportJobOptions, PaginatedPostInfo, PostQuery,
    ResolutionPolicy, RetryFailedMediaOptions, TaskContext,
};
use super::task_manager::{TaskError, TaskErrorType};
use crate::emoji_map::EmojiMap;
use crate::error::{Error, Result};
use crate::exporter::Exporter;
use crate::html_generator::HTMLGenerator;
use crate::image_validator::{ImageStatus, ImageValidator};
use crate::media_downloader::{MAX_CONCURRENT_DOWNLOADS, MediaDownloader};
use crate::media_failure::{FailedMediaEntry, FailedMediaStore, MediaSpec};
use crate::models::{Picture, PictureMeta, User, Video};
use crate::storage::Storage;
use crate::utils::{make_page_name, pic_url_to_id};
use crate::{
    api::{ApiClient, ContainerType},
    storage::PictureInfo,
};

/// The primary executor for application tasks.
///
/// `TaskHandler` is responsible for fetching data from the API, processing it
/// (including media downloading), and managing its lifecycle within the local storage
/// and export systems.
#[derive(Debug, Clone)]
pub struct TaskHandler<A: ApiClient, S: Storage, E: Exporter, D: MediaDownloader> {
    api_client: A,
    storage: S,
    exporter: E,
    downloader: D,
    processer: PostProcesser<A, S, D>,
    html_generator: HTMLGenerator<A, S>,
}

impl<A: ApiClient, S: Storage, E: Exporter, D: MediaDownloader> TaskHandler<A, S, E, D> {
    /// Creates a new `TaskHandler` instance.
    pub fn new(api_client: A, storage: S, exporter: E, downloader: D) -> Result<Self> {
        let emoji_map = EmojiMap::new(api_client.clone());

        let processer = PostProcesser::new(storage.clone(), downloader.clone(), emoji_map.clone())?;

        let html_generator = HTMLGenerator::new(emoji_map, storage.clone());

        Ok(TaskHandler {
            api_client,
            storage,
            exporter,
            downloader,
            processer,
            html_generator,
        })
    }

    /// Retrieves a user from local storage by their UID.
    pub async fn get_user(&self, uid: i64) -> Result<Option<User>> {
        self.storage.get_user(uid).await
    }

    /// Searches for users in local storage by screen name prefix.
    pub async fn search_users_by_screen_name_prefix(&self, prefix: &str) -> Result<Vec<User>> {
        self.storage
            .search_users_by_screen_name_prefix(prefix)
            .await
    }

    /// Retrieves the binary data of a picture from storage.
    ///
    /// This method automatically handles resolution fallback by sorting available
    /// picture definitions.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `id` - The picture ID.
    #[tracing::instrument(skip(self, ctx), fields(pic_id = %id), level = "info")]
    pub async fn get_picture_blob(&self, ctx: Arc<TaskContext>, id: &str) -> Result<Option<Bytes>> {
        let mut infos = self.storage.get_pictures_by_id(id).await?;
        infos.sort_by(|a, b| match (&a.meta, &b.meta) {
            (
                PictureMeta::Attached { definition: da, .. },
                PictureMeta::Attached { definition: db, .. },
            ) => db.cmp(da),
            _ => std::cmp::Ordering::Equal,
        });

        for info in infos {
            if let Some(blob) = self
                .storage
                .get_picture_blob(ctx.storage_paths(), info.meta.url())
                .await?
            {
                return Ok(Some(blob));
            }
        }
        Ok(None)
    }

    /// 视频在本地的绝对路径（播放器用，避免把整段字节搬进内存）。
    pub async fn get_video_path(
        &self,
        ctx: Arc<TaskContext>,
        url: &str,
    ) -> Result<Option<PathBuf>> {
        let url = parse_video_url(url)?;
        self.storage.get_video_path(ctx.storage_paths(), &url).await
    }

    /// Persists user information to the database and downloads their high-definition avatar.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `user` - The user object to save.
    #[tracing::instrument(skip(self, ctx, user), fields(uid = user.id, screen_name = %user.screen_name), level = "info")]
    pub async fn save_user_info(&self, ctx: Arc<TaskContext>, user: &User) -> Result<()> {
        self.storage.save_user(user).await?;

        let avatar_url = user.avatar_hd.clone();

        if self
            .storage
            .picture_saved(ctx.storage_paths(), &avatar_url)
            .await?
        {
            return Ok(());
        }
        let user_id = user.id;
        let pic_meta = PictureMeta::avatar(avatar_url.as_str(), user_id)?;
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
                    storage.save_picture(ctx.storage_paths(), &pic).await?;
                    Ok(())
                })
            },
        );

        // Using task_id 0 as this is not a user-initiated task with progress tracking.
        let spec = MediaSpec::from_picture(&PictureMeta::avatar(avatar_url.as_str(), user_id)?);
        self.downloader.download_media(ctx, spec, callback).await?;

        Ok(())
    }

    /// Generic procedure for paginated backup tasks.
    ///
    /// Handles iteration, progress tracking, and intervals between requests.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `num_pages` - Number of pages to fetch.
    /// * `page_backup_fn` - An async closure that performs the actual backup of a single page.
    #[tracing::instrument(skip(self, ctx, page_backup_fn), fields(task_id = ctx.task_id))]
    async fn backup_procedure<F, Fut>(
        &self,
        ctx: Arc<TaskContext>,
        num_pages: u32,
        page_backup_fn: F,
    ) -> Result<()>
    where
        F: Fn(u32) -> Fut,
        Fut: Future<Output = Result<usize>>,
    {
        let task_interval = ctx.settings.backup_task_interval;

        let mut total_downloaded: usize = 0;
        let start = 1;
        let end = num_pages + start;
        debug!(
            "Backup task {} page range: {}..={}",
            ctx.task_id.unwrap(),
            start,
            num_pages
        );
        ctx.task_manager.update_progress(0, num_pages as u64)?;

        let mut processed = 0;
        for page in start..end {
            let result = page_backup_fn(page).await;

            match result {
                Ok(posts_sum) => {
                    total_downloaded += posts_sum;
                    info!(
                        "fetched {posts_sum} posts in {}th page ({}/{})",
                        page,
                        page - start + 1,
                        num_pages
                    );
                }
                Err(e) => {
                    ctx.task_manager.report_task_error(TaskError {
                        error_type: TaskErrorType::Other(format!("page {}", page)),
                        message: e.to_string(),
                    })?;
                }
            }
            processed += 1;
            ctx.task_manager
                .update_progress(processed, num_pages as u64)?;

            if page < num_pages {
                sleep(task_interval).await;
            }
        }
        info!(
            "Backup procedure for task {} finished. Fetched {} posts in total",
            ctx.task_id.unwrap(),
            total_downloaded
        );
        Ok(())
    }

    /// Backs up posts for a specific user.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `options` - Configuration for the backup (UID, range, type).
    #[tracing::instrument(skip(self, ctx), fields(uid = options.uid, pages = options.num_pages), level = "info")]
    pub(super) async fn backup_user(
        &self,
        ctx: Arc<TaskContext>,
        options: BackupUserPostsOptions,
    ) -> Result<()> {
        let uid = options.uid;
        let container_type = options.backup_type.into();

        self.backup_procedure(ctx.clone(), options.num_pages, |page| {
            self.backup_one_page(ctx.clone(), uid, page, container_type)
        })
        .await?;

        info!("Finished backing up user {uid} posts.");
        Ok(())
    }

    /// Fetches and processes a single page of posts for a user.
    #[tracing::instrument(skip(self, ctx), fields(uid, page))]
    async fn backup_one_page(
        &self,
        ctx: Arc<TaskContext>,
        uid: i64,
        page: u32,
        container_type: ContainerType,
    ) -> Result<usize> {
        let count = ctx.settings.posts_count;
        let posts = self
            .api_client
            .profile_statuses(uid, page, container_type, count)
            .await?;
        let result = posts.len();
        self.processer.process(ctx, posts).await?;
        Ok(result)
    }

    /// Backs up the current user's favorited posts.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `options` - Configuration for the backup (range).
    #[tracing::instrument(skip(self, ctx), fields(pages = options.num_pages), level = "info")]
    pub(super) async fn backup_favorites(
        &self,
        ctx: Arc<TaskContext>,
        options: BackupFavoritesOptions,
    ) -> Result<()> {
        self.backup_procedure(ctx.clone(), options.num_pages, |page| {
            self.backup_one_fav_page(ctx.clone(), page)
        })
        .await?;
        info!("Finished backing up favorites.");
        Ok(())
    }

    /// Fetches and processes a single page of favorite posts.
    async fn backup_one_fav_page(&self, ctx: Arc<TaskContext>, page: u32) -> Result<usize> {
        debug!(
            "Backing up favorites page {page}, task {}",
            ctx.task_id.unwrap()
        );
        let count = ctx.settings.posts_count;
        let posts = self.api_client.favorites(page, count).await?;
        let result = posts.len();
        let ids = posts.iter().map(|post| post.id).collect::<Vec<_>>();
        self.processer.process(ctx, posts).await?;

        // call mark_user_backed_up after all posts inserted, to ensure the post is in db
        for id in ids {
            self.storage.mark_post_favorited(id).await?;
        }
        Ok(result)
    }

    /// Unfavorites posts on Weibo that are currently present in local storage.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    #[tracing::instrument(skip(self, ctx), fields(task_id = ctx.task_id), level = "info")]
    pub(super) async fn unfavorite_posts(&self, ctx: Arc<TaskContext>) -> Result<()> {
        let task_interval = ctx.settings.other_task_interval;
        let ids = self.storage.get_posts_id_to_unfavorite().await?;
        let len = ids.len();
        info!("Found {len} posts to unfavorite");
        ctx.task_manager.update_progress(0, len as u64)?;

        let mut processed: u64 = 0;
        for (i, id) in ids.into_iter().enumerate() {
            let result = self.api_client.favorites_destroy(id).await;

            match result {
                Ok(_) => {
                    self.storage.mark_post_unfavorited(id).await?;
                    info!("Post {id} ({i}/{len})unfavorited successfully");
                }
                Err(e) => {
                    ctx.task_manager.report_task_error(TaskError {
                        error_type: TaskErrorType::Favorite(id),
                        message: e.to_string(),
                    })?;
                }
            }
            processed += 1;
            ctx.task_manager.update_progress(processed, len as u64)?;

            if i < len - 1 {
                tokio::time::sleep(task_interval).await;
            }
        }
        info!("Unfavorite posts task {} finished", ctx.task_id.unwrap());
        Ok(())
    }

    /// Exports posts from local storage to an external format (HTML).
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `options` - Export configuration (query filters, output directory).
    #[tracing::instrument(skip(self, ctx), fields(task_name = %options.output.task_name), level = "info")]
    pub async fn export_posts(
        &self,
        ctx: Arc<TaskContext>,
        options: ExportJobOptions,
    ) -> Result<()> {
        let posts_per_page = ctx.settings.posts_per_html;
        let mut query = options.query.clone();
        query.posts_per_page = posts_per_page;

        // Get total count for progress tracking
        let mut count_query = options.query.clone();
        count_query.posts_per_page = 1;
        count_query.page = 1;
        let total_items = self.storage.query_posts(count_query).await?.total_items;
        let total_pages = total_items.div_ceil(posts_per_page as u64);
        info!(
            "Exporting {} posts total, {} pages",
            total_items, total_pages
        );
        ctx.task_manager.update_progress(0, total_pages)?;

        let mut processed: u64 = 0;
        for page_index in 1.. {
            query.page = page_index;
            let local_posts = self.storage.query_posts(query.clone()).await?;
            if local_posts.posts.is_empty() {
                info!("No more posts to export. Exiting loop.");
                break;
            }

            let page_name = make_page_name(&options.output.task_name, page_index as i32);
            let html = self
                .html_generator
                .generate_html(ctx.clone(), local_posts.posts, &page_name)
                .await?;
            self.exporter
                .export_page(html, &page_name, &options.output.export_dir)
                .await?;

            processed += 1;
            if processed.is_multiple_of(10) {
                ctx.task_manager.update_progress(processed, total_pages)?;
            }
        }
        info!("Finished exporting from local");
        Ok(())
    }

    /// Queries local posts and enriches them with media/metadata.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `query` - Search and filter criteria.
    #[tracing::instrument(skip(self, _ctx), fields(query = ?query))]
    pub async fn query_posts(
        &self,
        _ctx: Arc<TaskContext>,
        query: PostQuery,
    ) -> Result<PaginatedPostInfo> {
        let paginated_posts = self.storage.query_posts(query).await?;
        let posts_info = stream::iter(paginated_posts.posts)
            .map(|post| self.processer.build_post_info(post))
            .buffered(5)
            .try_collect()
            .await?;

        Ok(PaginatedPostInfo {
            posts: posts_info,
            total_items: paginated_posts.total_items,
        })
    }

    /// Deletes a post from local storage.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `options` - The delete options including post id and deep/shallow mode.
    #[tracing::instrument(skip(self, ctx), level = "info")]
    pub async fn delete_post(
        &self,
        ctx: Arc<TaskContext>,
        options: DeletePostOptions,
    ) -> Result<()> {
        self.storage
            .delete_post(ctx.storage_paths(), options.id, options.deep)
            .await
    }

    /// Re-fetches a batch of posts from Weibo API and processes them.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `query` - The `PostQuery` to select posts to be re-backed up.
    #[tracing::instrument(skip(self, ctx), fields(query = ?query), level = "info")]
    pub(super) async fn rebackup_posts(
        &self,
        ctx: Arc<TaskContext>,
        query: PostQuery,
    ) -> Result<()> {
        let ids = self.storage.query_all_post_ids(query).await?;
        let total = ids.len();
        info!("Found {} posts to re-backup", total);
        ctx.task_manager.update_progress(0, total as u64)?;

        let task_interval = ctx.settings.backup_task_interval;
        let mut processed: u64 = 0;
        for (i, id) in ids.into_iter().enumerate() {
            let post_result = self.api_client.statuses_show(id).await;
            let process_result = match post_result {
                Ok(post) => self.processer.process(ctx.clone(), vec![post]).await,
                Err(e) => Err(e),
            };

            match process_result {
                Ok(_) => {
                    info!("re-backed up post {} ({}/{})", id, i + 1, total);
                }
                Err(e) => {
                    ctx.task_manager.report_task_error(TaskError {
                        error_type: TaskErrorType::Post(format!("rebackup post {}", id)),
                        message: e.to_string(),
                    })?;
                }
            }
            processed += 1;
            if processed.is_multiple_of(100) {
                ctx.task_manager.update_progress(processed, total as u64)?;
            }

            if i < total - 1 {
                sleep(task_interval).await;
            }
        }
        info!("Finished re-backing up posts.");
        Ok(())
    }

    /// Cleans up redundant picture files based on the specified resolution policy.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `options` - Cleanup configuration (Highest/Lowest resolution).
    #[tracing::instrument(skip(self, ctx), fields(policy = ?options.policy), level = "info")]
    pub(super) async fn cleanup_pictures(
        &self,
        ctx: Arc<TaskContext>,
        options: CleanupPicturesOptions,
    ) -> Result<()> {
        info!(
            "Starting cleanup pictures task with policy: {:?}",
            options.policy
        );
        let ids = self.storage.get_duplicate_pic_ids().await?;
        let total = ids.len() as u64;
        info!("Found {} duplicate picture IDs", total);
        ctx.task_manager.update_progress(0, total)?;

        let mut processed: u64 = 0;
        for id in ids {
            let mut pictures = self.storage.get_pictures_by_id(&id).await?;
            if pictures.len() <= 1 {
                processed += 1;
                continue;
            }

            // Sort by definition
            pictures.sort_by(|a, b| match (&a.meta, &b.meta) {
                (
                    PictureMeta::Attached { definition: da, .. },
                    PictureMeta::Attached { definition: db, .. },
                ) => match options.policy {
                    ResolutionPolicy::Highest => db.cmp(da), // Highest resolution first
                    ResolutionPolicy::Lowest => da.cmp(db),  // Lowest resolution first
                },
                _ => std::cmp::Ordering::Equal,
            });

            // Keep the first one, delete the rest
            for pic in pictures.into_iter().skip(1) {
                if let Err(e) = self
                    .storage
                    .delete_picture(ctx.storage_paths(), pic.meta.url())
                    .await
                {
                    ctx.task_manager.report_task_error(TaskError {
                        error_type: TaskErrorType::DownloadMedia(pic.meta.url().to_string()),
                        message: e.to_string(),
                    })?;
                }
            }

            processed += 1;
            if processed.is_multiple_of(100) {
                ctx.task_manager.update_progress(processed, total)?;
            }
        }
        info!("Finished cleanup pictures task");
        Ok(())
    }

    /// Identifies and removes invalid or outdated avatar files.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    #[tracing::instrument(skip(self, ctx), level = "info")]
    pub(super) async fn cleanup_outdated_avatars(&self, ctx: Arc<TaskContext>) -> Result<()> {
        info!("Starting cleanup invalid avatars task");
        let duplicate_uids = self.storage.get_users_with_duplicate_avatars().await?;
        let total = duplicate_uids.len() as u64;
        ctx.task_manager.update_progress(0, total)?;

        let users = self.storage.get_users_by_ids(&duplicate_uids).await?;
        let avatar_map: std::collections::HashMap<i64, String> = users
            .into_iter()
            .filter_map(|u| pic_url_to_id(&u.avatar_hd).ok().map(|id| (u.id, id)))
            .collect();

        let mut processed: u64 = 0;
        for user_id in duplicate_uids {
            let current_id = avatar_map.get(&user_id);
            if let Some(current_id) = current_id {
                let avatar_infos = self.storage.get_avatar_infos(user_id).await?;
                for info in avatar_infos {
                    let pic_id = match pic_url_to_id(info.meta.url()) {
                        Ok(id) => id,
                        Err(e) => {
                            error!("Failed to parse avatar URL: {}", e);
                            continue;
                        }
                    };
                    if pic_id != *current_id {
                        info!("Deleting invalid avatar: {} for user {}", pic_id, user_id);
                        if let Err(e) = self
                            .storage
                            .delete_picture(ctx.storage_paths(), info.meta.url())
                            .await
                        {
                            ctx.task_manager.report_task_error(TaskError {
                                error_type: TaskErrorType::DownloadMedia(
                                    info.meta.url().to_string(),
                                ),
                                message: e.to_string(),
                            })?;
                        }
                    }
                }
            }
            processed += 1;
            if processed.is_multiple_of(100) {
                ctx.task_manager.update_progress(processed, total)?;
            }
        }
        info!("Finished cleanup invalid avatars task");
        Ok(())
    }

    /// Cleans up invalid posts based on the specified options.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `options` - Cleanup configuration.
    #[tracing::instrument(skip(self, ctx), fields(clean_retweeted_invalid = options.clean_retweeted_invalid), level = "info")]
    pub(super) async fn cleanup_invalid_posts(
        &self,
        ctx: Arc<TaskContext>,
        options: CleanupInvalidPostsOptions,
    ) -> Result<()> {
        info!(
            "Starting cleanup invalid posts task with options: {:?}",
            options
        );
        let ids = self
            .storage
            .get_invalid_posts_ids(options.clean_retweeted_invalid)
            .await?;
        let total = ids.len() as u64;
        info!("Found {} invalid posts to clean up", total);
        ctx.task_manager.update_progress(0, total)?;

        let mut processed: u64 = 0;
        for id in ids {
            if let Err(e) = self
                .storage
                .delete_post(ctx.storage_paths(), id, true)
                .await
            {
                ctx.task_manager.report_task_error(TaskError {
                    error_type: TaskErrorType::Post(format!("delete post {}", id)),
                    message: e.to_string(),
                })?;
            }
            processed += 1;
            if processed.is_multiple_of(100) {
                ctx.task_manager.update_progress(processed, total)?;
            }
        }
        info!("Finished cleanup invalid posts task");
        Ok(())
    }

    /// Re-fetches a single post from Weibo API and processes it.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `id` - The post ID to refresh.
    #[tracing::instrument(skip(self, ctx), level = "info")]
    pub async fn rebackup_post(&self, ctx: Arc<TaskContext>, id: i64) -> Result<()> {
        let post = self.api_client.statuses_show(id).await?;
        self.processer.process(ctx, vec![post]).await
    }

    /// Scans all local posts and re-backups those that have missing images.
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    /// * `query` - Search criteria for posts to check.
    pub(super) async fn rebackup_missing_images(
        &self,
        ctx: Arc<TaskContext>,
        query: PostQuery,
    ) -> Result<()> {
        info!("Starting re-backup missing images task");
        let ids = self.storage.query_all_post_ids(query).await?;
        let total = ids.len();
        info!("Scanning {total} posts for missing images");
        ctx.task_manager.update_progress(0, total as u64)?;

        let task_interval = ctx.settings.backup_task_interval;
        let mut processed: u64 = 0;
        for (i, id) in ids.into_iter().enumerate() {
            let post_opt = self.storage.get_post(id).await?;
            let post = match post_opt {
                Some(p) => p,
                None => {
                    processed += 1;
                    warn!("Post {} not found, skipping ({}/{})", id, i + 1, total);
                    continue;
                }
            };

            let has_missing = match self
                .processer
                .is_any_image_missing(ctx.clone(), &post)
                .await
            {
                Ok(b) => b,
                Err(e) => {
                    error!("Failed to check missing images for post {}: {}", id, e);
                    ctx.task_manager.report_task_error(TaskError {
                        error_type: TaskErrorType::Post(format!("check images for post {}", id)),
                        message: e.to_string(),
                    })?;
                    info!("Scanned post {} ({}/{})", id, i + 1, total);
                    false
                }
            };

            if has_missing {
                info!("Post {id} has missing images, re-backing up...");
                let fetch_result = self.api_client.statuses_show(id).await;
                match fetch_result {
                    Ok(post) => {
                        if let Err(e) = self.processer.process(ctx.clone(), vec![post]).await {
                            ctx.task_manager.report_task_error(TaskError {
                                error_type: TaskErrorType::Post(format!("rebackup post {}", id)),
                                message: e.to_string(),
                            })?;
                        }
                        // Sleep between API calls to avoid rate limiting
                        sleep(task_interval).await;
                    }
                    Err(e) => {
                        ctx.task_manager.report_task_error(TaskError {
                            error_type: TaskErrorType::Post(format!("fetch post {}", id)),
                            message: e.to_string(),
                        })?;
                    }
                }
            }
            processed += 1;
            if processed.is_multiple_of(100) || has_missing {
                ctx.task_manager.update_progress(processed, total as u64)?;
            }
            info!("Scanned post {} ({}/{})", id, i + 1, total);
        }

        info!("Finished re-backup missing images task");
        Ok(())
    }

    // ================= failed media (manual download retries) =================

    /// Reads the persisted failed-media list (newest first).
    pub async fn list_failed_media(&self, ctx: &TaskContext) -> Result<Vec<FailedMediaEntry>> {
        FailedMediaStore::new(&ctx.paths.failed_media).list().await
    }

    /// Removes entries from the failed-media list.
    ///
    /// `urls = None` clears everything; `Some` drops only those keys.
    pub async fn clear_failed_media(
        &self,
        ctx: &TaskContext,
        urls: Option<Vec<String>>,
    ) -> Result<usize> {
        let store = FailedMediaStore::new(&ctx.paths.failed_media);
        match urls {
            Some(urls) => store.remove_many(&urls).await,
            None => store.clear().await,
        }
    }

    /// Retries media from the failed-media list.
    ///
    /// Each entry reuses the normal save path. Success removes the entry (the
    /// downloader worker's recorder does that); failure bumps its retry counter
    /// here, because only this task knows the download was a manual retry.
    ///
    /// Unlike backup (queue-and-forget), every entry is awaited, so the progress
    /// bar and the list state cannot drift apart.
    pub(super) async fn retry_failed_media(
        &self,
        ctx: Arc<TaskContext>,
        options: RetryFailedMediaOptions,
    ) -> Result<()> {
        let store = FailedMediaStore::new(&ctx.paths.failed_media);
        let all = store.list().await?;
        let entries: Vec<FailedMediaEntry> = match options.urls {
            Some(urls) if !urls.is_empty() => all
                .into_iter()
                .filter(|entry| urls.contains(&entry.url))
                .collect(),
            _ => all,
        };
        let total = entries.len() as u64;
        info!("Retrying {total} failed media item(s)");
        ctx.task_manager.update_progress(0, total)?;
        if total == 0 {
            return Ok(());
        }

        let done = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(AtomicU64::new(0));
        stream::iter(entries)
            .map(Ok::<_, Error>)
            .try_for_each_concurrent(MAX_CONCURRENT_DOWNLOADS, |entry| {
                let ctx = ctx.clone();
                let store = store.clone();
                let done = done.clone();
                let failed = failed.clone();
                async move {
                    if !self.retry_one(ctx.clone(), &store, &entry).await {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                    let processed = done.fetch_add(1, Ordering::Relaxed) + 1;
                    ctx.task_manager.update_progress(processed, total)?;
                    Ok(())
                }
            })
            .await?;

        let failed = failed.load(Ordering::Relaxed);
        info!(
            "Retried {total} failed media: {} recovered, {failed} still failing",
            total.saturating_sub(failed)
        );
        Ok(())
    }

    /// Retries one entry; returns whether it is no longer failed.
    async fn retry_one(
        &self,
        ctx: Arc<TaskContext>,
        store: &FailedMediaStore,
        entry: &FailedMediaEntry,
    ) -> bool {
        let spec = match entry.to_spec() {
            Ok(spec) => spec,
            Err(e) => {
                // Unparsable entries can never succeed; drop them rather than
                // leaving them stuck in the list forever.
                warn!("drop unparsable failed media {}: {e}", entry.url);
                let _ = store.remove(&entry.url).await;
                return false;
            }
        };

        // The file may already be on disk (saved earlier, list never cleaned up):
        // count that as recovered instead of downloading it again.
        let already_saved = match &spec {
            MediaSpec::Picture(meta) => {
                self.storage
                    .picture_saved(ctx.storage_paths(), meta.url())
                    .await
            }
            MediaSpec::Video(meta) => {
                self.storage
                    .video_saved(ctx.storage_paths(), meta.url())
                    .await
            }
        };
        if already_saved.unwrap_or(false) {
            let _ = store.remove(&entry.url).await;
            return true;
        }

        let storage = self.storage.clone();
        let save_spec = spec.clone();
        let callback = Box::new(
            move |ctx: Arc<TaskContext>,
                  blob: Bytes|
                  -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
                Box::pin(async move {
                    match save_spec {
                        MediaSpec::Picture(meta) => {
                            storage
                                .save_picture(ctx.storage_paths(), &Picture { meta, blob })
                                .await
                        }
                        MediaSpec::Video(meta) => {
                            storage
                                .save_video(ctx.storage_paths(), &Video { meta, blob })
                                .await
                        }
                    }
                })
            },
        );

        match self
            .downloader
            .download_media_with_result(ctx, spec.clone(), callback)
            .await
        {
            Ok(()) => true,
            Err(e) => {
                // The worker already recorded this failure but without bumping the
                // counter (it cannot tell a retry from a first attempt), so record
                // it once more as a retry to keep `attempts` meaningful.
                if let Err(e) = store.record_failure(&spec, &e.to_string(), true).await {
                    warn!("update failed media {} failed: {e}", entry.url);
                }
                false
            }
        }
    }

    /// Cleans up invalid pictures (e.g., "image deleted" placeholders) from local storage.
    ///
    /// This function:
    /// 1. Loads pictures in batches from the database
    /// 2. Checks file size - if > 15kB, skips (can't be invalid placeholder)
    /// 3. If <= 15kB, tries to parse the image - if can't parse, it's invalid
    /// 4. Otherwise, uses ImageValidator to check if it's invalid
    /// 5. Deletes invalid images from both filesystem and database
    ///
    /// # Arguments
    /// * `ctx` - The task context.
    pub(super) async fn cleanup_invalid_pictures(&self, ctx: Arc<TaskContext>) -> Result<()> {
        info!("Starting cleanup invalid pictures task");

        // Get total count first for progress tracking
        let total = self.storage.count_pictures().await?;
        info!("Found {} pictures to check", total);
        ctx.task_manager.update_progress(0, total)?;
        let mut processed: u64 = 0;

        let mut deleted_count: u64 = 0;
        let storage = self.storage.clone();

        // Use the lazy stream to iterate over pictures
        let picture_stream = storage.get_all_pictures();
        pin_mut!(picture_stream);
        while let Some(pic_info_result) = picture_stream.next().await {
            // Process the picture, report error but continue if failed
            let deleted = self
                .process_picture_for_cleanup(ctx.clone(), pic_info_result)
                .await?;

            if deleted {
                deleted_count += 1;
            }
            processed += 1;
            if processed.is_multiple_of(200) {
                ctx.task_manager.update_progress(processed, total)?;
            }
        }

        info!(
            "Finished cleanup invalid pictures task. Processed: {}, Deleted: {}",
            total, deleted_count
        );
        Ok(())
    }

    /// Processes a single picture for cleanup, checking if it's invalid and deleting if so.
    ///
    /// Returns `Ok(true)` if the picture was deleted, `Ok(false)` if it was kept
    /// or skipped. Per-picture read/metadata/delete failures are reported as
    /// non-fatal task errors so one bad file never aborts the cleanup task.
    async fn process_picture_for_cleanup(
        &self,
        ctx: Arc<TaskContext>,
        pic_info_result: Result<PictureInfo>,
    ) -> Result<bool> {
        const MAX_FILE_SIZE: u64 = 15 * 1024; // 15kB

        let pic_info = match pic_info_result {
            Ok(info) => info,
            Err(e) => {
                ctx.task_manager.report_task_error(TaskError {
                    error_type: TaskErrorType::Other("read picture for cleanup".to_string()),
                    message: e.to_string(),
                })?;
                return Ok(false);
            }
        };
        let url = pic_info.meta.url();
        let picture_path = ctx.paths.storage.pictures.clone();
        let file_path = picture_path.join(&pic_info.path);

        // Check if file exists
        let metadata = match fs::metadata(&file_path).await {
            Ok(metadata) => metadata,
            Err(e) => {
                ctx.task_manager.report_task_error(TaskError {
                    error_type: TaskErrorType::DownloadMedia(url.to_string()),
                    message: e.to_string(),
                })?;
                return Ok(false);
            }
        };
        let file_size = metadata.len();

        // Step 1: If file > 15kB, skip (can't be invalid placeholder)
        if file_size > MAX_FILE_SIZE {
            return Ok(false);
        }

        // Step 2: Read the file
        let data = match fs::read(&file_path).await {
            Ok(data) => data,
            Err(e) => {
                ctx.task_manager.report_task_error(TaskError {
                    error_type: TaskErrorType::DownloadMedia(url.to_string()),
                    message: e.to_string(),
                })?;
                return Ok(false);
            }
        };

        // Step 3: Decode and check if the image is invalid (censored or unparseable)
        let status = ImageValidator::is_invalid_weibo_image(&data);

        if status.is_invalid() {
            let reason = match status {
                ImageStatus::Censored => "censored (placeholder)",
                ImageStatus::Unparseable => "unparseable",
                ImageStatus::Valid => unreachable!(),
            };
            info!("Image is {}: {}", reason, file_path.display());

            if let Err(e) = self
                .storage
                .delete_picture_by_url(ctx.storage_paths(), url)
                .await
            {
                ctx.task_manager.report_task_error(TaskError {
                    error_type: TaskErrorType::DownloadMedia(url.to_string()),
                    message: e.to_string(),
                })?;
                return Ok(false);
            }

            return Ok(true);
        }

        Ok(false)
    }
}

/// 解析视频 URL，统一错误话术。
fn parse_video_url(url: &str) -> Result<Url> {
    Url::parse(url).map_err(|e| {
        error!("Failed to parse video URL: {}", e);
        Error::FormatError(format!("Invalid video URL: {}", url))
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use bytes::Bytes;
    use chrono::DateTime;
    use url::Url;

    use super::*;
    use crate::{
        api::ContainerType,
        core::task::{BackupType, ExportOutputConfig},
        error::Error,
        media_failure::FailedMediaStore,
        mock::{ApiCall, TestHarness},
        models::{PicInfoItem, PictureDefinition, Post},
        utils::pic_url_to_path_str,
    };

    fn make_post(id: i64, text: &str) -> Post {
        Post {
            id,
            idstr: id.to_string(),
            mblogid: format!("m{id}"),
            text: text.to_string(),
            created_at: DateTime::parse_from_rfc3339("2024-01-01T00:00:00+00:00").unwrap(),
            ..Default::default()
        }
    }

    fn test_user(id: i64) -> User {
        User {
            avatar_hd: Url::parse(&format!("https://wx.example.com/avatar/curr_{id}.jpg")).unwrap(),
            avatar_large: Url::parse(&format!("https://wx.example.com/avatar/large_{id}.jpg"))
                .unwrap(),
            domain: String::new(),
            following: false,
            follow_me: false,
            id,
            profile_image_url: Url::parse(&format!("https://wx.example.com/profile/{id}.jpg"))
                .unwrap(),
            screen_name: format!("user_{id}"),
        }
    }

    fn post_with_user(id: i64, text: &str, uid: i64) -> Post {
        let mut post = make_post(id, text);
        post.user = Some(test_user(uid));
        post
    }

    fn pic_url(id: &str) -> Url {
        Url::parse(&format!("https://wx.example.com/large/{id}.jpg")).unwrap()
    }

    fn def_pic_url(id: &str, definition: &str) -> Url {
        Url::parse(&format!("https://wx.example.com/{definition}/{id}.jpg")).unwrap()
    }

    fn pic_info(id: &str) -> PicInfoItem {
        let url = |definition: &str| format!("https://wx.example.com/{definition}/{id}.jpg");
        serde_json::from_value(serde_json::json!({
            "bmiddle": {"url": url("bmiddle"), "width": 100, "height": 100},
            "large": {"url": url("large"), "width": 100, "height": 100},
            "largest": {"url": url("largest"), "width": 100, "height": 100},
            "mw2000": {"url": url("mw2000"), "width": 100, "height": 100},
            "original": {"url": url("original"), "width": 100, "height": 100},
            "thumbnail": {"url": url("thumbnail"), "width": 100, "height": 100},
            "pic_id": id,
            "type": "pic",
        }))
        .unwrap()
    }

    fn livephoto_pic_info(id: &str, video_url: &str) -> PicInfoItem {
        let url = |definition: &str| format!("https://wx.example.com/{definition}/{id}.jpg");
        serde_json::from_value(serde_json::json!({
            "bmiddle": {"url": url("bmiddle"), "width": 100, "height": 100},
            "large": {"url": url("large"), "width": 100, "height": 100},
            "largest": {"url": url("largest"), "width": 100, "height": 100},
            "mw2000": {"url": url("mw2000"), "width": 100, "height": 100},
            "original": {"url": url("original"), "width": 100, "height": 100},
            "thumbnail": {"url": url("thumbnail"), "width": 100, "height": 100},
            "pic_id": id,
            "type": "livephoto",
            "video": video_url,
        }))
        .unwrap()
    }

    fn add_pictures(mut post: Post, pic_ids: &[&str]) -> Post {
        post.pic_ids = Some(pic_ids.iter().map(|id| id.to_string()).collect());
        post.pic_infos = Some(
            pic_ids
                .iter()
                .map(|id| (id.to_string(), pic_info(id)))
                .collect(),
        );
        post.pic_num = Some(pic_ids.len() as i64);
        post
    }

    fn all_posts_query() -> PostQuery {
        PostQuery {
            user_id: None,
            start_date: None,
            end_date: None,
            search_term: None,
            is_favorited: false,
            reverse_order: false,
            page: 1,
            posts_per_page: 100,
        }
    }

    async fn presave_avatar(h: &TestHarness, user: &User) {
        let pic = Picture {
            meta: PictureMeta::avatar(user.avatar_hd.as_str(), user.id).unwrap(),
            blob: Bytes::from_static(b"avatar"),
        };
        h.storage
            .save_picture(&h.paths.storage, &pic)
            .await
            .unwrap();
    }

    async fn save_picture_bytes(h: &TestHarness, meta: PictureMeta, blob: &'static [u8]) {
        let pic = Picture {
            meta,
            blob: Bytes::from_static(blob),
        };
        h.storage
            .save_picture(&h.paths.storage, &pic)
            .await
            .unwrap();
    }

    fn script_picture(h: &TestHarness, id: &str, data: &'static [u8]) {
        h.downloader
            .add_response(pic_url(id), Ok(Bytes::from_static(data)));
    }

    fn disk_picture_path(h: &TestHarness, url: &Url) -> std::path::PathBuf {
        h.paths.storage.pictures.join(pic_url_to_path_str(url))
    }

    fn task_progress(h: &TestHarness) -> (u64, u64) {
        let task = h.task_manager.get_current().unwrap().unwrap();
        (task.progress, task.total)
    }

    #[tokio::test]
    async fn backup_user_saves_pages_posts_media_and_progress() {
        let h = TestHarness::new().await;
        let user = test_user(1000);
        presave_avatar(&h, &user).await;

        let inner = add_pictures(make_post(100, "retweeted original"), &["pic_a"]);
        let mut outer = make_post(101, "outer retweet");
        outer.user = Some(user);
        outer.retweeted_status = Some(Box::new(inner));

        h.api.script_profile_statuses_ok(42, 1, vec![outer]);
        h.api
            .script_profile_statuses_ok(42, 2, vec![make_post(103, "page two post")]);
        script_picture(&h, "pic_a", b"img-a");

        h.handler
            .backup_user(
                h.ctx.clone(),
                BackupUserPostsOptions {
                    num_pages: 2,
                    uid: 42,
                    backup_type: BackupType::Original,
                },
            )
            .await
            .unwrap();

        let profile_calls: Vec<_> = h
            .api
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                ApiCall::ProfileStatuses {
                    uid: 42,
                    page,
                    container_type,
                    count,
                } => Some((page, container_type, count)),
                _ => None,
            })
            .collect();
        assert_eq!(
            profile_calls,
            vec![
                (1, ContainerType::Original, 20),
                (2, ContainerType::Original, 20),
            ]
        );

        let fetched_outer = h.storage.get_post(101).await.unwrap().unwrap();
        assert_eq!(fetched_outer.text, "outer retweet");
        assert_eq!(
            fetched_outer.retweeted_status.as_ref().map(|post| post.id),
            Some(100)
        );
        assert!(h.storage.get_post(100).await.unwrap().is_some());
        assert_eq!(
            h.storage.get_post(103).await.unwrap().unwrap().text,
            "page two post"
        );
        assert!(h.storage.get_user(1000).await.unwrap().is_some());

        let url = pic_url("pic_a");
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &url)
                .await
                .unwrap()
        );
        let saved_path = h
            .storage
            .get_picture_path(&h.paths.storage, &url)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tokio::fs::read(saved_path).await.unwrap(), b"img-a");
        assert_eq!(
            h.storage.get_pictures_by_id("pic_a").await.unwrap().len(),
            1
        );

        assert_eq!(task_progress(&h), (2, 2));
        assert!(
            h.task_manager
                .get_and_clear_task_errors()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn backup_user_records_page_error_and_continues() {
        let h = TestHarness::new().await;
        h.api.script_profile_statuses_err(7, 1, "page one boom");
        h.api
            .script_profile_statuses_ok(7, 2, vec![make_post(111, "page2 ok")]);

        h.handler
            .backup_user(
                h.ctx.clone(),
                BackupUserPostsOptions {
                    num_pages: 2,
                    uid: 7,
                    backup_type: BackupType::Normal,
                },
            )
            .await
            .unwrap();

        let pages: Vec<_> = h
            .api
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                ApiCall::ProfileStatuses { page, .. } => Some(page),
                _ => None,
            })
            .collect();
        assert_eq!(pages, vec![1, 2]);
        assert_eq!(
            h.storage.get_post(111).await.unwrap().unwrap().text,
            "page2 ok"
        );

        let errors = h.task_manager.get_and_clear_task_errors().unwrap();
        assert_eq!(errors.len(), 1);
        match &errors[0].error_type {
            TaskErrorType::Other(label) => assert_eq!(label, "page 1"),
            other => panic!("unexpected error type: {other:?}"),
        }
        assert!(errors[0].message.contains("page one boom"));
        assert_eq!(task_progress(&h), (2, 2));
    }

    #[tokio::test]
    async fn backup_favorites_marks_posts_favorited_and_saves_media() {
        let h = TestHarness::new().await;
        let page_one = vec![add_pictures(make_post(201, "fav one"), &["fav_pic"])];
        h.api.script_favorites_ok(1, page_one);
        h.api
            .script_favorites_ok(2, vec![make_post(202, "fav two")]);
        script_picture(&h, "fav_pic", b"fav-img");

        h.handler
            .backup_favorites(h.ctx.clone(), BackupFavoritesOptions { num_pages: 2 })
            .await
            .unwrap();

        let favorite_calls: Vec<_> = h
            .api
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                ApiCall::Favorites { page, count } => Some((page, count)),
                _ => None,
            })
            .collect();
        assert_eq!(favorite_calls, vec![(1, 20), (2, 20)]);
        assert_eq!(
            h.storage.get_post(201).await.unwrap().unwrap().text,
            "fav one"
        );
        assert_eq!(
            h.storage.get_post(202).await.unwrap().unwrap().text,
            "fav two"
        );

        let mut ids = h.storage.get_posts_id_to_unfavorite().await.unwrap();
        ids.sort_unstable();
        assert_eq!(ids, vec![201, 202]);
        let query = PostQuery {
            is_favorited: true,
            posts_per_page: 10,
            ..all_posts_query()
        };
        assert_eq!(h.storage.query_posts(query).await.unwrap().total_items, 2);

        let url = pic_url("fav_pic");
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &url)
                .await
                .unwrap()
        );
        let path = h
            .storage
            .get_picture_path(&h.paths.storage, &url)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tokio::fs::read(path).await.unwrap(), b"fav-img");

        assert_eq!(task_progress(&h), (2, 2));
        assert!(
            h.task_manager
                .get_and_clear_task_errors()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn backup_favorites_records_page_error_and_continues() {
        let h = TestHarness::new().await;
        h.api.script_favorites_err(1, "favorites page boom");
        h.api
            .script_favorites_ok(2, vec![make_post(212, "fav page 2")]);

        h.handler
            .backup_favorites(h.ctx.clone(), BackupFavoritesOptions { num_pages: 2 })
            .await
            .unwrap();

        assert_eq!(
            h.storage.get_post(212).await.unwrap().unwrap().text,
            "fav page 2"
        );
        let errors = h.task_manager.get_and_clear_task_errors().unwrap();
        assert_eq!(errors.len(), 1);
        match &errors[0].error_type {
            TaskErrorType::Other(label) => assert_eq!(label, "page 1"),
            other => panic!("unexpected error type: {other:?}"),
        }
        assert!(errors[0].message.contains("favorites page boom"));
        assert_eq!(task_progress(&h), (2, 2));
    }

    #[tokio::test]
    async fn unfavorite_posts_marks_only_successful_and_records_errors() {
        let h = TestHarness::new().await;
        for id in [301, 302] {
            let mut post = make_post(id, "favorite");
            post.favorited = true;
            h.storage.save_post(&post).await.unwrap();
        }
        h.api.script_favorites_destroy_ok(301);
        h.api.script_favorites_destroy_err(302, "destroy failed");

        h.handler.unfavorite_posts(h.ctx.clone()).await.unwrap();

        let mut destroy_calls: Vec<_> = h
            .api
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                ApiCall::FavoritesDestroy { id } => Some(id),
                _ => None,
            })
            .collect();
        destroy_calls.sort_unstable();
        assert_eq!(destroy_calls, vec![301, 302]);

        assert_eq!(
            h.storage.get_posts_id_to_unfavorite().await.unwrap(),
            vec![302]
        );
        let errors = h.task_manager.get_and_clear_task_errors().unwrap();
        assert_eq!(errors.len(), 1);
        match &errors[0].error_type {
            TaskErrorType::Favorite(id) => assert_eq!(*id, 302),
            other => panic!("unexpected error type: {other:?}"),
        }
        assert!(errors[0].message.contains("destroy failed"));
        assert_eq!(task_progress(&h), (2, 2));
    }

    #[tokio::test]
    async fn rebackup_posts_updates_posts_and_continues_after_api_error() {
        let h = TestHarness::new().await;
        h.storage
            .save_post(&make_post(401, "old 401"))
            .await
            .unwrap();
        h.storage
            .save_post(&make_post(402, "old 402"))
            .await
            .unwrap();

        let user = test_user(41);
        presave_avatar(&h, &user).await;
        let mut updated = make_post(401, "new 401");
        updated.user = Some(user);
        h.api.script_statuses_show_ok(401, updated);
        h.api.script_statuses_show_err(402, "show failed");

        h.handler
            .rebackup_posts(h.ctx.clone(), all_posts_query())
            .await
            .unwrap();

        let mut called_ids: Vec<_> = h
            .api
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                ApiCall::StatusesShow { id } => Some(id),
                _ => None,
            })
            .collect();
        called_ids.sort_unstable();
        assert_eq!(called_ids, vec![401, 402]);
        assert_eq!(
            h.storage.get_post(401).await.unwrap().unwrap().text,
            "new 401"
        );
        assert_eq!(
            h.storage.get_post(402).await.unwrap().unwrap().text,
            "old 402"
        );

        let errors = h.task_manager.get_and_clear_task_errors().unwrap();
        assert_eq!(errors.len(), 1);
        match &errors[0].error_type {
            TaskErrorType::Post(label) => assert_eq!(label, "rebackup post 402"),
            other => panic!("unexpected error type: {other:?}"),
        }
        assert!(errors[0].message.contains("show failed"));
    }

    #[tokio::test]
    async fn rebackup_missing_images_refetches_only_posts_with_missing_media() {
        let h = TestHarness::new().await;

        // Missing picture.
        let missing_post = add_pictures(make_post(501, "old missing pic"), &["missing_pic"]);
        h.storage.save_post(&missing_post).await.unwrap();

        // Complete picture.
        let complete_post = add_pictures(make_post(502, "old complete"), &["complete_pic"]);
        h.storage.save_post(&complete_post).await.unwrap();
        save_picture_bytes(
            &h,
            PictureMeta::attached(
                pic_url("complete_pic").as_str(),
                502,
                PictureDefinition::Large,
            )
            .unwrap(),
            b"complete",
        )
        .await;

        // Picture present, but the livephoto video is missing.
        let mut live_post = make_post(503, "old live");
        live_post.pic_ids = Some(vec!["live_pic".to_string()]);
        live_post.pic_infos = Some(HashMap::from([(
            "live_pic".to_string(),
            livephoto_pic_info("live_pic", "https://wx.example.com/video/live.mov"),
        )]));
        live_post.pic_num = Some(1);
        h.storage.save_post(&live_post).await.unwrap();
        save_picture_bytes(
            &h,
            PictureMeta::attached(pic_url("live_pic").as_str(), 503, PictureDefinition::Large)
                .unwrap(),
            b"live",
        )
        .await;

        for (id, uid) in [(501, 51), (503, 53)] {
            let user = test_user(uid);
            presave_avatar(&h, &user).await;
            let mut updated = make_post(id, &format!("new {id}"));
            updated.user = Some(user);
            h.api.script_statuses_show_ok(id, updated);
        }

        h.handler
            .rebackup_missing_images(h.ctx.clone(), all_posts_query())
            .await
            .unwrap();

        let mut called_ids: Vec<_> = h
            .api
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                ApiCall::StatusesShow { id } => Some(id),
                _ => None,
            })
            .collect();
        called_ids.sort_unstable();
        assert_eq!(called_ids, vec![501, 503]);
        assert_eq!(
            h.storage.get_post(501).await.unwrap().unwrap().text,
            "new 501"
        );
        assert_eq!(
            h.storage.get_post(502).await.unwrap().unwrap().text,
            "old complete"
        );
        assert_eq!(
            h.storage.get_post(503).await.unwrap().unwrap().text,
            "new 503"
        );
        assert_eq!(task_progress(&h), (3, 3));
        assert!(
            h.task_manager
                .get_and_clear_task_errors()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn cleanup_pictures_highest_keeps_highest_resolution() {
        let h = TestHarness::new().await;
        let low_url = def_pic_url("dup_pic", "thumbnail");
        let high_url = def_pic_url("dup_pic", "large");
        save_picture_bytes(
            &h,
            PictureMeta::attached(low_url.as_str(), 1, PictureDefinition::Thumbnail).unwrap(),
            b"low",
        )
        .await;
        save_picture_bytes(
            &h,
            PictureMeta::attached(high_url.as_str(), 1, PictureDefinition::Large).unwrap(),
            b"high",
        )
        .await;

        h.handler
            .cleanup_pictures(
                h.ctx.clone(),
                CleanupPicturesOptions {
                    policy: ResolutionPolicy::Highest,
                },
            )
            .await
            .unwrap();

        let remaining = h.storage.get_pictures_by_id("dup_pic").await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].meta.url(), &high_url);
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &high_url)
                .await
                .unwrap()
        );
        assert!(
            !h.storage
                .picture_saved(&h.paths.storage, &low_url)
                .await
                .unwrap()
        );
        assert!(disk_picture_path(&h, &high_url).exists());
        assert!(!disk_picture_path(&h, &low_url).exists());
    }

    #[tokio::test]
    async fn cleanup_pictures_lowest_keeps_lowest_resolution() {
        let h = TestHarness::new().await;
        let low_url = def_pic_url("dup_pic", "thumbnail");
        let high_url = def_pic_url("dup_pic", "large");
        save_picture_bytes(
            &h,
            PictureMeta::attached(low_url.as_str(), 1, PictureDefinition::Thumbnail).unwrap(),
            b"low",
        )
        .await;
        save_picture_bytes(
            &h,
            PictureMeta::attached(high_url.as_str(), 1, PictureDefinition::Large).unwrap(),
            b"high",
        )
        .await;

        h.handler
            .cleanup_pictures(
                h.ctx.clone(),
                CleanupPicturesOptions {
                    policy: ResolutionPolicy::Lowest,
                },
            )
            .await
            .unwrap();

        let remaining = h.storage.get_pictures_by_id("dup_pic").await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].meta.url(), &low_url);
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &low_url)
                .await
                .unwrap()
        );
        assert!(
            !h.storage
                .picture_saved(&h.paths.storage, &high_url)
                .await
                .unwrap()
        );
        assert!(disk_picture_path(&h, &low_url).exists());
        assert!(!disk_picture_path(&h, &high_url).exists());
    }

    #[tokio::test]
    async fn cleanup_outdated_avatars_keeps_current_and_removes_old() {
        let h = TestHarness::new().await;
        let user1 = test_user(701);
        let user2 = test_user(702);
        h.storage.save_user(&user1).await.unwrap();
        h.storage.save_user(&user2).await.unwrap();

        let old_url = Url::parse("https://wx.example.com/avatar/old_701.jpg").unwrap();
        save_picture_bytes(
            &h,
            PictureMeta::avatar(user1.avatar_hd.as_str(), user1.id).unwrap(),
            b"current",
        )
        .await;
        save_picture_bytes(
            &h,
            PictureMeta::avatar(old_url.as_str(), user1.id).unwrap(),
            b"old",
        )
        .await;
        save_picture_bytes(
            &h,
            PictureMeta::avatar(user2.avatar_hd.as_str(), user2.id).unwrap(),
            b"only",
        )
        .await;

        h.handler
            .cleanup_outdated_avatars(h.ctx.clone())
            .await
            .unwrap();

        let user1_avatars = h.storage.get_avatar_infos(user1.id).await.unwrap();
        assert_eq!(user1_avatars.len(), 1);
        assert_eq!(user1_avatars[0].meta.url(), &user1.avatar_hd);
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &user1.avatar_hd)
                .await
                .unwrap()
        );
        assert!(
            !h.storage
                .picture_saved(&h.paths.storage, &old_url)
                .await
                .unwrap()
        );
        assert!(disk_picture_path(&h, &user1.avatar_hd).exists());
        assert!(!disk_picture_path(&h, &old_url).exists());

        let user2_avatars = h.storage.get_avatar_infos(user2.id).await.unwrap();
        assert_eq!(user2_avatars.len(), 1);
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &user2.avatar_hd)
                .await
                .unwrap()
        );
        assert!(disk_picture_path(&h, &user2.avatar_hd).exists());
    }

    #[tokio::test]
    async fn cleanup_invalid_posts_respects_clean_retweeted_invalid() {
        let h = TestHarness::new().await;
        let root = add_pictures(make_post(801, "invalid root"), &["root_pic"]);
        let mut outer = post_with_user(802, "outer", 802);
        outer.retweeted_status = Some(Box::new(root.clone()));

        h.storage.save_post(&root).await.unwrap();
        h.storage.save_post(&outer).await.unwrap();
        save_picture_bytes(
            &h,
            PictureMeta::attached(pic_url("root_pic").as_str(), 801, PictureDefinition::Large)
                .unwrap(),
            b"root",
        )
        .await;
        save_picture_bytes(
            &h,
            PictureMeta::attached(pic_url("outer_pic").as_str(), 802, PictureDefinition::Large)
                .unwrap(),
            b"outer",
        )
        .await;
        let root_pic = pic_url("root_pic");
        let outer_pic = pic_url("outer_pic");
        let root_file = disk_picture_path(&h, &root_pic);
        let outer_file = disk_picture_path(&h, &outer_pic);

        // Without cleaning retweeted-invalid, the retweeted root is excluded and
        // the valid outer post is untouched.
        h.handler
            .cleanup_invalid_posts(
                h.ctx.clone(),
                CleanupInvalidPostsOptions {
                    clean_retweeted_invalid: false,
                },
            )
            .await
            .unwrap();
        assert!(h.storage.get_post(801).await.unwrap().is_some());
        assert!(h.storage.get_post(802).await.unwrap().is_some());
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &root_pic)
                .await
                .unwrap()
        );
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &outer_pic)
                .await
                .unwrap()
        );

        // Cleaning retweeted-invalid deletes the root and all its retweets plus media.
        h.handler
            .cleanup_invalid_posts(
                h.ctx.clone(),
                CleanupInvalidPostsOptions {
                    clean_retweeted_invalid: true,
                },
            )
            .await
            .unwrap();
        assert!(h.storage.get_post(801).await.unwrap().is_none());
        assert!(h.storage.get_post(802).await.unwrap().is_none());
        assert!(
            h.storage
                .get_pictures_by_id("root_pic")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            h.storage
                .get_pictures_by_id("outer_pic")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!root_file.exists());
        assert!(!outer_file.exists());
        assert!(
            h.task_manager
                .get_and_clear_task_errors()
                .unwrap()
                .is_empty()
        );
    }

    fn valid_png_bytes() -> Bytes {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        Bytes::from(cursor.into_inner())
    }

    #[tokio::test]
    async fn cleanup_invalid_pictures_skips_large_removes_corrupt_and_keeps_valid() {
        let h = TestHarness::new().await;

        let valid_url = Url::parse("https://wx.example.com/other/valid_small.png").unwrap();
        let corrupt_url = Url::parse("https://wx.example.com/other/corrupt.png").unwrap();
        let large_url = Url::parse("https://wx.example.com/other/large.png").unwrap();
        let missing_url = Url::parse("https://wx.example.com/other/missing.png").unwrap();

        let valid_blob = valid_png_bytes();
        assert!(valid_blob.len() <= 15 * 1024);
        let valid_pic = Picture {
            meta: PictureMeta::other(valid_url.as_str()).unwrap(),
            blob: valid_blob.clone(),
        };
        h.storage
            .save_picture(&h.paths.storage, &valid_pic)
            .await
            .unwrap();

        save_picture_bytes(
            &h,
            PictureMeta::other(corrupt_url.as_str()).unwrap(),
            b"not an image",
        )
        .await;

        let large_blob = Bytes::from(vec![0u8; 16 * 1024]);
        let large_pic = Picture {
            meta: PictureMeta::other(large_url.as_str()).unwrap(),
            blob: large_blob,
        };
        h.storage
            .save_picture(&h.paths.storage, &large_pic)
            .await
            .unwrap();

        save_picture_bytes(
            &h,
            PictureMeta::other(missing_url.as_str()).unwrap(),
            b"to be removed",
        )
        .await;
        let missing_path = disk_picture_path(&h, &missing_url);
        assert!(missing_path.exists());
        tokio::fs::remove_file(&missing_path).await.unwrap();

        h.handler
            .cleanup_invalid_pictures(h.ctx.clone())
            .await
            .unwrap();

        assert!(
            !h.storage
                .picture_saved(&h.paths.storage, &corrupt_url)
                .await
                .unwrap()
        );
        assert!(
            h.storage
                .get_pictures_by_id("corrupt")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!disk_picture_path(&h, &corrupt_url).exists());

        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &valid_url)
                .await
                .unwrap()
        );
        let valid_path = h
            .storage
            .get_picture_path(&h.paths.storage, &valid_url)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tokio::fs::read(valid_path).await.unwrap(), valid_blob);

        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &large_url)
                .await
                .unwrap()
        );
        // Missing file errors are reported per picture and do not abort the task.
        assert!(
            !h.storage
                .get_pictures_by_id("missing")
                .await
                .unwrap()
                .is_empty()
        );
        let errors = h.task_manager.get_and_clear_task_errors().unwrap();
        assert_eq!(errors.len(), 1);
        match &errors[0].error_type {
            TaskErrorType::DownloadMedia(url) => assert_eq!(url, missing_url.as_str()),
            other => panic!("unexpected error type: {other:?}"),
        }
    }

    fn attached_spec(url: &str, post_id: i64) -> (Url, MediaSpec) {
        let url = Url::parse(url).unwrap();
        let spec = MediaSpec::Picture(
            PictureMeta::attached(url.as_str(), post_id, PictureDefinition::Large).unwrap(),
        );
        (url, spec)
    }

    #[tokio::test]
    async fn retry_failed_media_handles_success_failure_and_existing_files() {
        let h = TestHarness::new().await;
        let store = FailedMediaStore::new(&h.paths.failed_media);

        let (ok_url, ok_spec) = attached_spec("https://wx.example.com/large/retry_ok.jpg", 1);
        let (fail_url, fail_spec) = attached_spec("https://wx.example.com/large/retry_fail.jpg", 2);
        let (_, saved_spec) = attached_spec("https://wx.example.com/large/retry_saved.jpg", 3);

        h.downloader
            .add_response(ok_url, Ok(Bytes::from_static(b"ok-img")));
        h.downloader.add_response(
            fail_url.clone(),
            Err(Error::FormatError("download boom".into())),
        );
        store
            .record_failure(&ok_spec, "initial error", false)
            .await
            .unwrap();
        store
            .record_failure(&fail_spec, "initial error", false)
            .await
            .unwrap();
        store
            .record_failure(&saved_spec, "initial error", false)
            .await
            .unwrap();

        save_picture_bytes(
            &h,
            PictureMeta::attached(saved_spec.url().as_str(), 3, PictureDefinition::Large).unwrap(),
            b"saved-before",
        )
        .await;

        h.handler
            .retry_failed_media(h.ctx.clone(), RetryFailedMediaOptions { urls: None })
            .await
            .unwrap();

        let entries = store.list().await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].url, fail_spec.key());
        assert_eq!(entries[0].attempts, 1);
        assert!(entries[0].last_error.contains("download boom"));

        assert!(
            h.storage
                .picture_saved(&h.paths.storage, ok_spec.url())
                .await
                .unwrap()
        );
        let saved_path = h
            .storage
            .get_picture_path(&h.paths.storage, ok_spec.url())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tokio::fs::read(saved_path).await.unwrap(), b"ok-img");

        let calls = h.downloader.call_keys();
        assert_eq!(calls.len(), 2);
        assert!(calls.contains(&ok_spec.key()));
        assert!(calls.contains(&fail_spec.key()));
        assert!(!calls.contains(&saved_spec.key()));

        assert_eq!(task_progress(&h), (3, 3));
        let errors = h.task_manager.get_and_clear_task_errors().unwrap();
        assert_eq!(errors.len(), 1);
        match &errors[0].error_type {
            TaskErrorType::DownloadMedia(url) => assert_eq!(url, fail_url.as_str()),
            other => panic!("unexpected error type: {other:?}"),
        }
        assert!(errors[0].message.contains("download boom"));
    }

    #[tokio::test]
    async fn retry_failed_media_filters_by_urls() {
        let h = TestHarness::new().await;
        let store = FailedMediaStore::new(&h.paths.failed_media);
        let (url_a, spec_a) = attached_spec("https://wx.example.com/large/retry_a.jpg", 1);
        let (_, spec_b) = attached_spec("https://wx.example.com/large/retry_b.jpg", 2);
        h.downloader
            .add_response(url_a, Ok(Bytes::from_static(b"a-img")));
        store.record_failure(&spec_a, "err", false).await.unwrap();
        store.record_failure(&spec_b, "err", false).await.unwrap();

        h.handler
            .retry_failed_media(
                h.ctx.clone(),
                RetryFailedMediaOptions {
                    urls: Some(vec![spec_a.key()]),
                },
            )
            .await
            .unwrap();

        let entries = store.list().await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].url, spec_b.key());
        assert_eq!(h.downloader.call_keys(), vec![spec_a.key()]);
        assert_eq!(task_progress(&h), (1, 1));
        assert!(
            h.task_manager
                .get_and_clear_task_errors()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn retry_failed_media_drops_unparseable_entries() {
        let h = TestHarness::new().await;
        let data = serde_json::json!({
            "version": 1,
            "entries": [{
                "url": "not a valid url",
                "kind": "picture",
                "variety": "other",
                "last_error": "bad entry",
                "attempts": 0,
                "first_failed_at": 1,
                "last_failed_at": 1,
            }]
        });
        tokio::fs::write(&h.paths.failed_media, serde_json::to_vec(&data).unwrap())
            .await
            .unwrap();

        h.handler
            .retry_failed_media(h.ctx.clone(), RetryFailedMediaOptions { urls: None })
            .await
            .unwrap();

        assert!(
            FailedMediaStore::new(&h.paths.failed_media)
                .list()
                .await
                .unwrap()
                .is_empty()
        );
        assert!(h.downloader.call_keys().is_empty());
        assert_eq!(task_progress(&h), (1, 1));
        assert!(
            h.task_manager
                .get_and_clear_task_errors()
                .unwrap()
                .is_empty()
        );
    }

    fn export_options(task_name: &str, export_dir: std::path::PathBuf) -> ExportJobOptions {
        ExportJobOptions {
            query: all_posts_query(),
            output: ExportOutputConfig {
                task_name: task_name.to_string(),
                export_dir,
            },
        }
    }

    #[tokio::test]
    async fn export_posts_paginates_and_includes_text_and_resources() {
        let h = TestHarness::new().await;
        h.storage
            .save_post(&add_pictures(make_post(901, "first story"), &["exp1"]))
            .await
            .unwrap();
        h.storage
            .save_post(&add_pictures(make_post(902, "second story"), &["exp2"]))
            .await
            .unwrap();
        save_picture_bytes(
            &h,
            PictureMeta::attached(pic_url("exp1").as_str(), 901, PictureDefinition::Large).unwrap(),
            b"exp1-data",
        )
        .await;
        save_picture_bytes(
            &h,
            PictureMeta::attached(pic_url("exp2").as_str(), 902, PictureDefinition::Large).unwrap(),
            b"exp2-data",
        )
        .await;

        let mut settings = h.settings;
        settings.posts_per_html = 1;
        let ctx = h.context_with(settings);
        let options = export_options("myexport", h.paths.data_dir.join("export"));
        h.handler.export_posts(ctx, options).await.unwrap();

        let pages = h.exporter.get_exported_pages();
        assert_eq!(pages.len(), 2);
        // Newest post first (page 1 = id 902, page 2 = id 901).
        assert!(pages[0].html.contains("second story"));
        assert!(!pages[0].html.contains("first story"));
        assert!(pages[0].html.contains("myexport-1_files/exp2.jpg"));
        assert_eq!(pages[0].pictures_to_export.len(), 1);
        assert_eq!(pages[0].pictures_to_export[0].target_file_name, "exp2.jpg");

        assert!(pages[1].html.contains("first story"));
        assert!(!pages[1].html.contains("second story"));
        assert!(pages[1].html.contains("myexport-2_files/exp1.jpg"));
        assert_eq!(pages[1].pictures_to_export.len(), 1);
        assert_eq!(pages[1].pictures_to_export[0].target_file_name, "exp1.jpg");
    }

    #[tokio::test]
    async fn export_posts_propagates_exporter_failure() {
        let h = TestHarness::new().await;
        h.storage
            .save_post(&make_post(911, "will fail"))
            .await
            .unwrap();
        h.exporter.set_should_fail(true);
        let options = export_options("fail", h.paths.data_dir.join("export-fail"));

        let err = h
            .handler
            .export_posts(h.ctx.clone(), options)
            .await
            .unwrap_err();
        match err {
            Error::InconsistentTask(msg) => assert!(msg.contains("Mock error")),
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(h.exporter.get_exported_pages().is_empty());
    }

    #[tokio::test]
    async fn get_picture_blob_falls_back_by_definition() {
        let h = TestHarness::new().await;
        let thumb_url = def_pic_url("blob_pic", "thumbnail");
        let largest_url = def_pic_url("blob_pic", "largest");
        save_picture_bytes(
            &h,
            PictureMeta::attached(thumb_url.as_str(), 1, PictureDefinition::Thumbnail).unwrap(),
            b"thumb",
        )
        .await;
        save_picture_bytes(
            &h,
            PictureMeta::attached(largest_url.as_str(), 1, PictureDefinition::Largest).unwrap(),
            b"largest",
        )
        .await;

        let blob = h
            .handler
            .get_picture_blob(h.ctx.clone(), "blob_pic")
            .await
            .unwrap();
        assert_eq!(blob.as_deref(), Some(&b"largest"[..]));

        let largest_path = disk_picture_path(&h, &largest_url);
        tokio::fs::remove_file(&largest_path).await.unwrap();
        let blob = h
            .handler
            .get_picture_blob(h.ctx.clone(), "blob_pic")
            .await
            .unwrap();
        assert_eq!(blob.as_deref(), Some(&b"thumb"[..]));

        let thumb_path = disk_picture_path(&h, &thumb_url);
        tokio::fs::remove_file(&thumb_path).await.unwrap();
        let blob = h
            .handler
            .get_picture_blob(h.ctx.clone(), "blob_pic")
            .await
            .unwrap();
        assert!(blob.is_none());
    }

    #[tokio::test]
    async fn get_video_path_rejects_invalid_url_and_returns_none_for_unknown() {
        let h = TestHarness::new().await;
        let err = h
            .handler
            .get_video_path(h.ctx.clone(), "not a url")
            .await
            .unwrap_err();
        match err {
            Error::FormatError(msg) => assert!(msg.contains("Invalid video URL")),
            other => panic!("unexpected error: {other:?}"),
        }

        let none = h
            .handler
            .get_video_path(
                h.ctx.clone(),
                "https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fwx.example.com%2Fv.mov",
            )
            .await
            .unwrap();
        assert!(none.is_none());
    }

    #[tokio::test]
    async fn save_user_info_downloads_missing_avatar_and_skips_existing() {
        let h = TestHarness::new().await;
        let user = test_user(601);
        h.downloader.add_response(
            user.avatar_hd.clone(),
            Ok(Bytes::from_static(b"avatar-bytes")),
        );

        h.handler
            .save_user_info(h.ctx.clone(), &user)
            .await
            .unwrap();
        assert!(h.storage.get_user(601).await.unwrap().is_some());
        assert!(
            h.storage
                .picture_saved(&h.paths.storage, &user.avatar_hd)
                .await
                .unwrap()
        );
        let avatar_path = h
            .storage
            .get_picture_path(&h.paths.storage, &user.avatar_hd)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tokio::fs::read(avatar_path).await.unwrap(), b"avatar-bytes");
        assert_eq!(h.downloader.call_keys(), vec![user.avatar_hd.to_string()]);

        h.downloader.clear_calls();
        h.handler
            .save_user_info(h.ctx.clone(), &user)
            .await
            .unwrap();
        assert!(h.downloader.call_keys().is_empty());
    }

    #[tokio::test]
    async fn backup_procedure_sleeps_only_between_pages() {
        let h = TestHarness::new().await;
        let mut settings = h.settings;
        settings.backup_task_interval = Duration::from_secs(3);
        let ctx = h.context_with(settings);

        // Pause the clock only after the test harness has opened its DB pool,
        // so the sleep interval is deterministic without wall-clock waiting.
        tokio::time::pause();
        let start = tokio::time::Instant::now();
        h.handler
            .backup_procedure(
                ctx,
                2,
                |page| async move { Ok::<usize, Error>(page as usize) },
            )
            .await
            .unwrap();

        // One interval between page 1 and page 2, none after the last page.
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_secs(3) && elapsed < Duration::from_secs(4),
            "expected exactly one 3s interval, elapsed {elapsed:?}"
        );
        assert_eq!(task_progress(&h), (2, 2));
    }
}
