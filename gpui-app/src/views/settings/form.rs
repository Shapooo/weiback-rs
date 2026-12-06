//! 设置表单的纯逻辑：字符串 → 校验 → 配置，以及"表单是否与快照一致"。
//!
//! 不依赖 gpui：调用方先把输入框的值读成 [`RawForm`]（一坨字符串），
//! 之后的所有判定都在这里发生，因此可以单测。渲染与保存流程留在 `mod.rs`。
//!
//! 之前这段逻辑长在 `SettingsView` 上（`collect_config` / `collect_thumb` /
//! `is_dirty` 三处各自解析同一批字段），校验口径容易漂移；现在只有一份。

use std::path::PathBuf;
use std::time::Duration;

use weiback::config::Config;
use weiback::models::PictureDefinition;

use crate::prefs::ThumbCacheSettings;

/// 图片清晰度下拉的显示文案（顺序与 `QUALITY_DEFS` 对齐）。
pub(crate) const QUALITIES: [&str; 7] = ["原始尺寸", "高", "中高", "中", "中低", "低", "缩略图"];

/// 下拉下标 → 后端清晰度枚举（顺序与 Tauri 版一致）。
pub(crate) const QUALITY_DEFS: [PictureDefinition; 7] = [
    PictureDefinition::RealOriginal,
    PictureDefinition::Largest,
    PictureDefinition::Mw2000,
    PictureDefinition::Original,
    PictureDefinition::Large,
    PictureDefinition::Bmiddle,
    PictureDefinition::Thumbnail,
];

pub(crate) fn quality_to_idx(def: PictureDefinition) -> usize {
    QUALITY_DEFS.iter().position(|d| *d == def).unwrap_or(0)
}

/// 表单里所有"用户可改"的原始值（字符串原样保留，解析与校验在 [`RawForm::validate`]）。
pub(crate) struct RawForm {
    pub per_html: String,
    pub backup_secs: String,
    pub other_secs: String,
    pub fetch_count: String,
    pub retry: String,
    pub timeout_secs: String,
    pub data_dir: String,
    pub db_name: String,
    pub quality_idx: usize,
    pub download_pics: bool,
    pub static_html: bool,
    pub thumb_enabled: bool,
    pub thumb_dir: String,
    pub thumb_max: String,
}

fn parse_u32(raw: &str, name: &str) -> Result<u32, String> {
    raw.parse::<u32>()
        .map_err(|_| format!("{name}必须是数字，当前值：{raw:?}"))
}

