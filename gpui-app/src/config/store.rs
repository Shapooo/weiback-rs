//! 大配置的运行时唯一副本与唯一写入口。
//!
//! `ArcSwap<AppConfig>` 负责无锁读与原子换入；写者用无数据 `Mutex<()>` 全程串行：
//! 克隆内存副本 → 改 → **原子落盘**（tmp + rename）→ 成功才换入内存。
//! 失败时磁盘与内存都保持旧值，不需要调用方回滚。
//!
//! 读路径不存在"锁失败 → 回落默认配置"：`ArcSwap::load` 无锁且不会中毒；
//! 写锁没有数据不变量要保护，中毒时直接恢复内部 guard 继续保证互斥。

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use arc_swap::ArcSwap;
use tracing::debug;

use super::{AppConfig, write_atomic};

pub struct ConfigStore {
    /// 落盘路径（启动时确定：优先沿用已存在的文件）。
    path: PathBuf,
    /// 内存副本。读路径无锁，写者串行换入。
    inner: ArcSwap<AppConfig>,
    /// 写者互斥（无数据，只保证串行）。
    write_lock: Mutex<()>,
}

impl ConfigStore {
    pub fn new(path: PathBuf, app: AppConfig) -> Self {
        Self {
            path,
            inner: ArcSwap::from_pointee(app),
            write_lock: Mutex::new(()),
        }
    }

    /// 当前配置快照（同步返回克隆，供 UI 线程与异步任务直接使用）。
    pub fn snapshot(&self) -> AppConfig {
        (**self.inner.load()).clone()
    }

    /// 改一处配置：克隆 → 改 → 原子落盘 → 成功才换入。返回新快照。
    pub fn update(&self, f: impl FnOnce(&mut AppConfig)) -> anyhow::Result<AppConfig> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = self.snapshot();
        f(&mut next);
        write_atomic(&self.path, &next)?;
        let next = std::sync::Arc::new(next);
        self.inner.store(next.clone());
        debug!("config persisted: {:?}", self.path);
        Ok((*next).clone())
    }
}

static STORE: OnceLock<ConfigStore> = OnceLock::new();

/// 启动时初始化（由 `init_backend` 调用一次）。
pub fn init(app: AppConfig, path: PathBuf) {
    let _ = STORE.set(ConfigStore::new(path, app));
}

/// 进程级唯一实例。所有写配置的操作都从这里取。
pub fn get() -> &'static ConfigStore {
    STORE
        .get()
        .expect("config store must be initialized by init_backend before any backend op")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("weiback-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn store(name: &str) -> (ConfigStore, PathBuf) {
        let path = tmp_path(name).join("config.toml");
        (ConfigStore::new(path.clone(), AppConfig::default()), path)
    }

    /// 正常路径：内存与磁盘同时更新，且磁盘内容可直接读回。
    #[test]
    fn update_persists_and_swaps() {
        let (s, path) = store("persist");
        s.update(|app| {
            app.task.posts_count = 42;
            app.ui.dark_mode = true;
        })
        .expect("write");

        assert_eq!(s.snapshot().task.posts_count, 42);
        let on_disk: AppConfig = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk.task.posts_count, 42);
        assert!(on_disk.ui.dark_mode);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// 落盘失败（父路径是普通文件）时，内存必须保持旧值——这就是不要回滚的底气。
    #[test]
    fn failed_write_keeps_memory_unchanged() {
        let base = tmp_path("fail");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let blocker = base.join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();
        // 父路径是文件，create_dir_all 必然失败。
        let path = blocker.join("config.toml");
        let s = ConfigStore::new(path, AppConfig::default());

        let err = s.update(|app| app.ui.dark_mode = true);
        assert!(err.is_err(), "写不进去就必须报错");
        assert!(!s.snapshot().ui.dark_mode, "失败不得污染内存");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 两次更新是叠加的（都基于上一份快照），不会互相覆盖丢字段。
    #[test]
    fn updates_compose() {
        let (s, path) = store("compose");
        s.update(|app| app.task.posts_count = 7).unwrap();
        s.update(|app| app.ui.dark_mode = true).unwrap();
        let snap = s.snapshot();
        assert_eq!(snap.task.posts_count, 7);
        assert!(snap.ui.dark_mode);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
