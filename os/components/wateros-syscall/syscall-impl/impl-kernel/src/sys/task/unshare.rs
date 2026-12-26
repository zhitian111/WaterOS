//! 分离调用线程的文件描述符、文件系统上下文和挂载命名空间。

use api_v0::{ErrNo, SyscallArgs, UserRet};
use task::CloneFlags;

pub(crate) fn sys_unshare(args : SyscallArgs) -> UserRet {
    let flags = CloneFlags::from_bits(args.arg(0));
    let supported = CloneFlags::CLONE_FS | CloneFlags::CLONE_FILES | CloneFlags::CLONE_NEWNS | CloneFlags::CLONE_SYSVSEM;
    if flags.bits() & !supported.bits() != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let Some(id) = task::current_task_id() else {
        return UserRet::from_error(ErrNo::ESRCH);
    };
    if flags.contains(CloneFlags::CLONE_FILES) {
        if let Err(error) = vfs::fd::unshare_fd_table() {
            return UserRet::from_error(crate::vfs_util::vfs_error_to_errno(error));
        }
    }
    if flags.contains(CloneFlags::CLONE_FS) || flags.contains(CloneFlags::CLONE_NEWNS) {
        vfs::cwd::copy_cwd_from_parent(id, id);
    }
    if flags.contains(CloneFlags::CLONE_NEWNS) {
        vfs::mount_ns::unshare_mount_ns(id);
    }
    if flags.contains(CloneFlags::CLONE_SYSVSEM) {
        crate::sys::ipc::sysv_sem::release_undo(id);
    }
    UserRet::from_success(0)
}
