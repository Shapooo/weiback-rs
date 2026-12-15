mod upgrader;

use std::path::PathBuf;

use anyhow::Result;
use sqlx::{Sqlite, SqlitePool, migrate::MigrateDatabase};
use tokio::fs;
use tracing::{error, info, warn};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

use upgrader::Upgrader;

/// Minimal reader for the backend section of the config file.
/// Mirrors `gpui-app/src/config.rs` without pulling GUI deps:
/// new files nest backend settings under `[core]`, legacy files are flat.
fn load_core_config() -> Result<weiback::config::CoreConfig> {
    #[derive(Debug, Default, serde::Deserialize)]
    struct AppFile {
        #[serde(default)]
        core: Option<weiback::config::CoreConfig>,
    }
    let exe_dir = std::env::current_exe()?
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let candidates = [
        dirs::config_local_dir()
            .unwrap_or_default()
            .join("weiback/config.toml"),
        dirs::config_dir()
            .unwrap_or_default()
            .join("weiback/config.toml"),
        exe_dir.join("weiback/config.toml"),
    ];
    for path in candidates {
        if !path.exists() {
            continue;
        }
        let content = std::fs::read_to_string(&path)?;
        let mut core: weiback::config::CoreConfig = match toml::from_str::<AppFile>(&content) {
            Ok(AppFile { core: Some(core) }) => core,
            // Legacy flat backend-only file.
            _ => toml::from_str(&content)?,
        };
        // 旧配置把 db / 图片等路径分开写，这里收敛回 data_dir。
        let value: toml::Value = toml::from_str(&content)?;
        core.absorb_legacy_paths(&weiback::config::legacy_paths_from_toml(&value));
        return Ok(core);
    }
    Ok(Default::default())
}

#[tokio::main]
async fn main() {
    let res = start().await;
    if let Err(e) = res {
        error!("{e}");
    }
}

async fn start() -> Result<()> {
    init_logger()?;

    let old_db_path = PathBuf::from("weiback.db");
    let backup_db_path = PathBuf::from("weiback.bak.db");
    if old_db_path.exists() {
        info!("Found old database 'weiback.db', renaming to 'weiback.bak.db'.");
        fs::rename(&old_db_path, &backup_db_path).await?;
    } else if backup_db_path.exists() {
        info!("Using existing 'weiback.bak.db' for upgrade.");
    } else {
        info!(
            "Neither 'weiback.db' nor 'weiback.bak.db' found in current directory, nothing to upgrade."
        );
        return Ok(());
    }

    let backup_db_url = format!("sqlite:{}", backup_db_path.to_string_lossy());
    let old_db_pool = SqlitePool::connect(&backup_db_url).await?;
    info!(
        "Successfully connected to backup database '{}'.",
        backup_db_path.display()
    );

    // Check if it's a new database
    let is_new = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type='table' AND name='_sqlx_migrations'",
    )
    .fetch_optional(&old_db_pool)
    .await?
    .is_some();

    if is_new {
        info!(
            "Database '{}' is already in the new format (contains _sqlx_migrations table), no upgrade needed.",
            backup_db_path.display()
        );
        return Ok(());
    }

    info!("Database is in old format, checking user_version...");
    let user_version = check_user_version(&old_db_pool).await?;
    info!("Old database user_version: {}", user_version);

    if user_version >= 3 {
        warn!(
            "Warn: the DB file has version {user_version}, which is not a supported version for upgrade, please download newest weiback-rs!"
        );
        return Ok(());
    } else if user_version < 0 {
        error!("Error: are you kidding? Invalid DB version");
        return Err(anyhow::anyhow!("Invalid DB version".to_string()));
    }

    let core_config = load_core_config()?;
    info!("Config loaded.");

    let final_db_path = core_config.db_path();
    let timestamp = chrono::Local::now().format("%Y%m%d").to_string();
    let temp_db_filename = format!(
        "{}-{}.db",
        final_db_path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy(),
        timestamp
    );
    let temp_db_path = final_db_path.with_file_name(&temp_db_filename);

    info!(
        "Creating temporary new database pool at '{}'...",
        temp_db_path.display()
    );
    let new_db_pool = create_temp_db_pool(&temp_db_path).await?;
    info!("New database pool created and migrations run.");

    let pic_path = core_config.picture_path();
    let mut upgrader = Upgrader::new(old_db_pool.clone(), new_db_pool.clone(), pic_path).await?;

    match user_version {
        0..=2 => {
            info!("Upgrading from version {user_version}...");
            upgrader.migrate_all(user_version).await?;
        }
        _ => unreachable!(),
    };

    info!("Upgrade succeed!");
    old_db_pool.close().await;
    new_db_pool.close().await;

    if final_db_path.exists() {
        let current_time = chrono::Local::now().format("%Y%m%d%H%M%S").to_string();
        let backup_filename = format!(
            "{}-bak-{}.db",
            final_db_path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy(),
            current_time
        );
        let backup_path = final_db_path.with_file_name(&backup_filename);
        warn!(
            "Final database file already exists at '{}'. Renaming it to '{}'.",
            final_db_path.display(),
            backup_path.display()
        );
        fs::rename(&final_db_path, &backup_path).await?;
    }
    fs::rename(&temp_db_path, &final_db_path).await?;
    info!(
        "Renamed temporary database to '{}'",
        final_db_path.display()
    );

    info!("Database upgrade completed successfully.");

    Ok(())
}

fn init_logger() -> Result<()> {
    tracing_log::LogTracer::init()?;

    let exe_path = std::env::current_exe()?;
    let log_file_name = exe_path
        .file_stem()
        .and_then(|f| f.to_str())
        .unwrap_or("db-upgrade-tool")
        .to_string()
        + ".log";
    let log_path = exe_path
        .parent()
        .ok_or(anyhow::anyhow!(
            "the executable: {:?} should have parent, maybe bugs in there",
            std::env::current_exe()
        ))?
        .join(log_file_name);
    let log_file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(log_path)?;

    let filter = EnvFilter::builder()
        .with_default_directive(tracing::Level::INFO.into())
        .from_env_lossy();

    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer().with_writer(std::sync::Mutex::new(log_file)))
        .init();
    Ok(())
}

async fn check_user_version(db: &SqlitePool) -> Result<i64> {
    Ok(sqlx::query_as::<Sqlite, (i64,)>("PRAGMA user_version;")
        .fetch_one(db)
        .await?
        .0)
}

async fn create_temp_db_pool(db_path: &PathBuf) -> Result<SqlitePool> {
    info!("Initializing temp database pool at path: {db_path:?}");

    if db_path.exists() {
        warn!("Temp database file already exists at {db_path:?}. Deleting it.");
        tokio::fs::remove_file(db_path).await?;
    }

    if let Some(parent) = db_path.parent()
        && !parent.exists()
    {
        info!("Creating parent directory for database: {parent:?}");
        tokio::fs::create_dir_all(parent).await?;
    }

    sqlx::Sqlite::create_database(&db_path.to_string_lossy()).await?;
    info!("Temp database file created.");

    info!("Connecting to temp database and running migrations...");
    let db_pool = SqlitePool::connect(&db_path.to_string_lossy()).await?;

    sqlx::migrate!("../weiback/migrations")
        .run(&db_pool)
        .await?;

    info!("Database connection and migration successful.");
    Ok(db_pool)
}
