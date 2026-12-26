//! 进程共享的凭证快照与线程私有标志。

use super::ProcessCaps;

/// 任务在 cred 侧表中的索引（与 `task::TaskId` 数值一致，但不依赖 task crate）。
pub type TaskId = usize;

/// Linux 语义下的用户 ID（32-bit，与 stat/syscall 返回一致）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uid(pub u32);

/// Linux 语义下的组 ID。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gid(pub u32);

/// 当前支持的 supplementary 组上限。
pub const SUPPLEMENTARY_GROUP_COUNT : usize = 32;

/// 线程凭证快照。no_new_privs 在创建时继承，随后只影响本线程。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskCredentials {
    pub process : ProcessCredentials,
    pub no_new_privs : bool,
}

/// 进程凭证快照。WaterOS 的 CLONE_THREAD 共享 ID、supplementary groups 和能力。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessCredentials {
    /// 能力集合与身份一起复制、共享和更新。
    pub caps : ProcessCaps,
    /// setuid 离开全部 root 身份时保留 permitted，exec 时复位。
    pub keep_caps : bool,
    /// 创建进程时继承的真实用户 ID。
    pub real_uid : Uid,
    /// 创建进程时继承的真实组 ID。
    pub real_gid : Gid,
    /// 当前权限检查使用的有效用户 ID。
    pub effective_uid : Uid,
    /// 当前权限检查使用的有效组 ID。
    pub effective_gid : Gid,
    /// 可通过 set*id 恢复的用户 ID。
    pub saved_uid : Uid,
    /// 可通过 set*id 恢复的组 ID。
    pub saved_gid : Gid,
    /// 文件系统属主检查使用的用户 ID。
    pub fs_uid : Uid,
    /// 文件系统属组检查使用的组 ID。
    pub fs_gid : Gid,
    /// 固定容量数组；只有前 `supplementary_group_len` 项有效。
    pub supplementary_groups : [Gid; SUPPLEMENTARY_GROUP_COUNT],
    /// 有效 supplementary 组数量，范围必须为 `0..=SUPPLEMENTARY_GROUP_COUNT`。
    pub supplementary_group_len : usize,
}

impl ProcessCredentials {
    /// bring-up 默认凭证：全部 ID 为 0，supplementary 组为 `[0]`。
    pub const ROOT : Self = Self { caps : ProcessCaps::ROOT,
                                   keep_caps : false,
                                   real_uid : Uid(0),
                                   real_gid : Gid(0),
                                   effective_uid : Uid(0),
                                   effective_gid : Gid(0),
                                   saved_uid : Uid(0),
                                   saved_gid : Gid(0),
                                   fs_uid : Uid(0),
                                   fs_gid : Gid(0),
                                   supplementary_groups : [Gid(0); SUPPLEMENTARY_GROUP_COUNT],
                                   supplementary_group_len : 1 };

    /// `getgroups(0)` 返回的 supplementary 组数量。
    #[inline]
    pub const fn supplementary_group_count(&self) -> isize { self.supplementary_group_len as isize }

    /// 文件系统组成员检查。数组尾部的未用槽不属于 supplementary groups。
    pub fn in_group(&self, gid : Gid) -> bool {
        self.fs_gid == gid || self.in_supplementary_group(gid)
    }

    /// 跨进程检查使用调用者真实身份与目标全部真实、有效、保存身份比较。
    pub fn matches_target_ids(&self, target : &Self) -> bool {
        [target.real_uid, target.effective_uid, target.saved_uid].iter().all(|id| *id == self.real_uid) &&
        [target.real_gid, target.effective_gid, target.saved_gid].iter().all(|id| *id == self.real_gid)
    }

    /// 仅检查附加组，便于 IPC 和文件系统分别组合有效 GID 或文件系统 GID。
    pub fn in_supplementary_group(&self, gid : Gid) -> bool {
        self.supplementary_groups
            .iter()
            .take(self.supplementary_group_len)
            .any(|g| *g == gid)
    }
}
