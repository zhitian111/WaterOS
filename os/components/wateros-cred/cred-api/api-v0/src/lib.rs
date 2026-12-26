#![no_std]
//! 进程凭证 v0 契约。
//!
//! 基础 ID 与凭证快照位于 [`types`]；后端与权限契约位于 [`traits`]。

mod capability;
mod change;
mod traits;
mod types;

pub use capability::*;
pub use change::*;
pub use traits::*;
pub use types::*;
