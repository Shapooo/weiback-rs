//! 图片管线与磁盘缓存（非 UI 基础设施）。
//!
//! 原在 `components/` 下，但本身不认识页面/布局，只负责取图、内存 LRU 与磁盘缩略图缓存：
//! - [`image_loader`]：在途去重 + 缩略图生成 + 分发；
//! - [`image_cache`]：内存 LRU（缩略图档 / 原图档）；
//! - [`thumb_disk`]：缩略图磁盘缓存（配额 / 修剪 / 懒生成落盘）。
//!
//! 只供 `components::async_image` 与 `views::manage` 调用；UI 组件仍留在 `components/`。

pub mod image_cache;
pub mod image_loader;
pub mod thumb_disk;
