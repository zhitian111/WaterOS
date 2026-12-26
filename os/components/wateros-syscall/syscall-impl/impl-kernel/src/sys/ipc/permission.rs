//! SysV IPC 的属主、创建者与访问位检查。调用者只在进入 IPC 锁前取得一次凭证快照。

use cred::{Capability, Gid, ProcessCredentials};

pub(super) struct IpcPermission {
    pub uid : u32,
    pub gid : u32,
    pub cuid : u32,
    pub cgid : u32,
    pub mode : usize,
}

impl IpcPermission {
    fn owner(&self, caller : &ProcessCredentials) -> bool {
        [self.uid, self.cuid].contains(&caller.effective_uid.0)
    }

    pub(super) fn administer(&self, caller : &ProcessCredentials) -> bool {
        self.owner(caller) || cred::has_cap(caller, Capability::SysAdmin)
    }

    pub(super) fn allows(&self, caller : &ProcessCredentials, requested : usize) -> bool {
        let shift = if self.owner(caller) {
            6
        } else if [self.gid, self.cgid].iter().any(|&gid| {
            caller.effective_gid == Gid(gid) || caller.in_supplementary_group(Gid(gid))
        }) {
            3
        } else {
            0
        };
        (self.mode >> shift) & requested == requested ||
        cred::has_cap(caller, Capability::IpcOwner)
    }
}
