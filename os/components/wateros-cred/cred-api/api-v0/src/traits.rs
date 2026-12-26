use super::*;

/// per-task 凭证生命周期后端。
pub trait CredentialBackend {
    /// 读取指定任务的凭证；无条目时由 impl 决定（impl-root：panic）。调用者应只
    /// 查询仍处于生命周期内的任务，已 reap 的任务应先使用可失败查询。
    fn current(&self, tid : TaskId) -> ProcessCredentials;

    /// 新用户任务 spawn 后初始化。
    fn on_user_task_spawned(&mut self, tid : TaskId);

    /// fork 后复制父凭证到子任务。
    fn fork_cred(&mut self, parent : TaskId, child : TaskId);

    /// 同组线程共享凭证，单独继承线程标志。
    fn share_cred(&mut self, parent : TaskId, child : TaskId);

    /// 在不可回退的 exec 提交阶段更新凭证，使用最终可执行文件的属性。
    fn on_exec(&mut self, tid : TaskId, file : ExecFile);

    /// 任务 reap 后删除侧表条目。
    fn drop_task_cred(&mut self, tid : TaskId);
}

/// 对同一份凭证完成授权与更新，拒绝时不得留下部分修改。
pub trait CredentialMutation {
    fn apply(&mut self, tid : TaskId, change : CredentialChange<'_>)
             -> Result<(), CredentialError>;
}

/// 仅根据传入快照检查权限，不再次查询调度器或凭证表。
pub trait AccessCheck {
    /// effective 集合是否包含指定 capability。
    fn has_cap(&self, cred : &ProcessCredentials, cap : Capability) -> bool;

    /// 按 fs UID/GID 和 effective 能力检查权限，mode 包含文件类型位，mask 使用 R/W/X = 4/2/1。
    fn may_access_inode(&self,
                        cred : &ProcessCredentials,
                        inode_uid : Uid,
                        inode_gid : Gid,
                        mode : u32,
                        access_mask : u32)
                        -> bool;

    /// 是否允许 `chown(2)` / `fchownat(2)` 将 inode 属主/属组改为 `new_uid`/`new_gid`。
    /// `None` 表示对应字段不修改（Linux `-1`）。
    fn may_chown(&self,
                 cred : &ProcessCredentials,
                 inode_uid : Uid,
                 inode_gid : Gid,
                 new_uid : Option<u32>,
                 new_gid : Option<u32>)
                 -> bool;
}
