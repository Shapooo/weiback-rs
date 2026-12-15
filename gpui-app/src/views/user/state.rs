//! 用户登录页的纯状态机与输入校验（不依赖 gpui，可单测）。
//!
//! 视图只负责读输入框、发起后端调用与按结果上屏；阶段迁移与手机号规则都在这里。

use weiback::models::User;

/// 登录状态机（与 Tauri 版 Phone/Code/LoggedIn 三态对应）。
pub(super) enum LoginPhase {
    /// 正在查询会话，初始态。
    Checking,
    /// 未登录：手机号输入。
    Phone,
    /// 已发送验证码，等待输入。
    Code { phone: String },
    /// 已登录（`User` 体积大，装箱避免枚举膨胀）。
    LoggedIn { user: Box<User> },
}

impl LoginPhase {
    /// 会话查询结果 → 新阶段：查到时直接登录态，否则回到手机号输入。
    pub(super) fn restore(&mut self, session: Option<User>) {
        *self = match session {
            Some(user) => Self::LoggedIn {
                user: Box::new(user),
            },
            None => Self::Phone,
        };
    }

    /// 验证码发送成功 → 验证码输入阶段（仅 Phone 阶段生效）。
    pub(super) fn sms_sent(&mut self, phone: String) {
        if matches!(self, Self::Phone) {
            *self = Self::Code { phone };
        }
    }

    /// 登录成功 → 已登录阶段（仅 Code 阶段生效）。
    pub(super) fn logged_in(&mut self, user: User) {
        if matches!(self, Self::Code { .. }) {
            *self = Self::LoggedIn {
                user: Box::new(user),
            };
        }
    }

    /// 退出登录 / 返回手机号输入。
    pub(super) fn logout(&mut self) {
        *self = Self::Phone;
    }
}

/// 手机号规则：11 位数字且以 1 开头（调用方负责 trim）。
pub(super) fn is_valid_phone(phone: &str) -> bool {
    phone.len() == 11 && phone.starts_with('1') && phone.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: i64, screen_name: &str) -> User {
        User {
            avatar_hd: "https://example.com/a.jpg".parse().unwrap(),
            avatar_large: "https://example.com/a.jpg".parse().unwrap(),
            domain: String::new(),
            following: false,
            follow_me: false,
            id,
            profile_image_url: "https://example.com/a.jpg".parse().unwrap(),
            screen_name: screen_name.to_string(),
        }
    }

    #[test]
    fn validates_phone_format() {
        assert!(is_valid_phone("13800138000"));
        assert!(is_valid_phone("10000000000"));
        assert!(!is_valid_phone(""));
        assert!(!is_valid_phone("1380013800")); // 10 位
        assert!(!is_valid_phone("138001380001")); // 12 位
        assert!(!is_valid_phone("23800138000")); // 非 1 开头
        assert!(!is_valid_phone("1380013800a")); // 含非数字
        assert!(!is_valid_phone(" 13800138000")); // 调用方需先 trim
    }

    #[test]
    fn restore_moves_checking_to_logged_in_or_phone() {
        let mut phase = LoginPhase::Checking;
        phase.restore(Some(user(42, "alice")));
        match phase {
            LoginPhase::LoggedIn { user } => {
                assert_eq!(user.id, 42);
                assert_eq!(user.screen_name, "alice");
            }
            _ => panic!("expected LoggedIn"),
        }

        let mut phase = LoginPhase::Checking;
        phase.restore(None);
        assert!(matches!(phase, LoginPhase::Phone));
    }

    #[test]
    fn sms_sent_only_advances_from_phone() {
        let mut phase = LoginPhase::Phone;
        phase.sms_sent("13800138000".to_string());
        match phase {
            LoginPhase::Code { phone } => assert_eq!(phone, "13800138000"),
            _ => panic!("expected Code"),
        }

        let mut phase = LoginPhase::Checking;
        phase.sms_sent("13800138000".to_string());
        assert!(matches!(phase, LoginPhase::Checking));
    }

    #[test]
    fn logged_in_only_advances_from_code() {
        let mut phase = LoginPhase::Code {
            phone: "13800138000".to_string(),
        };
        phase.logged_in(user(7, "bob"));
        match phase {
            LoginPhase::LoggedIn { user } => {
                assert_eq!(user.id, 7);
                assert_eq!(user.screen_name, "bob");
            }
            _ => panic!("expected LoggedIn"),
        }

        let mut phase = LoginPhase::Phone;
        phase.logged_in(user(7, "bob"));
        assert!(matches!(phase, LoginPhase::Phone));
    }

    #[test]
    fn logout_and_back_both_return_to_phone() {
        let mut phase = LoginPhase::LoggedIn {
            user: Box::new(user(1, "one")),
        };
        phase.logout();
        assert!(matches!(phase, LoginPhase::Phone));

        let mut phase = LoginPhase::Code {
            phone: "13800138000".to_string(),
        };
        phase.logout();
        assert!(matches!(phase, LoginPhase::Phone));
    }
}
