//! 全局凭证表的任务生命周期与原子修改入口。

use super::registry::REGISTRY;
use api_v0::*;

/// 为首个用户任务初始化 root 凭证。
pub fn on_user_task_spawned(tid : TaskId) {
    REGISTRY.exclusive_access()
            .on_user_task_spawned(tid);
}

/// fork 后复制父进程快照及调用线程的 no_new_privs。
pub fn fork_cred(parent : TaskId, child : TaskId) {
    REGISTRY.exclusive_access()
            .fork_cred(parent, child);
}

/// CLONE_THREAD 共享进程凭证，单独继承 no_new_privs。
pub fn share_cred(parent : TaskId, child : TaskId) {
    REGISTRY.exclusive_access()
            .share_cred(parent, child);
}

/// 成功 exec 时按最终可执行文件属性提交身份和能力转换。
pub fn on_exec(tid : TaskId, file : ExecFile) {
    REGISTRY.exclusive_access()
            .on_exec(tid, file);
}

/// 回收或回滚时释放本线程持有的引用。
pub fn drop_task_cred(tid : TaskId) {
    REGISTRY.exclusive_access()
            .drop_task_cred(tid);
}

/// 仅限已发布的活任务。其他任务请用 try_task_credentials_for。
pub fn current_credentials_for(tid : TaskId) -> ProcessCredentials {
    REGISTRY.exclusive_access()
            .current(tid)
}

/// 读取指定任务的完整快照，条目缺失时返回 None。
pub fn try_task_credentials_for(tid : TaskId) -> Option<TaskCredentials> {
    REGISTRY.exclusive_access()
            .try_snapshot(tid)
}

/// 同步检查并提交一项变更，不在锁内访问用户地址。
pub fn apply(tid : TaskId, change : CredentialChange<'_>) -> Result<(), CredentialError> {
    REGISTRY.exclusive_access()
            .apply(tid, change)
}
