#![no_std]
//! impl-root 初始化首个任务的身份，随后按照凭证快照执行权限检查。

mod access;
mod capability;
mod hooks;
mod registry;
mod setid;

#[cfg(any(test, feature = "self_test"))]
mod tests;

pub use access::*;
pub use hooks::*;
pub use registry::PerTaskCredRegistry;
#[cfg(feature = "self_test")]
pub use tests::self_test;
