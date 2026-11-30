//! Mira 的纯逻辑核心。
//!
//! 规则：本 crate 不依赖任何 GUI 框架（`grep -r "gpui" crates/mira-core` 必须为空），
//! 所有窗口/渲染相关的代码都在 `mira-app`。

pub mod decode;
pub mod edit;
pub mod error;
pub mod fileops;
pub mod resize;
pub mod scan;
pub mod view;

pub use error::{Error, Result};
