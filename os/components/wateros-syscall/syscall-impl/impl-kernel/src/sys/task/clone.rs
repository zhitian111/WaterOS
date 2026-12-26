//! `clone`/`fork` 系统调用实现。

use alloc::string::String;

use super::resources::{self, PendingChild};
use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use task::CloneFlags;
use vfs::api::VfsNodeType;

use crate::user_copy::{copy_from_user, copy_to_user_struct, copy_to_user_struct_in_aspace};
use crate::vfs_util::vfs_error_to_errno;

const CLONE3_ARGS_SIZE_V0 : usize = 64;
const CLONE3_ARGS_SIZE_CURRENT : usize = 88;
const CLONE3_EXIT_SIGNAL_MASK : usize = 0xFF;
const CLONE_PIDFD : usize = 0x0000_1000;
const CLONE_DETACHED : usize = 0x0040_0000;
const CLONE_VFORK : usize = 0x0000_4000;
const CLONE_CLEAR_SIGHAND_RAW : usize = 0x0000_0001_0000_0000;
const CLONE_INTO_CGROUP : usize = 0x0000_0002_0000_0000;
const CLONE_CSIGNAL_MASK : usize = 0xFF;
const PROCESS_FLAGS : usize = CLONE_CSIGNAL_MASK |
                              CLONE_VFORK |
                              CloneFlags::CLONE_SYSVSEM.bits() |
                              CLONE_CLEAR_SIGHAND_RAW |
                              CloneFlags::CLONE_VM.bits() |
                              CloneFlags::CLONE_FS.bits() |
                              CloneFlags::CLONE_FILES.bits() |
                              CloneFlags::CLONE_SIGHAND.bits() |
                              CloneFlags::CLONE_PARENT.bits() |
                              CloneFlags::CLONE_NEWNS.bits() |
                              CloneFlags::CLONE_PARENT_SETTID.bits() |
                              CloneFlags::CLONE_CHILD_CLEARTID.bits() |
                              CloneFlags::CLONE_CHILD_SETTID.bits();

struct CloneRequest {
    clone_flags : task::CloneFlags,
    child_stack : usize,
    parent_tid : usize,
    tls : usize,
    child_tid : usize,
    cgroup_dir : Option<String>,
    /// `CLONE_PIDFD` 的父地址空间输出指针；任务 flags 中已移除复用位。
    pidfd : Option<usize>,
}

struct CloneSetupGuard {
    state : platform::arch::interrupt::ArchInterruptState,
}

impl CloneSetupGuard {
    fn new() -> Result<Self, ErrNo> {
        let state =
            platform::arch::interrupt::read_global_interrupt_state().map_err(|_| ErrNo::EIO)?;
        platform::arch::interrupt::disable_global_interrupt().map_err(|_| ErrNo::EIO)?;
        Ok(Self { state })
    }
}

impl Drop for CloneSetupGuard {
    fn drop(&mut self) {
        let _ = platform::arch::interrupt::restore_global_interrupt_state(self.state);
    }
}

/// `clone`/`fork` 系统调用入口（Linux legacy raw syscall ABI）。
///
/// 参数：
/// - `arg0`: flags
/// - `arg1`: child_stack（0 表示复用父任务栈指针）
/// - `arg2`: parent_tid
/// - RISC-V: `arg3`: tls, `arg4`: child_tid
/// - LoongArch: `arg3`: child_tid, `arg4`: tls
///
/// 根据 flags 决定走 **fork 路径**（复制地址空间）或 **clone_thread 路径**（共享地址空间，创建线程）。
pub(crate) fn sys_clone(args : SyscallArgs) -> UserRet {
    // legacy clone 忽略已废弃的 DETACHED 位，部分 pthread 仍会传入。与 PIDFD 组合无效。
    let raw_flags = args.arg(0);
    if raw_flags & CLONE_DETACHED != 0 && raw_flags & CLONE_PIDFD != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let raw_flags = raw_flags & !CLONE_DETACHED;
    let pidfd = (raw_flags & CLONE_PIDFD != 0).then_some(args.arg(2));
    if pidfd.is_some() && raw_flags & CloneFlags::CLONE_PARENT_SETTID.bits() != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    #[cfg(target_arch = "loongarch64")]
    let request = CloneRequest { clone_flags : task::CloneFlags::from_bits(raw_flags &
                                                                           !CLONE_PIDFD),
                                 child_stack : args.arg(1),
                                 parent_tid : args.arg(2),
                                 tls : args.arg(4),
                                 child_tid : args.arg(3),
                                 cgroup_dir : None,
                                 pidfd };
    #[cfg(not(target_arch = "loongarch64"))]
    let request = CloneRequest { clone_flags : task::CloneFlags::from_bits(raw_flags &
                                                                           !CLONE_PIDFD),
                                 child_stack : args.arg(1),
                                 parent_tid : args.arg(2),
                                 tls : args.arg(3),
                                 child_tid : args.arg(4),
                                 cgroup_dir : None,
                                 pidfd };
    do_clone_request(request)
}

