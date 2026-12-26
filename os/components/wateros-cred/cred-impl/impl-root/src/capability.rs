//! 能力集合与 exec 规则，调用方持有凭证写锁。

use super::access::has_cap;
use api_v0::{Capability, CredentialError, ExecFile, ProcessCaps, ProcessCredentials, Uid};

pub(super) fn set(cred : &mut ProcessCredentials,
                  effective : u32,
                  permitted : u32,
                  inheritable : u32)
                  -> Result<(), CredentialError> {
    let old = cred.caps;
    // 保留 WaterOS 的低 32 位模型。SETPCAP 只允许在 bounding 内调整集合。
    if effective & !permitted != 0 ||
       (permitted | inheritable) & !old.bounding != 0 ||
       (!has_cap(cred, Capability::Setpcap) &&
        (permitted & !old.permitted != 0 || inheritable & !old.inheritable != 0))
    {
        return Err(CredentialError::PermissionDenied);
    }
    cred.caps = ProcessCaps { effective,
                              permitted,
                              inheritable,
                              bounding : old.bounding };
    Ok(())
}

pub(super) fn drop_bounding(cred : &mut ProcessCredentials,
                            cap : u32)
                            -> Result<(), CredentialError> {
    let bit = 1u32.checked_shl(cap)
                  .ok_or(CredentialError::InvalidArgument)?;
    if !has_cap(cred, Capability::Setpcap) {
        return Err(CredentialError::PermissionDenied);
    }
    // 与既有 PR_CAPBSET_DROP 行为一致，立即裁剪各集合。
    cred.caps.bounding &= !bit;
    cred.caps.permitted &= !bit;
    cred.caps.effective &= !bit;
    cred.caps
        .inheritable &= !bit;
    Ok(())
}

pub(super) fn on_exec(cred : &mut ProcessCredentials, file : ExecFile, no_new_privs : bool) {
    let set_uid = !no_new_privs && file.mode & 0o4000 != 0;
    // 无 group execute 的 SGID 文件不执行组身份转换。
    if !no_new_privs && file.mode & 0o2010 == 0o2010 {
        cred.effective_gid = file.gid;
    }
    if set_uid {
        cred.effective_uid = file.uid;
    }
    cred.saved_uid = cred.effective_uid;
    cred.saved_gid = cred.effective_gid;
    cred.fs_uid = cred.effective_uid;
    cred.fs_gid = cred.effective_gid;
    cred.keep_caps = false;

    // 未支持文件能力与 ambient。普通 root exec 保留显式裁剪，非 root 不能把
    // KEEPCAPS/临时提升得到的能力携带到新映像。setuid-root 也受原 bounding 限制。
    if cred.effective_uid != Uid(0) {
        cred.caps.permitted = 0;
        cred.caps.effective = 0;
    } else if set_uid {
        cred.caps.permitted = ProcessCaps::ROOT.permitted & cred.caps.bounding;
        cred.caps.effective = cred.caps.permitted;
    }
}