impl RawForm {
    /// 校验并同时产出后端配置与缩略图设置。
    ///
    /// 一次校验产出两份配置，是因为它们共用一个"保存"按钮：分开校验会出现
    /// "核心配置合法、缩略图非法"时先存了一半的中间态。
    ///
    /// `base` 提供表单没有覆盖的字段（如 `sdk_config` 的其余项与 `dev_mode_out_dir`）。
    // `dev-mode` feature 下 `Config` 多一个字段，`..base` 才是必要的；
    // 默认构建里它看起来多余，所以压掉这个 lint 而不是删掉兜底。
    #[allow(clippy::needless_update)]
    pub(crate) fn validate(&self, base: &Config) -> Result<(Config, ThumbCacheSettings), String> {
        let posts_per_html = parse_u32(&self.per_html, "每个 HTML 微博数")?;
        let backup_secs = parse_u32(&self.backup_secs, "备份任务间隔")?;
        let other_secs = parse_u32(&self.other_secs, "其他任务间隔")?;
        let posts_count = parse_u32(&self.fetch_count, "单次抓取数")?;
        let retry_times = self
            .retry
            .parse::<u8>()
            .map_err(|_| format!("接口重试次数必须是数字，当前值：{:?}", self.retry))?;
        let timeout_secs = parse_u32(&self.timeout_secs, "接口超时时间")?;

        // 调用方已 trim 过，这里再兜一层：纯函数不该依赖调用约定。
        let data_dir = self.data_dir.trim();
        let db_name = self.db_name.trim();
        let thumb_dir = self.thumb_dir.trim();
        if data_dir.is_empty() {
            return Err("数据目录不能为空".to_string());
        }
        if db_name.is_empty() {
            return Err("数据库文件名不能为空".to_string());
        }
        let max_mb = self
            .thumb_max
            .parse::<u64>()
            .map_err(|_| format!("缓存上限必须是数字（MB），当前值：{:?}", self.thumb_max))?;
        if max_mb == 0 {
            return Err("缓存上限必须大于 0（MB）".to_string());
        }
        if thumb_dir.is_empty() {
            return Err("缓存目录不能为空".to_string());
        }

        let mut sdk_config = base.sdk_config;
        sdk_config.retry_times = retry_times;
        sdk_config.timeout = Duration::from_secs(u64::from(timeout_secs));

        let quality = QUALITY_DEFS
            .get(self.quality_idx)
            .copied()
            .unwrap_or(QUALITY_DEFS[0]);
        let config = Config {
            download_pictures: self.download_pics,
            picture_definition: quality,
            backup_task_interval: Duration::from_secs(u64::from(backup_secs)),
            other_task_interval: Duration::from_secs(u64::from(other_secs)),
            posts_per_html,
            posts_count,
            static_html: self.static_html,
            data_dir: PathBuf::from(data_dir),
            db_name: db_name.to_string(),
            sdk_config,
            ..base.clone()
        };
        let thumb = ThumbCacheSettings {
            enabled: self.thumb_enabled,
            dir: PathBuf::from(thumb_dir),
            max_mb,
        };
        Ok((config, thumb))
    }

