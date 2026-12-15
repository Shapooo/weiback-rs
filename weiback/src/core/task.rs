//! This module defines the data structures used to describe and configure tasks.
//!
//! It includes:
//! - [`TaskRequest`]: An enum representing the different types of operations (Backup, Export, Cleanup).
//! - [`TaskContext`]: Shared state and configuration passed throughout a task's execution.
//! - Various options structs (e.g., [`BackupUserPostsOptions`], [`ExportJobOptions`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

use super::task_manager::{TaskManager, TaskType};
use crate::{
    api::ContainerType,
    config::{CorePaths, TaskSettings},
    models::Post,
    storage::StoragePaths,
};

/// Context shared across a single task's execution.
#[derive(Debug)]
pub struct TaskContext {
    /// The unique ID of the task, if it is a long-running task.
    pub task_id: Option<u64>,
    /// Immutable paths shared with `Core` (no deep copy).
    pub paths: Arc<CorePaths>,
    /// Task strategy frozen at task start (Copy, no heap allocation).
    pub settings: TaskSettings,
    /// Reference to the manager for progress and status reporting.
    pub task_manager: Arc<TaskManager>,
}

impl TaskContext {
    /// The media roots shared by every storage operation in this task.
    ///
    /// This is the only thing the storage layer needs from the task system:
    /// one borrowed value instead of the whole `TaskContext`.
    pub fn storage_paths(&self) -> &StoragePaths {
        &self.paths.storage
    }
}

/// Represents a request to perform a specific application task.
#[derive(Debug, Clone)]
pub enum TaskRequest {
    /// Backup favorited posts from the currently logged-in user.
    BackupFavorites(BackupFavoritesOptions),
    /// Unfavorite posts that are currently in Weibo's favorites list.
    UnfavoritePosts,
    /// Backup posts from a specific user.
    BackupUser(BackupUserPostsOptions),
    /// Export saved posts from local storage to an external format (e.g., HTML).
    Export(ExportJobOptions),
    /// Clean up redundant images or enforce resolution policies.
    CleanupPictures(CleanupPicturesOptions),
    /// Clean up invalid or outdated user avatars.
    CleanupOutdatedAvatars,
    /// Clean up invalid posts (e.g., user is None).
    CleanupInvalidPosts(CleanupInvalidPostsOptions),
    /// Re-backup posts based on a query.
    RebackupPosts(PostQuery),
    /// Re-backup posts that have missing images.
    RebackupMissingImages(PostQuery),
    /// Clean up invalid pictures (e.g., "image deleted" placeholders).
    CleanupInvalidPictures,
    /// Retry media that previously failed to download.
    RetryFailedMedia(RetryFailedMediaOptions),
}

impl TaskRequest {
    /// The manager-facing metadata of this request: task type, user-visible
    /// title and the initial progress total.
    ///
    /// This is the *only* place a task type is described. Adding a variant means
    /// adding one row here; `Core` no longer needs a per-variant launcher.
    ///
    /// The initial total is the page count for paginated backups and `0` for
    /// everything else, whose real total is only known once the handler has
    /// looked at the database.
    pub fn task_meta(&self) -> (TaskType, &'static str, u64) {
        match self {
            TaskRequest::BackupFavorites(options) => (
                TaskType::BackupFavorites,
                "备份收藏",
                options.num_pages as u64,
            ),
            TaskRequest::BackupUser(options) => (
                TaskType::BackupUser,
                "备份用户微博",
                options.num_pages as u64,
            ),
            TaskRequest::UnfavoritePosts => (TaskType::UnfavoritePosts, "取消收藏", 0),
            TaskRequest::Export(_) => (TaskType::Export, "导出帖子", 0),
            TaskRequest::CleanupPictures(_) => (TaskType::CleanupPictures, "清理重复图片", 0),
            TaskRequest::CleanupOutdatedAvatars => (TaskType::CleanupAvatars, "清理失效头像", 0),
            TaskRequest::CleanupInvalidPosts(_) => {
                (TaskType::CleanupInvalidPosts, "清理失效帖子", 0)
            }
            TaskRequest::RebackupPosts(_) => (TaskType::RebackupPosts, "批量重新备份", 0),
            TaskRequest::RebackupMissingImages(_) => {
                (TaskType::RebackupMissingImages, "重新备份缺失图片", 0)
            }
            TaskRequest::CleanupInvalidPictures => {
                (TaskType::CleanupInvalidPictures, "清理失效图片", 0)
            }
            TaskRequest::RetryFailedMedia(_) => (TaskType::RetryFailedMedia, "重试失败资源", 0),
        }
    }
}

/// Options for retrying the media listed in the failed-media file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RetryFailedMediaOptions {
    /// Only retry these keys ([`crate::media_failure::MediaSpec::key`]);
    /// `None` or empty = every entry in the list.
    pub urls: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupInvalidPostsOptions {
    /// Whether to clean up posts that are valid themselves but their retweeted content is invalid.
    pub clean_retweeted_invalid: bool,
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletePostOptions {
    /// The ID of the post to delete.
    #[serde_as(as = "DisplayFromStr")]
    pub id: i64,
    /// If true, perform deep delete (delete the post and all related posts in the tree).
    /// If false, perform shallow delete (only delete the post itself if it has no children).
    pub deep: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupFavoritesOptions {
    pub num_pages: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupUserPostsOptions {
    pub num_pages: u32,
    pub uid: i64,
    #[serde(default)]
    pub backup_type: BackupType,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub enum ResolutionPolicy {
    #[default]
    Highest,
    Lowest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupPicturesOptions {
    pub policy: ResolutionPolicy,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub enum BackupType {
    #[default]
    Normal,
    Original,
    Picture,
    Video,
    Article,
}

impl From<BackupType> for ContainerType {
    fn from(value: BackupType) -> Self {
        match value {
            BackupType::Normal => ContainerType::Normal,
            BackupType::Original => ContainerType::Original,
            BackupType::Picture => ContainerType::Picture,
            BackupType::Video => ContainerType::Video,
            BackupType::Article => ContainerType::Article,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub enum UserPostFilter {
    #[default]
    All,
    Original,
    Video,
    Picture,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportOutputConfig {
    pub task_name: String,
    pub export_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportJobOptions {
    pub query: PostQuery,
    pub output: ExportOutputConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SearchTerm {
    Fuzzy(String),
    Strict(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostQuery {
    pub user_id: Option<i64>,
    pub start_date: Option<i64>, // Unix timestamp
    pub end_date: Option<i64>,   // Unix timestamp
    pub search_term: Option<SearchTerm>,
    pub is_favorited: bool,
    pub reverse_order: bool,
    // for pagination
    pub page: u32,
    pub posts_per_page: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaginatedPosts {
    pub posts: Vec<Post>,
    pub total_items: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum AttachedImage {
    #[serde(rename = "livephoto")]
    LivePhoto { id: String, video_url: String },
    #[serde(rename = "video_cover")]
    VideoCover { id: String, video_url: String },
    #[serde(rename = "article_cover")]
    ArticleCover {
        id: String,
        title: String,
        url: String,
    },
    #[serde(rename = "normal")]
    Normal { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostInfo {
    pub post: Post,
    pub avatar_id: Option<String>,
    pub emoji_map: HashMap<String, String>,
    pub standalone_pics: Vec<AttachedImage>,
    pub inline_map: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaginatedPostInfo {
    pub posts: Vec<PostInfo>,
    pub total_items: u64,
}
