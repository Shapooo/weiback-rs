//! 应用大配置：唯一落盘位置与唯一内存副本。
//!
//! 内存里按生命周期拆成 `AppConfig { version, core: CoreConfig, task: TaskSettings, ui: UiConfig }`：
//! - `core`（启动期身份，`weiback::config::CoreConfig`）与 `task`（任务策略，
//!   `weiback::config::TaskSettings`）来自 `weiback`，但均只存纯数据；
//! - `ui` 是前端自己的配置项（形状定义在叶子模块 [`crate::prefs`]）。
//!
//! 磁盘格式保持兼容：仍是 `version` + 扁平 `[core]` 节（原有全部键名，含
//! 嵌套 `sdk_config`）+ `[ui]` 节，**不新增 `[task]` 节**。拆分与合并只发生在
//! 本文件的 `Serialize` / `Deserialize` 实现里。
//!
//! 文件 IO 全部集中在这里：唯一写函数是 [`write_atomic`]（tmp + rename），
//! 运行时副本与写入口在 [`store`]；启动时由 [`load_or_create`] 加载。
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tracing::{debug, warn};
use weiback::config::{CoreConfig, TaskSettings};

pub use crate::prefs::UiConfig;

pub(crate) mod store;

/// 当前大配置文件版本号。
///
/// 用途：读到更高版本的配置时（用户降级安装）备份原文件并告警——结构体没有
/// `deny_unknown_fields`，未知字段会在下一次落盘时被静默丢弃。
pub const APP_CONFIG_VERSION: u32 = 1;

fn default_version() -> u32 {
    APP_CONFIG_VERSION
}

/// 应用大配置：后端启动身份 + 任务策略 + 前端配置。
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// 配置文件版本。
    pub version: u32,
    /// 后端启动期身份（路径、SDK 配置等，重启后生效）。
    pub core: CoreConfig,
    /// 任务策略（每次创建任务时按值传给后端）。
    pub task: TaskSettings,
    /// 前端配置。
    pub ui: UiConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: APP_CONFIG_VERSION,
            core: CoreConfig::default(),
            task: TaskSettings::default(),
            ui: UiConfig::default(),
        }
    }
}

/// `[core]` 节在内存中的合并形状：把 `CoreConfig` 与 `TaskSettings` 铺进同一张表。
#[derive(Deserialize, Default)]
#[serde(default)]
struct DiskCore {
    #[serde(flatten)]
    core: CoreConfig,
    #[serde(flatten)]
    task: TaskSettings,
}

impl<'de> Deserialize<'de> for AppConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(default)]
        struct Repr {
            #[serde(default = "default_version")]
            version: u32,
            core: DiskCore,
            ui: UiConfig,
        }
        impl Default for Repr {
            fn default() -> Self {
                Self {
                    version: APP_CONFIG_VERSION,
                    core: DiskCore::default(),
                    ui: UiConfig::default(),
                }
            }
        }

        let repr = Repr::deserialize(deserializer)?;
        Ok(AppConfig {
            version: repr.version,
            core: repr.core.core,
            task: repr.core.task,
            ui: repr.ui,
        })
    }
}

impl Serialize for AppConfig {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        #[derive(Serialize)]
        struct DiskCoreRef<'a> {
            #[serde(flatten)]
            core: &'a CoreConfig,
            #[serde(flatten)]
            task: &'a TaskSettings,
        }
        #[derive(Serialize)]
        struct Repr<'a> {
            version: u32,
            core: DiskCoreRef<'a>,
            ui: &'a UiConfig,
        }
        Repr {
            version: self.version,
            core: DiskCoreRef {
                core: &self.core,
                task: &self.task,
            },
            ui: &self.ui,
        }
        .serialize(serializer)
    }
}

fn candidate_paths() -> Vec<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default();
    vec![
        dirs::config_local_dir()
            .unwrap_or_default()
            .join("weiback/config.toml"),
        dirs::config_dir()
            .unwrap_or_default()
            .join("weiback/config.toml"),
        exe_dir.join("weiback/config.toml"),
    ]
}

/// 按既有优先级查找已存在的配置文件。
pub fn find_config_file() -> Option<PathBuf> {
    candidate_paths().into_iter().find(|p| p.exists())
}

fn default_path() -> PathBuf {
    dirs::config_local_dir()
        .unwrap_or_default()
        .join("weiback/config.toml")
}

/// 实际使用的落盘路径：沿用已存在的文件，否则新建到默认位置。
///
/// 启动时由 `init_backend` 交给 [`store::ConfigStore`]；此后所有写都落在这一个文件上，
/// 不再每条命令各自 `find_config_file()` 重新判断（那正是"两份真相"的来源之一）。
pub fn resolve_path() -> PathBuf {
    find_config_file().unwrap_or_else(default_path)
}

