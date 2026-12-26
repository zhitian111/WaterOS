//! 用户/组凭证与 capability 系统调用：uid/gid 系列 + capget/capset。

pub(crate) mod cap;
mod groups;

pub(crate) use cap::{sys_capget, sys_capset};

use crate::user_copy::{copy_from_user, copy_to_user, copy_to_user_struct};
use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use cred::api::{
    Capability, CredentialChange, CredentialError, Gid, IdChange, Uid, SUPPLEMENTARY_GROUP_COUNT,
};

use groups::{plan_getgroups, GetGroupsPlan};

/// Linux ABI 的错误转换。授权与提交都在 cred 内完成。
pub(crate) fn apply(change : CredentialChange<'_>) -> UserRet {
    match cred::apply_current(change) {
        Ok(()) => UserRet::from_success(0),
        Err(CredentialError::PermissionDenied) => UserRet::from_error(ErrNo::EPERM),
        Err(CredentialError::InvalidArgument) => UserRet::from_error(ErrNo::EINVAL),
        Err(CredentialError::MissingTask) => UserRet::from_error(ErrNo::ESRCH),
    }
}

/// uid_t/gid_t 的 -1 哨兵宽度为 32 位，与寄存器高位无关。
fn optional_id<T>(raw : usize, wrap : fn(u32) -> T) -> Option<T> {
    let id = raw as u32;
    (id != u32::MAX).then(|| wrap(id))
}

fn write_id_triplet(pointers : [usize; 3], values : [u32; 3]) -> Result<(), ErrNo> {
    for (pointer, value) in pointers.into_iter()
                                    .zip(values)
    {
        copy_to_user_struct(pointer, &value)?;
    }
    Ok(())
}

pub(crate) fn sys_getuid() -> UserRet {
    let cred = cred::current_credentials();
    UserRet::from_success(cred.real_uid.0 as usize)
}
pub(crate) fn sys_geteuid() -> UserRet {
    let cred = cred::current_credentials();
    UserRet::from_success(cred.effective_uid.0 as usize)
}
pub(crate) fn sys_getgid() -> UserRet {
    let cred = cred::current_credentials();
    UserRet::from_success(cred.real_gid.0 as usize)
}
pub(crate) fn sys_getegid() -> UserRet {
    let cred = cred::current_credentials();
    UserRet::from_success(cred.effective_gid.0 as usize)
}
pub(crate) fn sys_getgroups(args : SyscallArgs) -> UserRet {
    let size = args.arg(0);
    let list_ptr = args.arg(1);
    let cred = cred::current_credentials();
    let n = match plan_getgroups(size, cred.supplementary_group_len) {
        Some(GetGroupsPlan::Query(count)) => return UserRet::from_success(count),
        Some(GetGroupsPlan::Copy(count)) => count,
        None => return UserRet::from_error(ErrNo::EINVAL),
    };
    if n > 0 {
        if list_ptr == 0 {
            return UserRet::from_error(ErrNo::EFAULT);
        }
        let mut raw = [0u8; SUPPLEMENTARY_GROUP_COUNT * 4];
        for (dst, group) in raw.chunks_exact_mut(4)
                               .zip(&cred.supplementary_groups[..n])
        {
            dst.copy_from_slice(&group.0
                                      .to_ne_bytes());
        }
        if let Err(e) = copy_to_user(list_ptr, &raw[..n * 4]) {
            return UserRet::from_error(e);
        }
    }
    UserRet::from_success(n)
}
/// Linux NGROUPS_MAX（setgroups 的 size 上限）。
const NGROUPS_MAX : usize = 65536;

