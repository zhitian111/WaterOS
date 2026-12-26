//! `capget(2)` / `capset(2)` 最小实现：供 LTP 探测 POSIX capabilities。

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use cred::{CredentialChange, ProcessCaps};
use task::ProcessId;
use task::ThreadId;

use crate::user_copy::{copy_from_user_struct, copy_to_user_struct};

const LINUX_CAPABILITY_VERSION_1 : u32 = 0x1998_0330;
const LINUX_CAPABILITY_VERSION_2 : u32 = 0x2007_1026;
const LINUX_CAPABILITY_VERSION_3 : u32 = 0x2008_0522;

#[repr(C)]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct CapUserHeader {
    /// libcap 使用的 capability ABI 版本号。
    version : u32,
    /// 目标进程 ID；0 表示当前进程。
    pid : i32,
}

#[repr(C)]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct CapUserData {
    /// 当前可生效的 capability 位图（低 32 位）。
    effective : u32,
    /// 允许进程提升到 effective 的 capability 位图。
    permitted : u32,
    /// 可由子进程继承的 capability 位图。
    inheritable : u32,
}

/// 先解析用户 PID/TID，凭证表一律使用内核 TaskId。
fn cap_target(pid : i32) -> Option<(task::TaskId, ProcessId)> {
    let tid = if pid == 0 {
        task::current_task_id()?
    } else if let Some(group) = task::process_snapshot(ProcessId::from_raw(pid as usize)) {
        group.leader_task_id
    } else {
        task::task_id_for_thread(ThreadId::from_raw(pid as usize))?
    };
    Some((tid, task::process_task_snapshot(tid)?.pid))
}

fn cap_version_ok(version : u32) -> bool {
    version == LINUX_CAPABILITY_VERSION_1 ||
    version == LINUX_CAPABILITY_VERSION_2 ||
    version == LINUX_CAPABILITY_VERSION_3
}

fn write_preferred_version(hdr_ptr : usize, mut hdr : CapUserHeader) -> UserRet {
    hdr.version = LINUX_CAPABILITY_VERSION_3;
    match copy_to_user_struct(hdr_ptr, &hdr) {
        Ok(()) => UserRet::from_error(ErrNo::EINVAL),
        Err(e) => UserRet::from_error(e),
    }
}

fn cap_data_words(version : u32) -> usize {
    if version == LINUX_CAPABILITY_VERSION_1 {
        1
    } else {
        2
    }
}

pub(crate) fn cap_bset_read(cap : usize) -> UserRet {
    if cap > ProcessCaps::CAP_LAST_CAP as usize {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let caps = cred::current_credentials().caps;
    UserRet::from_success(((caps.bounding >> cap) & 1) as usize)
}

pub(crate) fn cap_bset_drop(cap : usize) -> UserRet {
    if cap > ProcessCaps::CAP_LAST_CAP as usize {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    super::apply(CredentialChange::DropBounding(cap as u32))
}

pub(crate) fn sys_capget(args : SyscallArgs) -> UserRet {
    let hdr_ptr = args.arg(0);
    let data_ptr = args.arg(1);
    // 只要求 header 指针非空；`data == NULL` 是合法的版本探测调用
    // （libcap-ng 用 `capget(&hdr, NULL)` 探测版本），不能因此返回 EFAULT。
    if hdr_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }

    let hdr : CapUserHeader = match copy_from_user_struct(hdr_ptr) {
        Ok(h) => h,
        Err(e) => return UserRet::from_error(e),
    };

    if !cap_version_ok(hdr.version) {
        return write_preferred_version(hdr_ptr, hdr);
    }

    if hdr.pid < 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    let Some(snapshot) = cap_target(hdr.pid).and_then(|(tid, _)| cred::try_credentials_for(tid))
    else {
        return UserRet::from_error(ErrNo::ESRCH);
    };

    // Linux 允许 `capget(&hdr, NULL)` 作为版本探测：只确认版本受支持，
    // 不写数据即返回成功（libcap-ng 的 capng_apply 依赖此语义）。
    if data_ptr == 0 {
        return UserRet::from_success(0);
    }

    // 合法版本的 capget 不重写 header。尤其 pid=0 必须保持为 0；内部 TaskId
    // 不是 Linux PID，把它写回会让随后复用 header 的 capset 错设其它目标。
    let caps = CapUserData { effective : snapshot.caps
                                                 .effective,
                             permitted : snapshot.caps
                                                 .permitted,
                             inheritable : snapshot.caps
                                                   .inheritable };
    if copy_to_user_struct(data_ptr, &caps).is_err() {
        return UserRet::from_error(ErrNo::EFAULT);
    }

    for word in 1..cap_data_words(hdr.version) {
        let zero = CapUserData { effective : 0,
                                 permitted : 0,
                                 inheritable : 0 };
        let Some(ptr) = data_ptr.checked_add(word * core::mem::size_of::<CapUserData>()) else {
            return UserRet::from_error(ErrNo::EFAULT);
        };
        if copy_to_user_struct(ptr, &zero).is_err() {
            return UserRet::from_error(ErrNo::EFAULT);
        }
    }

    UserRet::from_success(0)
}

pub(crate) fn sys_capset(args : SyscallArgs) -> UserRet {
    let hdr_ptr = args.arg(0);
    let data_ptr = args.arg(1);
    if hdr_ptr == 0 || data_ptr == 0 {
        return UserRet::from_error(ErrNo::EFAULT);
    }

    let hdr : CapUserHeader = match copy_from_user_struct(hdr_ptr) {
        Ok(h) => h,
        Err(e) => return UserRet::from_error(e),
    };

    if !cap_version_ok(hdr.version) {
        return write_preferred_version(hdr_ptr, hdr);
    }

    if hdr.pid < 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    let Some((_, target_pid)) = cap_target(hdr.pid) else {
        return UserRet::from_error(ErrNo::ESRCH);
    };
    let Some(current) = task::current_process_task_snapshot() else {
        return UserRet::from_error(ErrNo::ESRCH);
    };
    // 同一线程组共享凭证；只允许通过本组 PID/TID 修改当前组。
    if target_pid != current.pid {
        return UserRet::from_error(ErrNo::EPERM);
    }

    let caps : CapUserData = match copy_from_user_struct(data_ptr) {
        Ok(c) => c,
        Err(e) => return UserRet::from_error(e),
    };
    // WaterOS 只支持低 32 位 capability（word 0）；V2/V3 的第二个
    // CapUserData（cap 32..63）请求非零时明确拒绝，避免静默忽略。
    if cap_data_words(hdr.version) > 1 {
        let Some(word1_ptr) = data_ptr.checked_add(core::mem::size_of::<CapUserData>()) else {
            return UserRet::from_error(ErrNo::EFAULT);
        };
        let word1 : CapUserData = match copy_from_user_struct(word1_ptr) {
            Ok(c) => c,
            Err(e) => return UserRet::from_error(e),
        };
        if word1.effective != 0 || word1.permitted != 0 || word1.inheritable != 0 {
            return UserRet::from_error(ErrNo::EPERM);
        }
    }

    super::apply(CredentialChange::CapSet { effective : caps.effective,
                                            permitted : caps.permitted,
                                            inheritable : caps.inheritable })
}