/// 原子写入：先写临时文件再 rename，读者要么看到旧文件要么看到完整新文件。
///
/// 这是整个前端**唯一**的配置落盘函数：首次创建、旧格式迁移、运行时保存都走它。
pub(crate) fn write_atomic(path: &Path, app: &AppConfig) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, toml::to_string_pretty(app)?)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    debug!("AppConfig saved at: {path:?}");
    Ok(())
}

/// 把无法解析或版本更高的配置文件备份为 `config.toml.bak-<timestamp>`。
///
/// 不覆盖已有备份：同名已存在时追加 `-1`、`-2`……后缀。返回备份路径（失败为 `None`）。
fn backup_config(path: &Path) -> Option<PathBuf> {
    let content = match fs::read(path) {
        Ok(c) => c,
        Err(e) => {
            warn!("read config for backup failed ({path:?}): {e}");
            return None;
        }
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file_name = path.file_name()?.to_string_lossy().into_owned();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    for n in 0.. {
        let name = if n == 0 {
            format!("{file_name}.bak-{ts}")
        } else {
            format!("{file_name}.bak-{ts}-{n}")
        };
        let candidate = parent.join(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                if let Err(e) = file.write_all(&content) {
                    warn!("write config backup {candidate:?} failed: {e}");
                    return None;
                }
                warn!("config backed up to {candidate:?}");
                return Some(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                warn!("create config backup {candidate:?} failed: {e}");
                return None;
            }
        }
    }
    None
}

/// 旧 `ui.thumb_cache_dir` 已删除（目录改为 `prefs::default_thumb_dir()` 派生）。
/// 读到非默认旧值只 warn 一次，旧目录内容不搬不清。
fn warn_obsolete_thumb_dir(value: &toml::Value) {
    let Some(old) = value
        .get("ui")
        .and_then(|ui| ui.get("thumb_cache_dir"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
    else {
        return;
    };
    if old != crate::prefs::default_thumb_dir() {
        warn!(
            "ui.thumb_cache_dir is no longer supported (cache dir is now derived: {:?}); \
             old directory {old:?} was left untouched",
            crate::prefs::default_thumb_dir()
        );
    }
}

/// 从指定路径加载大配置（不建文件）：
/// - 新格式（含 `[core]` 或 `version`）-> 直接解析；
/// - 老扁平格式（后端独占时期）-> 包装为 `AppConfig` 并原地迁移落盘；
/// - 解析失败 / 版本过高 -> 先备份原文件再继续（不永久覆盖用户配置）。
///
/// 两种老格式都会顺带把「分立的 db / 图片 / 视频 / 会话路径」收敛成
/// `core.data_dir` + `core.db_name`（见 [`migrate_split_paths`]）。
pub(crate) fn load_from(path: &Path) -> anyhow::Result<AppConfig> {
    let content = fs::read_to_string(path)?;
    let value: toml::Value = match toml::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            warn!("config parse failed ({path:?}): {e}; falling back to defaults");
            backup_config(path);
            return Ok(AppConfig::default());
        }
    };
    warn_obsolete_thumb_dir(&value);

    if value.get("core").is_some() || value.get("version").is_some() {
        let mut app: AppConfig = match toml::from_str(&content) {
            Ok(app) => app,
            Err(e) => {
                warn!("config parse failed ({path:?}): {e}; falling back to defaults");
                backup_config(path);
                return Ok(AppConfig::default());
            }
        };
        if app.version > APP_CONFIG_VERSION {
            warn!(
                "config version {} is newer than supported {APP_CONFIG_VERSION}; \
                 backing up before continuing (unknown fields will be dropped on the next save)",
                app.version
            );
            backup_config(path);
        }
        if migrate_split_paths(&value, &mut app.core) {
            write_atomic(path, &app)?;
            debug!(
                "Migrated split path fields to data_dir: {:?}",
                app.core.data_dir
            );
        }
        Ok(app)
    } else {
        let disk_core: DiskCore = match toml::from_str(&content) {
            Ok(core) => core,
            Err(e) => {
                warn!("legacy config parse failed ({path:?}): {e}; falling back to defaults");
                backup_config(path);
                return Ok(AppConfig::default());
            }
        };
        let mut app = AppConfig {
            version: APP_CONFIG_VERSION,
            core: disk_core.core,
            task: disk_core.task,
            ui: UiConfig::default(),
        };
        migrate_split_paths(&value, &mut app.core);
        write_atomic(path, &app)?;
        debug!("Migrated legacy flat config at: {path:?}");
        Ok(app)
    }
}

/// 把旧配置里分散的路径字段收敛进 `data_dir` / `db_name`。
///
/// `picture_path` 的父目录作为数据根（图片按相对路径入库，换根就读不到），
/// 旧会话文件存在且新位置空缺时复制过去，登录态不丢。
/// 返回是否发生了迁移（调用方据此决定是否落盘）。
fn migrate_split_paths(value: &toml::Value, core: &mut CoreConfig) -> bool {
    let has_data_dir = value.get("core").and_then(|c| c.get("data_dir")).is_some()
        || value.get("data_dir").is_some();
    if has_data_dir {
        return false;
    }
    let legacy = weiback::config::legacy_paths_from_toml(value);
    if legacy.db_path.is_none() && legacy.picture_path.is_none() {
        return false;
    }
    let old_session = core.absorb_legacy_paths(&legacy);
    if let Some(old) = old_session {
        let new = core.session_path();
        if old != new && old.is_file() && !new.exists() {
            if let Some(parent) = new.parent()
                && let Err(e) = fs::create_dir_all(parent)
            {
                warn!("create data dir {parent:?} for session failed: {e}");
            }
            match fs::copy(&old, &new) {
                Ok(_) => debug!("session file migrated to {new:?}"),
                Err(e) => warn!("migrate session file {old:?} -> {new:?} failed: {e}"),
            }
        }
    }
    true
}

/// 加载大配置：无文件则创建默认并原子落盘。
pub fn load_or_create() -> anyhow::Result<AppConfig> {
    if let Some(path) = find_config_file() {
        return load_from(&path);
    }
    let app = AppConfig::default();
    let path = default_path();
    write_atomic(&path, &app)?;
    Ok(app)
}

/// 当前进程内唯一配置副本的快照。
pub fn snapshot() -> AppConfig {
    store::get().snapshot()
}

/// 唯一写入口：clone → 改 → 原子落盘 → 成功才换入内存。
pub fn update(f: impl FnOnce(&mut AppConfig)) -> anyhow::Result<AppConfig> {
    store::get().update(f)
}

/// 当前任务策略（发起任务/单帖重备份时随 op 按值传给后端）。
pub fn task_settings() -> TaskSettings {
    store::get().snapshot().task
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 老配置里残留的 `ui.sidebar_collapsed` 必须仍能加载。
    ///
    /// 该字段已删除（折叠状态改为纯运行时，不再假装持久化）。`UiConfig` 没有
    /// `deny_unknown_fields`，多余键应被静默忽略——否则升级/降级都会打不开。
    #[test]
    fn legacy_sidebar_collapsed_key_is_ignored() {
        let app: AppConfig = toml::from_str("[ui]\nsidebar_collapsed = true\n").unwrap();
        assert!(!app.ui.dark_mode);
        assert!(app.ui.thumb_cache_enabled);
        assert_eq!(app.ui.thumb_cache_max_mb, 512);
    }

    /// 更高版本号只告警、不拒载（降级安装不该直接打不开应用）。
    #[test]
    fn newer_version_still_parses() {
        let app: AppConfig = toml::from_str("version = 99\n").unwrap();
        assert_eq!(app.version, 99);
        assert_eq!(app.ui.thumb_cache_max_mb, 512, "缺省的 ui 节应补默认值");
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("weiback-config-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_config(dir: &Path, content: &str) -> PathBuf {
        let path = dir.join("config.toml");
        fs::write(&path, content).unwrap();
        path
    }

    fn backup_files(dir: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("config.toml.bak-"))
            })
            .collect();
        out.sort();
        out
    }

    /// 旧扁平 + 分散路径：收敛到 data_dir/db_name，任务键保留，并原子迁移回新格式。
    #[test]
    fn migrates_legacy_flat_with_split_paths() {
        let dir = temp_dir("legacy-flat");
        let path = write_config(
            &dir,
            r#"
db_path = "/old/data/custom.db"
picture_path = "/old/data/pictures"
session_path = "/old/data/session.json"
posts_per_html = 111
posts_count = 9
static_html = true
download_pictures = false
"#,
        );

        let app = load_from(&path).expect("load");
        assert_eq!(app.core.data_dir, PathBuf::from("/old/data"));
        assert_eq!(app.core.db_name, "custom.db");
        assert_eq!(app.task.posts_per_html, 111);
        assert_eq!(app.task.posts_count, 9);
        assert!(app.task.static_html);
        assert!(app.ui.thumb_cache_enabled);

        let rewritten = fs::read_to_string(&path).unwrap();
        assert!(rewritten.contains("[core]"));
        assert!(!rewritten.contains("[task]"));
        let reloaded: AppConfig = toml::from_str(&rewritten).unwrap();
        assert_eq!(reloaded.core.data_dir, PathBuf::from("/old/data"));
        assert_eq!(reloaded.task.posts_per_html, 111);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 完整 v1 `[core]` + `[ui]`：拆分后的值正确，序列化仍保持 `[core]` 扁平布局。
    #[test]
    fn parses_complete_v1_and_reserializes_flat() {
        let dir = temp_dir("v1");
        let path = write_config(
            &dir,
            r#"
version = 1

[core]
data_dir = "/data/root"
db_name = "mine.db"
picture_definition = "Large"
backup_task_interval = 7
other_task_interval = 2
posts_per_html = 150
posts_count = 30
static_html = true

[core.sdk_config]
retry_times = 4
timeout = 25

[ui]
dark_mode = true
thumb_cache_enabled = false
thumb_cache_max_mb = 256
"#,
        );

        let app = load_from(&path).unwrap();
        assert_eq!(app.core.data_dir, PathBuf::from("/data/root"));
        assert_eq!(app.core.db_name, "mine.db");
        assert_eq!(app.core.sdk_config.retry_times, 4);
        assert_eq!(
            app.core.sdk_config.timeout,
            std::time::Duration::from_secs(25)
        );
        assert_eq!(
            app.task.picture_definition,
            weiback::models::PictureDefinition::Large
        );
        assert_eq!(
            app.task.backup_task_interval,
            std::time::Duration::from_secs(7)
        );
        assert_eq!(
            app.task.other_task_interval,
            std::time::Duration::from_secs(2)
        );
        assert_eq!(app.task.posts_per_html, 150);
        assert_eq!(app.task.posts_count, 30);
        assert!(app.task.static_html);
        assert!(app.ui.dark_mode);
        assert!(!app.ui.thumb_cache_enabled);
        assert_eq!(app.ui.thumb_cache_max_mb, 256);

        let s = toml::to_string_pretty(&app).unwrap();
        assert!(s.contains("[core]"));
        assert!(s.contains("posts_per_html = 150"));
        assert!(s.contains("[core.sdk_config]"));
        assert!(s.contains("[ui]"));
        assert!(!s.contains("[task]"));
        let roundtrip: AppConfig = toml::from_str(&s).unwrap();
        assert_eq!(roundtrip.core.db_name, "mine.db");
        assert_eq!(roundtrip.task.posts_count, 30);
        assert_eq!(roundtrip.ui.thumb_cache_max_mb, 256);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 缺 `[ui]` 补默认；含旧 `thumb_cache_dir` 与 `download_pictures` 也能加载。
    #[test]
    fn missing_ui_and_obsolete_fields_tolerated() {
        let dir = temp_dir("obsolete");
        let path = write_config(
            &dir,
            r#"
[core]
data_dir = "/data/root"
download_pictures = false

[ui]
thumb_cache_dir = "/old/thumbs"
"#,
        );
        let app = load_from(&path).unwrap();
        assert_eq!(app.core.data_dir, PathBuf::from("/data/root"));
        assert!(app.ui.thumb_cache_enabled);
        assert_eq!(app.ui.thumb_cache_max_mb, 512);
        let _ = fs::remove_dir_all(&dir);

        let dir = temp_dir("missing-ui");
        let path = write_config(
            &dir,
            r#"
[core]
data_dir = "/data/root"
"#,
        );
        let app = load_from(&path).unwrap();
        assert!(!app.ui.dark_mode);
        assert!(app.ui.thumb_cache_enabled);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 未知的未来字段与 `version = 99`：忽略未知字段、备份原文件后继续。
    #[test]
    fn future_fields_and_version_are_backed_up() {
        let dir = temp_dir("future");
        let path = write_config(
            &dir,
            r#"
version = 99
some_future_key = "x"

[core]
data_dir = "/data/root"
future_core_key = 123

[ui]
thumb_cache_enabled = true
future_ui_key = true
"#,
        );
        let app = load_from(&path).unwrap();
        assert_eq!(app.version, 99);
        assert_eq!(app.core.data_dir, PathBuf::from("/data/root"));
        let backups = backup_files(&dir);
        assert_eq!(backups.len(), 1, "版本过高必须备份原文件");
        assert_eq!(
            fs::read_to_string(&backups[0]).unwrap(),
            fs::read_to_string(&path).unwrap()
        );

        // 再次加载不应覆盖已有备份，而是生成新的不重名备份。
        let _ = load_from(&path).unwrap();
        assert_eq!(backup_files(&dir).len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 损坏文件：备份原文件并回落默认配置，不丢用户原内容。
    #[test]
    fn corrupted_config_is_backed_up_and_defaults_returned() {
        let dir = temp_dir("corrupt");
        let raw = "this is not valid toml = = =\n";
        let path = write_config(&dir, raw);
        let app = load_from(&path).unwrap();
        assert_eq!(app.version, APP_CONFIG_VERSION);
        assert_eq!(app.ui.thumb_cache_max_mb, 512);
        let backups = backup_files(&dir);
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), raw);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            raw,
            "加载失败不得覆盖原文件"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
