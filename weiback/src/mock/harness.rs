//! Shared offline test harness for task-handler and core-dispatch tests.

use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;

use crate::{
    config::{CoreConfig, CorePaths, TaskSettings},
    core::{
        task::TaskContext,
        task_handler::TaskHandler,
        task_manager::{TaskManager, TaskType},
    },
    media_failure::{FileFailureRecorder, MediaFailureRecorder},
    models::PictureDefinition,
    storage::{StorageImpl, database},
};

use super::{ScriptedApi, exporter::MockExporter, media_downloader::MockMediaDownloader};

pub type TestTaskHandler = TaskHandler<ScriptedApi, StorageImpl, MockExporter, MockMediaDownloader>;

/// Default per-task strategy for offline tests: no wall-clock waits.
pub fn test_settings() -> TaskSettings {
    TaskSettings {
        backup_task_interval: Duration::ZERO,
        other_task_interval: Duration::ZERO,
        picture_definition: PictureDefinition::Large,
        ..Default::default()
    }
}

/// Everything a task-handler test needs: temp data dir, in-memory database,
/// scripted API/downloader doublings, a capturing exporter, and an active task.
pub struct TestHarness {
    _temp_dir: TempDir,
    pub paths: Arc<CorePaths>,
    pub storage: StorageImpl,
    pub api: ScriptedApi,
    pub exporter: MockExporter,
    pub downloader: MockMediaDownloader,
    pub task_manager: Arc<TaskManager>,
    pub settings: TaskSettings,
    pub ctx: Arc<TaskContext>,
    pub handler: TestTaskHandler,
}

impl TestHarness {
    pub async fn new() -> Self {
        let temp_dir = TempDir::new().unwrap();
        let config = CoreConfig {
            data_dir: temp_dir.path().to_path_buf(),
            ..Default::default()
        };
        let paths = Arc::new(CorePaths::from(&config));
        let db_pool = database::create_db_pool_with_url(":memory:").await.unwrap();
        let storage = StorageImpl::new(db_pool);
        let api = ScriptedApi::new();
        let recorder: Arc<dyn MediaFailureRecorder> =
            Arc::new(FileFailureRecorder::new(paths.failed_media.clone()));
        let downloader = MockMediaDownloader::new().with_recorder(recorder);
        let exporter = MockExporter::new();
        let task_manager = Arc::new(TaskManager::new());
        task_manager
            .start_task(1, TaskType::BackupUser, "test".into(), 0)
            .unwrap();

        let settings = test_settings();
        let ctx = Arc::new(TaskContext {
            task_id: Some(1),
            paths: paths.clone(),
            settings,
            task_manager: task_manager.clone(),
        });
        let handler = TaskHandler::new(
            api.clone(),
            storage.clone(),
            exporter.clone(),
            downloader.clone(),
        )
        .unwrap();

        Self {
            _temp_dir: temp_dir,
            paths,
            storage,
            api,
            exporter,
            downloader,
            task_manager,
            settings,
            ctx,
            handler,
        }
    }

    /// Builds another context for the active test task with customized settings.
    pub fn context_with(&self, settings: TaskSettings) -> Arc<TaskContext> {
        Arc::new(TaskContext {
            task_id: Some(1),
            paths: self.paths.clone(),
            settings,
            task_manager: self.task_manager.clone(),
        })
    }
}
