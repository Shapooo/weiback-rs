//! 微博文本原语：@ / 话题 / URL / 表情 的识别正则，以及图片短链 → blob id。
//!
//! 为什么单独开一个公开模块：前端富文本分词必须与后端入库时识别 URL 的口径
//! **完全一致**（`inline_map` 的键就是后端解析出的短链），这些正则只能有一份；
//! 但把 `utils` 的内部常量当作前端 API 用，等于把工具函数的实现细节写进了
//! UI 契约。这里给出稳定、有文档的最小面，前端只依赖它。
//!
//! 正则语义见各常量的原始定义（`crate::utils`）。

pub use crate::utils::{AT_EXPR, EMAIL_EXPR, EMOJI_EXPR, TOPIC_EXPR, URL_EXPR, pic_url_to_id};
