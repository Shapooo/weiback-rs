//! 大配置的运行时唯一副本与唯一写入口。
//!
//! 之前"保存设置"要经过三条命令、两轮读改写：
//! `SetConfig` 改 Core 再写盘 → `SetThumbCache` 重新读盘、只改 `[ui]` 三项再写盘。
//! 中间任何一步失败都会留下半套配置（core 已变、ui 没变，或磁盘与内存不一致）。
//!
//! 现在所有写都走 [`ConfigStore::update`]：
//! 克隆内存副本 → 改 → **原子落盘**（tmp + rename）→ 成功才换入内存。
//! 失败时磁盘与内存都保持旧值，不需要调用方回滚。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use anyhow::anyhow;
use tracing::debug;

use super::AppConfig;

pub struct ConfigStore {
    /// 落盘路径（启动时确定：优先沿用已存在的文件）。
    path: PathBuf,
    /// 内存副本。读写都拿 `Arc`，读者之间不互相阻塞。
    inner: RwLock<Arc<AppConfig>>,
}

impl ConfigStore {
    pub fn new(path: PathBuf, app: AppConfig) -> Self {
        Self {
            path,
            inner: RwLock::new(Arc::new(app)),
        }
    }

    /// 当前配置快照（读取不持锁，克隆 `Arc` 即可）。
    pub fn snapshot(&self) -> Arc<AppConfig> {
        self.inner
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| Arc::new(AppConfig::default()))
    }

    /// 改一处配置：克隆 → 改 → 原子落盘 → 成功才换入。返回新快照。
    pub fn update(&self, f: impl FnOnce(&mut AppConfig)) -> anyhow::Result<Arc<AppConfig>> {
        let mut next = (*self.snapshot()).clone();
        f(&mut next);
        write_atomic(&self.path, &next)?;
        let next = Arc::new(next);
        let mut guard = self
            .inner
            .write()
            .map_err(|_| anyhow!("config store lock poisoned"))?;
        *guard = next.clone();
        debug!("config persisted: {:?}", self.path);
        Ok(next)
    }
}

/// 原子写入：先写临时文件再 rename，读者要么看到旧文件要么看到完整新文件。
fn write_atomic(path: &Path, app: &AppConfig) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, toml::to_string_pretty(app)?)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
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
        std::env::temp_dir().join(format!("weiback-store-{}-{name}", std::process::id()))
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
            app.core.posts_count = 42;
            app.ui.dark_mode = true;
        })
        .expect("write");

        assert_eq!(s.snapshot().core.posts_count, 42);
        let on_disk: AppConfig = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk.core.posts_count, 42);
        assert!(on_disk.ui.dark_mode);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    /// 落盘失败（父路径是普通文件）时，内存必须保持旧值——这就是不要回滚的底气。
    #[test]
    fn failed_write_keeps_memory_unchanged() {
        let base = tmp_path("fail");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let blocker = base.join("not-a-dir");
        fs::write(&blocker, b"x").unwrap();
        // 父路径是文件，create_dir_all 必然失败。
        let path = blocker.join("config.toml");
        let s = ConfigStore::new(path, AppConfig::default());

        let err = s.update(|app| app.ui.dark_mode = true);
        assert!(err.is_err(), "写不进去就必须报错");
        assert!(!s.snapshot().ui.dark_mode, "失败不得污染内存");
        let _ = fs::remove_dir_all(&base);
    }

    /// 两次更新是叠加的（都基于上一份快照），不会互相覆盖丢字段。
    #[test]
    fn updates_compose() {
        let (s, path) = store("compose");
        s.update(|app| app.core.posts_count = 7).unwrap();
        s.update(|app| app.ui.dark_mode = true).unwrap();
        let snap = s.snapshot();
        assert_eq!(snap.core.posts_count, 7);
        assert!(snap.ui.dark_mode);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
