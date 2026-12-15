//! 设置表单的纯逻辑：字符串 → 校验 → 配置补丁，以及"表单是否与快照一致"。
//!
//! 不依赖 gpui：调用方先把输入框的值读成 [`RawForm`]（一坨字符串），
//! 之后的所有判定都在这里发生，因此可以单测。渲染与保存流程留在 `mod.rs`。
//!
//! 补丁只覆盖表单管理的字段：落盘由 `config::update` 在唯一副本上应用它，
//! 未在表单里的字段（`sdk_config` 其余项、`dark_mode`、`version` 等）保持不动。

use std::path::PathBuf;
use std::time::Duration;

use weiback::config::TaskSettings;
use weiback::models::PictureDefinition;

use crate::config::AppConfig;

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
    pub static_html: bool,
    pub thumb_enabled: bool,
    pub thumb_max: String,
}

/// 校验后的设置补丁：只包含表单真正管理的字段。
pub(crate) struct SettingsPatch {
    pub data_dir: PathBuf,
    pub db_name: String,
    pub sdk_retry_times: u8,
    pub sdk_timeout: Duration,
    pub task: TaskSettings,
    pub thumb_cache_enabled: bool,
    pub thumb_cache_max_mb: u64,
}

impl SettingsPatch {
    /// 把补丁应用到唯一配置副本上（不动未在表单里的字段）。
    pub(crate) fn apply_to(&self, app: &mut AppConfig) {
        app.core.data_dir = self.data_dir.clone();
        app.core.db_name = self.db_name.clone();
        app.core.sdk_config.retry_times = self.sdk_retry_times;
        app.core.sdk_config.timeout = self.sdk_timeout;
        app.task = self.task;
        app.ui.thumb_cache_enabled = self.thumb_cache_enabled;
        app.ui.thumb_cache_max_mb = self.thumb_cache_max_mb;
    }
}

fn parse_u32(raw: &str, name: &str) -> Result<u32, String> {
    raw.parse::<u32>()
        .map_err(|_| format!("{name}必须是数字，当前值：{raw:?}"))
}

impl RawForm {
    /// 校验并产出设置补丁（失败返回中文原因）。
    pub(crate) fn validate(&self) -> Result<SettingsPatch, String> {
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

        let quality = QUALITY_DEFS
            .get(self.quality_idx)
            .copied()
            .unwrap_or(QUALITY_DEFS[0]);
        let task = TaskSettings {
            picture_definition: quality,
            backup_task_interval: Duration::from_secs(u64::from(backup_secs)),
            other_task_interval: Duration::from_secs(u64::from(other_secs)),
            posts_per_html,
            posts_count,
            static_html: self.static_html,
        };
        Ok(SettingsPatch {
            data_dir: PathBuf::from(data_dir),
            db_name: db_name.to_string(),
            sdk_retry_times: retry_times,
            sdk_timeout: Duration::from_secs(u64::from(timeout_secs)),
            task,
            thumb_cache_enabled: self.thumb_enabled,
            thumb_cache_max_mb: max_mb,
        })
    }

