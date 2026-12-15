//! 在线备份页的纯规则：页数解析、备份类型映射、按钮忙/禁用判定。
//!
//! 不依赖 gpui，可单测；视图只负责读输入框与发请求。

use weiback::core::task::BackupType;

/// 备份类型下拉文案（顺序与 `BACKUP_TYPE_VALS` 对齐）。
pub(super) const BACKUP_TYPES: [&str; 5] = ["全部", "原创", "图片", "视频", "文章"];

/// 下拉下标 → `BackupType` 映射（顺序与 Tauri 版一致）。
const BACKUP_TYPE_VALS: [BackupType; 5] = [
    BackupType::Normal,
    BackupType::Original,
    BackupType::Picture,
    BackupType::Video,
    BackupType::Article,
];

/// 下拉下标 → `BackupType`（越界回退到「全部」，不 panic）。
pub(super) fn backup_type_at(idx: usize) -> BackupType {
    BACKUP_TYPE_VALS
        .get(idx)
        .copied()
        .unwrap_or(BackupType::Normal)
}

/// 下拉文案 → 下标（未命中返回 `None`）。
pub(super) fn backup_type_idx(label: &str) -> Option<usize> {
    BACKUP_TYPES.iter().position(|s| *s == label)
}

/// 解析页数输入：空串默认 1，非空必须是正整数。
pub(super) fn parse_pages(raw: &str) -> Result<u32, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(1);
    }
    let n: u32 = raw
        .parse()
        .map_err(|_| format!("备份页数必须为正数，当前值：{raw:?}"))?;
    if n == 0 {
        return Err("备份页数必须为正数".to_string());
    }
    Ok(n)
}

/// 按钮忙碌/禁用判定：本地乐观忙或全局任务忙时禁用。
pub(super) fn action_busy(local_busy: bool, global_busy: bool) -> bool {
    local_busy || global_busy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_page_input() {
        assert_eq!(parse_pages(""), Ok(1));
        assert_eq!(parse_pages("   "), Ok(1));
        assert_eq!(parse_pages("3"), Ok(3));
        assert_eq!(parse_pages(" 12 "), Ok(12));
        assert_eq!(parse_pages("0"), Err("备份页数必须为正数".to_string()));
        assert_eq!(
            parse_pages("abc"),
            Err("备份页数必须为正数，当前值：\"abc\"".to_string())
        );
        assert_eq!(
            parse_pages("-1"),
            Err("备份页数必须为正数，当前值：\"-1\"".to_string())
        );
        assert!(parse_pages("4294967296").is_err()); // 超出 u32
    }

    #[test]
    fn maps_backup_type_label_to_variant() {
        assert!(matches!(backup_type_at(0), BackupType::Normal));
        assert!(matches!(backup_type_at(1), BackupType::Original));
        assert!(matches!(backup_type_at(2), BackupType::Picture));
        assert!(matches!(backup_type_at(3), BackupType::Video));
        assert!(matches!(backup_type_at(4), BackupType::Article));
        // 越界不 panic，回退「全部」。
        assert!(matches!(backup_type_at(5), BackupType::Normal));

        for (idx, label) in BACKUP_TYPES.iter().enumerate() {
            assert_eq!(backup_type_idx(label), Some(idx));
        }
        assert_eq!(backup_type_idx("不存在"), None);
    }

    #[test]
    fn busy_when_local_or_global() {
        assert!(!action_busy(false, false));
        assert!(action_busy(true, false));
        assert!(action_busy(false, true));
        assert!(action_busy(true, true));
    }
}
