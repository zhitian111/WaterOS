#![no_std]
//! WaterOS 进程凭证聚合 crate：导出版本化 `api` 与 impl-root 门面。
//!
//! 生命周期 hook 由 syscall 路径与 bring-up call site 显式调用；`task` crate 不依赖本组件。
//! 所有导出函数都受 `impl-root` feature 控制；未选择后端时不会伪造凭证结果。

/// 版本化 cred 契约（v0）。
pub mod api {
    pub use ::api_v0::*;
}

#[cfg(feature = "impl-root")]
pub use impl_root as active_impl;

#[cfg(feature = "impl-root")]
pub use api_v0::{
    Capability, CredentialChange, CredentialError, ExecFile, Gid, IdChange, ProcessCaps,
    ProcessCredentials, TaskCredentials, TaskId, Uid,
};

#[cfg(feature = "impl-root")]
pub use active_impl::{
    fork_cred, has_cap, may_access_inode, may_chown, on_exec, on_user_task_spawned,
    real_access_credentials, share_cred, try_task_credentials_for,
};

#[cfg(feature = "impl-root")]
/// 任务 reap 后删除侧表条目。
pub fn drop_task_cred(tid : TaskId) {
    // 当前任务在 scheduler 完成最终切换之前仍可能经过退出、信号或抢占收尾，
    // 这些路径会查询 current credentials。凭证应作为 zombie 状态的一部分保留，
    // 由父进程 reap（或非当前任务的 rollback/exec 清理）最终释放。
    if task::current_task_id() == Some(tid) {
        return;
    }
    active_impl::drop_task_cred(tid);
}

#[cfg(feature = "impl-root")]
/// 读取指定任务的凭证；无侧表条目时 panic（与 bring-up root 模型一致）。
pub fn credentials_for(tid : TaskId) -> ProcessCredentials {
    active_impl::current_credentials_for(tid)
}

#[cfg(feature = "impl-root")]
/// 尝试读取指定任务的凭证；任务尚未发布或已被回收时返回 `None`。
pub fn try_credentials_for(tid : TaskId) -> Option<ProcessCredentials> {
    try_task_credentials_for(tid).map(|snapshot| snapshot.process)
}

#[cfg(feature = "impl-root")]
/// 读取当前运行任务的凭证；无当前任务或无侧表条目时 panic。
pub fn current_credentials() -> ProcessCredentials {
    let tid = task::current_task_id().expect("[cred] current_credentials: no current task");
    active_impl::current_credentials_for(tid)
}

#[cfg(feature = "impl-root")]
/// 对当前任务的凭证原子执行授权和变更。用户参数应在进入这里前拷贝完成。
pub fn apply_current(change : CredentialChange<'_>) -> Result<(), CredentialError> {
    let tid = task::current_task_id().ok_or(CredentialError::MissingTask)?;
    active_impl::apply(tid, change)
}

#[cfg(all(feature = "impl-root", feature = "self_test"))]
pub use active_impl::self_test;
