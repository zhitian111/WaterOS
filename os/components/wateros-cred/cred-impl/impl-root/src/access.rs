//! 只读取调用者传入的快照。检查已经取得的元数据时无需再持有凭证锁。

use api_v0::{AccessCheck, Capability, Gid, ProcessCredentials, Uid};

const X_OK : u32 = 1;
const W_OK : u32 = 2;
const R_OK : u32 = 4;
const S_IFMT : u32 = 0o170000;
const S_IFDIR : u32 = 0o040000;

/// impl-root 的无状态权限策略。
pub struct InodeAccess;

impl AccessCheck for InodeAccess {
    fn has_cap(&self, cred : &ProcessCredentials, cap : Capability) -> bool {
        cred.caps.effective & cap.bit() != 0
    }

    fn may_access_inode(&self,
                        cred : &ProcessCredentials,
                        inode_uid : Uid,
                        inode_gid : Gid,
                        mode : u32,
                        mask : u32)
                        -> bool {
        if mask & !(R_OK | W_OK | X_OK) != 0 {
            return false;
        }
        let shift = if cred.fs_uid == inode_uid {
            6
        } else if cred.in_group(inode_gid) {
            3
        } else {
            0
        };
        // 一次只使用 owner、group、other 中的一类，不能拼接多类位。
        if (mode >> shift) & mask == mask {
            return true;
        }
        let directory = mode & S_IFMT == S_IFDIR;
        if self.has_cap(cred, Capability::DacOverride) &&
           (directory || mask & X_OK == 0 || mode & 0o111 != 0)
        {
            return true;
        }
        self.has_cap(cred, Capability::DacReadSearch) &&
        (mask == R_OK || (directory && mask & W_OK == 0))
    }

    fn may_chown(&self,
                 cred : &ProcessCredentials,
                 inode_uid : Uid,
                 _inode_gid : Gid,
                 new_uid : Option<u32>,
                 new_gid : Option<u32>)
                 -> bool {
        self.has_cap(cred, Capability::Chown) ||
        (cred.fs_uid == inode_uid &&
         new_uid.is_none_or(|uid| uid == inode_uid.0) &&
         new_gid.is_none_or(|gid| cred.in_group(Gid(gid))))
    }
}

/// effective 权限检查。UID 为 0 也不能绕过显式丢弃的能力。
pub fn has_cap(cred : &ProcessCredentials, cap : Capability) -> bool {
    InodeAccess.has_cap(cred, cap)
}

/// access/faccessat 使用真实身份。AT_EACCESS 和通常的文件操作直接使用原快照。
pub fn real_access_credentials(mut cred : ProcessCredentials) -> ProcessCredentials {
    cred.fs_uid = cred.real_uid;
    cred.fs_gid = cred.real_gid;
    cred.caps.effective = if cred.real_uid == Uid(0) {
        cred.caps.permitted
    } else {
        0
    };
    cred
}

/// 使用 Linux inode mode 与 R/W/X 掩码检查访问。
pub fn may_access_inode(cred : &ProcessCredentials,
                        uid : Uid,
                        gid : Gid,
                        mode : u32,
                        mask : u32)
                        -> bool {
    InodeAccess.may_access_inode(cred, uid, gid, mode, mask)
}

/// 检查 chown/fchownat 的目标身份约束。
pub fn may_chown(cred : &ProcessCredentials,
                 uid : Uid,
                 gid : Gid,
                 new_uid : Option<u32>,
                 new_gid : Option<u32>)
                 -> bool {
    InodeAccess.may_chown(cred, uid, gid, new_uid, new_gid)
}