pub(crate) fn sys_setgroups(args : SyscallArgs) -> UserRet {
    let size = args.arg(0);
    let list_ptr = args.arg(1);
    // Linux：size > NGROUPS_MAX → EINVAL；size <= NGROUPS_MAX 时先拷贝，
    // 指针无效返回 EFAULT（LTP setgroups03 传 65536+无效指针期望 EFAULT）。
    if size > NGROUPS_MAX {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    // 保留 EPERM 优先于用户指针异常的顺序。拷贝结束后后端会在提交时重新检查。
    if !cred::has_cap(&cred::current_credentials(),
                      Capability::Setgid)
    {
        return UserRet::from_error(ErrNo::EPERM);
    }
    let count = size;
    if count > 0 && list_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }
    // 先探测用户指针可读（无效地址 → EFAULT）；只拷 min(count, 上限+1)
    // 个 u32，避免按 count 分配（count 可达 65536）。
    let probe_len = core::cmp::min(count, SUPPLEMENTARY_GROUP_COUNT + 1);
    let mut raw = [0u8; (SUPPLEMENTARY_GROUP_COUNT + 1) * 4];
    if probe_len > 0 {
        if let Err(e) = copy_from_user(&mut raw[..probe_len * 4], list_ptr) {
            return UserRet::from_error(e);
        }
    }
    // 超出我们存储上限（SUPPLEMENTARY_GROUP_COUNT）→ EINVAL（能力限制）。
    if count > SUPPLEMENTARY_GROUP_COUNT {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let mut groups = [Gid(0); SUPPLEMENTARY_GROUP_COUNT];
    for (gid, bytes) in groups[..count].iter_mut()
                                       .zip(raw.chunks_exact(4))
    {
        gid.0 = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    apply(CredentialChange::Supplementary(&groups[..count]))
}

pub(crate) fn sys_setuid(args : SyscallArgs) -> UserRet {
    apply(CredentialChange::User(IdChange::Set(Uid(args.arg(0) as u32))))
}

pub(crate) fn sys_setgid(args : SyscallArgs) -> UserRet {
    apply(CredentialChange::Group(IdChange::Set(Gid(args.arg(0) as u32))))
}

pub(crate) fn sys_setreuid(args : SyscallArgs) -> UserRet {
    apply(CredentialChange::User(IdChange::SetRe(optional_id(args.arg(0), Uid),
                                                 optional_id(args.arg(1), Uid))))
}

pub(crate) fn sys_setregid(args : SyscallArgs) -> UserRet {
    apply(CredentialChange::Group(IdChange::SetRe(optional_id(args.arg(0), Gid),
                                                  optional_id(args.arg(1), Gid))))
}

pub(crate) fn sys_setresuid(args : SyscallArgs) -> UserRet {
    apply(CredentialChange::User(IdChange::SetRes(optional_id(args.arg(0), Uid),
                                                  optional_id(args.arg(1), Uid),
                                                  optional_id(args.arg(2), Uid))))
}

pub(crate) fn sys_setresgid(args : SyscallArgs) -> UserRet {
    apply(CredentialChange::Group(IdChange::SetRes(optional_id(args.arg(0), Gid),
                                                   optional_id(args.arg(1), Gid),
                                                   optional_id(args.arg(2), Gid))))
}

pub(crate) fn sys_getresuid(args : SyscallArgs) -> UserRet {
    let ruid_ptr = args.arg(0);
    let euid_ptr = args.arg(1);
    let suid_ptr = args.arg(2);
    let cred = cred::current_credentials();
    match write_id_triplet([ruid_ptr, euid_ptr, suid_ptr],
                           [cred.real_uid.0,
                            cred.effective_uid.0,
                            cred.saved_uid.0])
    {
        Ok(()) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(error),
    }
}
pub(crate) fn sys_getresgid(args : SyscallArgs) -> UserRet {
    let rgid_ptr = args.arg(0);
    let egid_ptr = args.arg(1);
    let sgid_ptr = args.arg(2);
    let cred = cred::current_credentials();
    match write_id_triplet([rgid_ptr, egid_ptr, sgid_ptr],
                           [cred.real_gid.0,
                            cred.effective_gid.0,
                            cred.saved_gid.0])
    {
        Ok(()) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(error),
    }
}