/// clone3 系统调用入口。
///
/// Linux `struct clone_args` 通过 `(uaddr, size)` 传入；当前实现读取内核认识的
/// 88 字节版本，并将可支持字段转换为已有 `clone` 入口。
pub(crate) fn sys_clone3(args : SyscallArgs) -> UserRet {
    let clone_args = match Clone3Args::read_from_user(args.arg(0), args.arg(1)) {
        Ok(args) => args,
        Err(error) => return UserRet::from_error(error),
    };
    if clone_args.flags & CLONE3_EXIT_SIGNAL_MASK != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    if clone_args.exit_signal & !CLONE3_EXIT_SIGNAL_MASK != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let pidfd = if clone_args.flags & CLONE_PIDFD != 0 {
        if clone_args.pidfd == 0 {
            return UserRet::from_error(ErrNo::EFAULT);
        }
        Some(clone_args.pidfd)
    } else {
        // Linux 仅在设置 CLONE_PIDFD 时解释此字段；特别是 glibc pthread clone3
        // 路径会在清除 CLONE_PIDFD 时复用 `pidfd` 中的父 TID 地址。
        None
    };
    if clone_args.set_tid != 0 || clone_args.set_tid_size != 0 {
        return UserRet::from_error(ErrNo::ENOSYS);
    }
    let (clone_flags, cgroup_dir) = if clone_args.flags & CLONE_INTO_CGROUP != 0 {
        match validate_clone_into_cgroup_fd(clone_args.cgroup) {
            Ok(dir) => (clone_args.flags & !CLONE_INTO_CGROUP & !CLONE_PIDFD, Some(dir)),
            Err(error) => return UserRet::from_error(error),
        }
    } else {
        if clone_args.cgroup != 0 {
            return UserRet::from_error(ErrNo::EINVAL);
        }
        (clone_args.flags & !CLONE_PIDFD, None)
    };

    let child_stack = match clone3_child_stack(clone_args.stack, clone_args.stack_size) {
        Some(sp) => sp,
        None => return UserRet::from_error(ErrNo::EINVAL),
    };
    do_clone_request(CloneRequest { clone_flags:
                                        task::CloneFlags::from_bits(clone_flags |
                                                                    clone_args.exit_signal),
                                    child_stack,
                                    parent_tid : clone_args.parent_tid,
                                    tls : clone_args.tls,
                                    child_tid : clone_args.child_tid,
                                    cgroup_dir,
                                    pidfd })
}

fn validate_clone_into_cgroup_fd(fd : usize) -> Result<String, ErrNo> {
    let meta =
        vfs::fd::with_current_io(fd, |handle| handle.metadata()).map_err(vfs_error_to_errno)?;
    if meta.node_type != VfsNodeType::Directory {
        return Err(ErrNo::ENOTDIR);
    }
    vfs::fd::with_current_io(fd, |handle| {
        handle.directory_path()
              .map(String::from)
              .ok_or(vfs::api::VfsError::InvalidPath)
    }).map_err(vfs_error_to_errno)
}

fn do_clone_request(request : CloneRequest) -> UserRet {
    match create_child(request) {
        Ok(id) => UserRet::from_success(id),
        Err(error) => UserRet::from_error(error),
    }
}