    /// 表单是否与快照不一致（不一致才允许保存/重置）。
    ///
    /// 只比表单真正控制的字段：`dark_mode` 是即时生效的纯 UI 状态，
    /// 不参与脏判定。
    pub(crate) fn is_dirty(&self, base: &AppConfig) -> bool {
        if self.static_html != base.task.static_html
            || self.quality_idx != quality_to_idx(base.task.picture_definition)
        {
            return true;
        }
        if self.per_html != base.task.posts_per_html.to_string()
            || self.backup_secs != base.task.backup_task_interval.as_secs().to_string()
            || self.other_secs != base.task.other_task_interval.as_secs().to_string()
            || self.fetch_count != base.task.posts_count.to_string()
            || self.retry != base.core.sdk_config.retry_times.to_string()
            || self.timeout_secs != base.core.sdk_config.timeout.as_secs().to_string()
            || self.data_dir != base.core.data_dir.to_string_lossy()
            || self.db_name != base.core.db_name
            || self.thumb_enabled != base.ui.thumb_cache_enabled
            || self.thumb_max != base.ui.thumb_cache_max_mb.to_string()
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
            static_html: false,
            thumb_enabled: true,
            thumb_max: "512".into(),
        }
    }

    fn base() -> AppConfig {
        AppConfig::default()
    }

    #[test]
    fn valid_form_maps_every_field() {
        let patch = form().validate().expect("should be valid");
        assert_eq!(patch.task.posts_per_html, 200);
        assert_eq!(patch.task.backup_task_interval, Duration::from_secs(3));
        assert_eq!(patch.task.other_task_interval, Duration::from_secs(1));
        assert_eq!(patch.task.posts_count, 20);
        assert_eq!(patch.sdk_retry_times, 2);
        assert_eq!(patch.sdk_timeout, Duration::from_secs(10));
        assert_eq!(patch.task.picture_definition, PictureDefinition::Original);
        assert_eq!(patch.data_dir, PathBuf::from("/data"));
        assert_eq!(patch.db_name, "weiback.db");
        assert!(!patch.task.static_html);
        assert_eq!(patch.thumb_cache_max_mb, 512);

        let mut app = base();
        app.ui.dark_mode = true;
        app.core.sdk_config.retry_times = 9;
        patch.apply_to(&mut app);
        assert_eq!(app.task.posts_count, 20);
        assert_eq!(app.core.data_dir, PathBuf::from("/data"));
        assert_eq!(app.core.sdk_config.retry_times, 2);
        assert_eq!(app.ui.thumb_cache_max_mb, 512);
        assert!(app.ui.dark_mode, "补丁不得覆盖未管理的字段");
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
            assert!(f.validate().is_err(), "非法输入 {name:?} 应当被拒绝");
        }
    }

    #[test]
    fn quality_index_out_of_range_falls_back() {
        let mut f = form();
        f.quality_idx = 99;
        let patch = f.validate().unwrap();
        assert_eq!(patch.task.picture_definition, QUALITY_DEFS[0]);
    }

    fn clean_form(b: &AppConfig) -> RawForm {
        RawForm {
            per_html: b.task.posts_per_html.to_string(),
            backup_secs: b.task.backup_task_interval.as_secs().to_string(),
            other_secs: b.task.other_task_interval.as_secs().to_string(),
            fetch_count: b.task.posts_count.to_string(),
            retry: b.core.sdk_config.retry_times.to_string(),
            timeout_secs: b.core.sdk_config.timeout.as_secs().to_string(),
            data_dir: b.core.data_dir.to_string_lossy().into_owned(),
            db_name: b.core.db_name.clone(),
            quality_idx: quality_to_idx(b.task.picture_definition),
            static_html: b.task.static_html,
            thumb_enabled: b.ui.thumb_cache_enabled,
            thumb_max: b.ui.thumb_cache_max_mb.to_string(),
        }
    }

    #[test]
    fn dirty_when_any_managed_field_changes() {
        let b = base();
        let mut f = clean_form(&b);
        assert!(!f.is_dirty(&b), "原样回填不应判脏");

        f.db_name.push('x');
        assert!(f.is_dirty(&b), "改一个受管字段就该判脏");
    }

    /// 缩略图设置来自同一份 AppConfig，改了也判脏。
    #[test]
    fn thumb_cache_changes_mark_dirty() {
        let b = base();
        let mut f = clean_form(&b);
        assert!(!f.is_dirty(&b));
        f.thumb_max = "999".into();
        assert!(f.is_dirty(&b), "改缓存上限应判脏");
        f.thumb_max = b.ui.thumb_cache_max_mb.to_string();
        f.thumb_enabled = !b.ui.thumb_cache_enabled;
        assert!(f.is_dirty(&b), "改缓存开关应判脏");
    }
}