    /// 表单是否与快照不一致（不一致才允许保存/重置）。
    ///
    /// 只比表单真正控制的字段：`dark_mode` 是即时生效的纯 UI 状态，
    /// 不参与脏判定。缩略图快照缺失（尚未保存过）时忽略这三项。
    pub(crate) fn is_dirty(&self, base: &Config, thumb: Option<&ThumbCacheSettings>) -> bool {
        if self.download_pics != base.download_pictures
            || self.static_html != base.static_html
            || self.quality_idx != quality_to_idx(base.picture_definition)
        {
            return true;
        }
        if self.per_html != base.posts_per_html.to_string()
            || self.backup_secs != base.backup_task_interval.as_secs().to_string()
            || self.other_secs != base.other_task_interval.as_secs().to_string()
            || self.fetch_count != base.posts_count.to_string()
            || self.retry != base.sdk_config.retry_times.to_string()
            || self.timeout_secs != base.sdk_config.timeout.as_secs().to_string()
            || self.data_dir != base.data_dir.to_string_lossy()
            || self.db_name != base.db_name
        {
            return true;
        }
        if let Some(thumb) = thumb
            && (self.thumb_enabled != thumb.enabled
                || self.thumb_dir != thumb.dir.to_string_lossy()
                || self.thumb_max != thumb.max_mb.to_string())
        {
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> RawForm {
        RawForm {
            per_html: "200".into(),
            backup_secs: "3".into(),
            other_secs: "1".into(),
            fetch_count: "20".into(),
            retry: "2".into(),
            timeout_secs: "10".into(),
            data_dir: "/data".into(),
            db_name: "weiback.db".into(),
            quality_idx: 3,
            download_pics: true,
            static_html: false,
            thumb_enabled: true,
            thumb_dir: "/cache".into(),
            thumb_max: "512".into(),
        }
    }

    fn base() -> Config {
        Config::default()
    }

    #[test]
    fn valid_form_maps_every_field() {
        let (cfg, thumb) = form().validate(&base()).expect("should be valid");
        assert_eq!(cfg.posts_per_html, 200);
        assert_eq!(cfg.backup_task_interval, Duration::from_secs(3));
        assert_eq!(cfg.other_task_interval, Duration::from_secs(1));
        assert_eq!(cfg.posts_count, 20);
        assert_eq!(cfg.sdk_config.retry_times, 2);
        assert_eq!(cfg.sdk_config.timeout, Duration::from_secs(10));
        assert_eq!(cfg.picture_definition, PictureDefinition::Original);
        assert_eq!(cfg.data_dir, PathBuf::from("/data"));
        assert_eq!(cfg.db_name, "weiback.db");
        assert!(cfg.download_pictures);
        assert!(!cfg.static_html);
        assert_eq!(thumb.max_mb, 512);
        assert_eq!(thumb.dir, PathBuf::from("/cache"));
    }

    #[test]
    fn rejects_bad_numbers_and_empty_paths() {
        type Mutation = fn(&mut RawForm);
        let cases: [(&str, Mutation); 6] = [
            ("per_html", |f| f.per_html = "abc".into()),
            ("retry", |f| f.retry = "300".into()), // 超出 u8
            ("timeout", |f| f.timeout_secs = "x".into()),
            ("data_dir", |f| f.data_dir = String::new()),
            ("db_name", |f| f.db_name = "  ".into()),
            ("thumb_max", |f| f.thumb_max = "0".into()),
        ];
        for (name, mutate) in cases {
            let mut f = form();
            mutate(&mut f);
            assert!(f.validate(&base()).is_err(), "非法输入 {name:?} 应当被拒绝");
        }
    }

    #[test]
    fn quality_index_out_of_range_falls_back() {
        let mut f = form();
        f.quality_idx = 99;
        let (cfg, _) = f.validate(&base()).unwrap();
        assert_eq!(cfg.picture_definition, QUALITY_DEFS[0]);
    }

    #[test]
    fn dirty_when_any_managed_field_changes() {
        let b = base();
        let mut f = form();
        // 先与实际默认值对齐，保证"未改动"是干净的。
        f.per_html = b.posts_per_html.to_string();
        f.backup_secs = b.backup_task_interval.as_secs().to_string();
        f.other_secs = b.other_task_interval.as_secs().to_string();
        f.fetch_count = b.posts_count.to_string();
        f.retry = b.sdk_config.retry_times.to_string();
        f.timeout_secs = b.sdk_config.timeout.as_secs().to_string();
        f.data_dir = b.data_dir.to_string_lossy().into_owned();
        f.db_name = b.db_name.clone();
        f.quality_idx = quality_to_idx(b.picture_definition);
        f.download_pics = b.download_pictures;
        f.static_html = b.static_html;
        assert!(!f.is_dirty(&b, None), "原样回填不应判脏");

        f.db_name.push('x');
        assert!(f.is_dirty(&b, None), "改一个受管字段就该判脏");
    }

    /// 缩略图快照缺失时不参与脏判定（首次保存前不该显示"有改动"）。
    #[test]
    fn thumb_snapshot_is_optional() {
        let b = base();
        let mut f = form();
        f.per_html = b.posts_per_html.to_string();
        f.backup_secs = b.backup_task_interval.as_secs().to_string();
        f.other_secs = b.other_task_interval.as_secs().to_string();
        f.fetch_count = b.posts_count.to_string();
        f.retry = b.sdk_config.retry_times.to_string();
        f.timeout_secs = b.sdk_config.timeout.as_secs().to_string();
        f.data_dir = b.data_dir.to_string_lossy().into_owned();
        f.db_name = b.db_name.clone();
        f.quality_idx = quality_to_idx(b.picture_definition);
        f.download_pics = b.download_pictures;
        f.static_html = b.static_html;
        f.thumb_max = "999".into();
        assert!(!f.is_dirty(&b, None), "无缩略图快照时忽略这三项");

        let snap = ThumbCacheSettings::default();
        assert!(f.is_dirty(&b, Some(&snap)), "有快照时改上限应判脏");
    }
}