fn create_child(request : CloneRequest) -> Result<usize, ErrNo> {
    let CloneRequest { clone_flags: flags,
                       child_stack,
                       parent_tid,
                       tls,
                       child_tid,
                       cgroup_dir,
                       pidfd, } = request;
    let thread = flags.contains(CloneFlags::CLONE_THREAD);
    let share_vm = flags.contains(CloneFlags::CLONE_VM);
    let share_handlers = flags.contains(CloneFlags::CLONE_SIGHAND);
    let vfork = flags.bits() & CLONE_VFORK != 0;
    let clear_handlers = flags.bits() & CLONE_CLEAR_SIGHAND_RAW != 0;
    let supported = if thread {
        PROCESS_FLAGS |
        CloneFlags::CLONE_THREAD.bits() |
        CloneFlags::CLONE_SETTLS.bits()
    } else {
        PROCESS_FLAGS
    };
    if flags.bits() & !supported != 0 ||
       (thread && (!share_handlers || vfork || pidfd.is_some() || cgroup_dir.is_some())) ||
       (share_handlers && (!share_vm || clear_handlers)) ||
       (flags.contains(CloneFlags::CLONE_NEWNS) && flags.contains(CloneFlags::CLONE_FS))
    {
        return Err(ErrNo::EINVAL);
    }
    let parent = crate::sys::ipc::signal::ensure_current_signal_state()?;
    if thread {
        resources::reap_members(parent.pid);
    }
    let parent_aspace = task::current_task_user_aspace_ptr();
    let snapshot_guard = if share_vm {
        None
    } else {
        Some(ipc::shm::MappingGuard::snapshot(parent_aspace).ok_or(ErrNo::EAGAIN)?)
    };
    let (aspace, token) = if share_vm {
        let view = task::current_process_snapshot().and_then(|process| process.address_space)
                                                   .ok_or(ErrNo::ESRCH)?;
        (view.user_aspace_ptr(), view.token().raw())
    } else {
        mm::kernel_mm::fork_user_aspace(parent_aspace).map_err(|_| ErrNo::ENOMEM)?
    };
    let guard = match CloneSetupGuard::new() {
        Ok(guard) => guard,
        Err(error) => {
            if !share_vm {
                mm::kernel_mm::drop_user_aspace(aspace);
            }
            return Err(error);
        }
    };
    let clear_tid = flags.contains(CloneFlags::CLONE_CHILD_CLEARTID)
                         .then(|| task::TaskClearTid::new(child_tid));
    let created = if thread {
        task::clone_current_thread(child_stack, tls, flags, clear_tid)
    } else {
        task::fork_current_parented(child_stack,
                                    aspace,
                                    token,
                                    flags.contains(CloneFlags::CLONE_PARENT))
    };
    let Some(id) = created else {
        if !share_vm {
            mm::kernel_mm::drop_user_aspace(aspace);
        }
        return Err(ErrNo::EAGAIN);
    };
    // 从现在起 PCB 拥有地址空间，所有失败由同一个事务撤销。
    let child = PendingChild::new(id, thread);
    let snapshot = task::process_task_snapshot(id).ok_or(ErrNo::ESRCH)?;
    let tid = snapshot.tid.raw();
    let pid = snapshot.pid.raw();
    child.inherit(parent.task_id,
                  flags,
                  pid,
                  tid,
                  aspace,
                  ipc::signal::ForkSignalPolicy { share_handlers,
                                                  clear_handlers,
                                                  clear_alt_stack : share_vm && !vfork })?;
    drop(snapshot_guard);
    if !thread && clear_tid.is_some() {
        task::set_task_clear_child_tid(id, clear_tid).map_err(|_| ErrNo::ESRCH)?;
    }
    if flags.contains(CloneFlags::CLONE_CHILD_SETTID) {
        copy_to_user_struct_in_aspace(aspace, child_tid, &(tid as u32))?;
    }
    if flags.contains(CloneFlags::CLONE_PARENT_SETTID) {
        copy_to_user_struct(parent_tid, &(tid as u32))?;
    }
    let update_cgroup = || match cgroup_dir.as_deref() {
        Some(dir) => write_cgroup_procs(dir, pid),
        None => Ok(()),
    };
    // 在子表继承完成后才为父任务预留 pidfd，发布之前完成全部可能失败的回写。
    if let Some(ptr) = pidfd {
        super::pidfd::install_child_pidfd(snapshot.pid, |fd| {
            copy_to_user_struct(ptr, &(fd as i32))?;
            update_cgroup()
        })?;
    } else {
        update_cgroup()?;
    }
    let wait = vfork.then(|| super::vfork::register(id));
    child.publish();
    drop(guard);
    if let Some(wait) = wait {
        super::vfork::wait_for_completion(id, wait);
    }
    Ok(if thread { tid } else { pid })
}

fn write_cgroup_procs(cgroup_dir : &str, child_pid : usize) -> Result<(), ErrNo> {
    let path = if cgroup_dir == "/" {
        String::from("/cgroup.procs")
    } else {
        alloc::format!("{}/cgroup.procs",
                       cgroup_dir.trim_end_matches('/'))
    };
    let data = alloc::format!("{child_pid}\n");
    vfs::overwrite_absolute_file(path.as_str(), data.as_bytes()).map_err(vfs_error_to_errno)
}

#[derive(Clone, Copy, Default)]
struct Clone3Args {
    flags : usize,
    pidfd : usize,
    child_tid : usize,
    parent_tid : usize,
    exit_signal : usize,
    stack : usize,
    stack_size : usize,
    tls : usize,
    set_tid : usize,
    set_tid_size : usize,
    cgroup : usize,
}

impl Clone3Args {
    fn read_from_user(ptr : usize, size : usize) -> Result<Self, ErrNo> {
        if ptr == 0 {
            return Err(ErrNo::EFAULT);
        }
        if size < CLONE3_ARGS_SIZE_V0 {
            return Err(ErrNo::EINVAL);
        }
        let mut raw = [0u8; CLONE3_ARGS_SIZE_CURRENT];
        let copy_len = size.min(CLONE3_ARGS_SIZE_CURRENT);
        let copied = copy_from_user(&mut raw[..copy_len], ptr)?;
        if copied != copy_len {
            return Err(ErrNo::EFAULT);
        }
        validate_clone3_unknown_tail(ptr, size)?;
        Ok(Self { flags : clone3_arg_word(&raw, 0),
                  pidfd : clone3_arg_word(&raw, 8),
                  child_tid : clone3_arg_word(&raw, 16),
                  parent_tid : clone3_arg_word(&raw, 24),
                  exit_signal : clone3_arg_word(&raw, 32),
                  stack : clone3_arg_word(&raw, 40),
                  stack_size : clone3_arg_word(&raw, 48),
                  tls : clone3_arg_word(&raw, 56),
                  set_tid : clone3_arg_word(&raw, 64),
                  set_tid_size : clone3_arg_word(&raw, 72),
                  cgroup : clone3_arg_word(&raw, 80) })
    }
}

fn validate_clone3_unknown_tail(ptr : usize, size : usize) -> Result<(), ErrNo> {
    if size <= CLONE3_ARGS_SIZE_CURRENT {
        return Ok(());
    }
    let mut offset = CLONE3_ARGS_SIZE_CURRENT;
    let mut buf = [0u8; 64];
    while offset < size {
        let len = core::cmp::min(buf.len(), size - offset);
        let copied = copy_from_user(&mut buf[..len], ptr + offset)?;
        if copied != len {
            return Err(ErrNo::EFAULT);
        }
        if buf[..len].iter()
                     .any(|&byte| byte != 0)
        {
            return Err(ErrNo::E2BIG);
        }
        offset += len;
    }
    Ok(())
}

fn clone3_arg_word(raw : &[u8; CLONE3_ARGS_SIZE_CURRENT], offset : usize) -> usize {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&raw[offset..offset + 8]);
    u64::from_ne_bytes(bytes) as usize
}

fn clone3_child_stack(stack : usize, stack_size : usize) -> Option<usize> {
    match (stack, stack_size) {
        (0, 0) => Some(0),
        (0, _) | (_, 0) => None,
        _ => stack.checked_add(stack_size),
    }
}
