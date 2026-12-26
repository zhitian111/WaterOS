//! `execve(2)` — 替换当前进程映像。

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use cred::api::{ExecFile, Gid, Uid};
use super::super::fs::permission::{allowed, check_parent_search, X_OK};
use mm::api::executable::ExecResolveError;
use mm::api::kernel_bringup::{
    LoadElfError, LoadProgramError, PrepareUserStackError, RootVolumeReadError,
};
use mm::api::user_access::UserMemoryOps;
use mm::ActiveUserMemoryOps;
use vfs::api::{FinalSymlink, VfsError, VfsNodeType};
use vfs::SingleRootReadView;

use crate::user_copy::copy_user_path_cstr;
use crate::vfs_util::vfs_error_to_errno;

/// Linux 兼容的 argv/envp 合并载荷上限；超过后返回参数过长错误。
const EXEC_ARG_MAX : usize = 2 * 1024 * 1024;
/// 在固定的 2 MiB 初始用户栈中预留 argc 与 auxv 所需空间。
const EXEC_STACK_OVERHEAD : usize = 16 * 1024;
// ── 公开入口 ─────────────────────────────────────────────────────

pub(crate) fn sys_execve(args : SyscallArgs) -> UserRet {
    let path_ptr = args.arg(0);
    let argv_ptr = args.arg(1);
    let envp_ptr = args.arg(2);

    match do_execve(path_ptr, argv_ptr, envp_ptr) {
        Ok(()) => UserRet::from_success(0),
        Err(e) => UserRet::from_error(e),
    }
}

fn do_execve(path_ptr : usize, argv_ptr : usize, envp_ptr : usize) -> Result<(), ErrNo> {
    let path = copy_user_path_cstr(path_ptr,
                                   crate::user_copy::USER_PATH_MAX)?;
    // execve 和其他 pathname syscall 一样，必须先完成 NAME_MAX、路径前缀和
    // 搜索权限检查。直接把字符串交给 ELF loader 会把这些错误折叠成
    // ENOENT/EIO/ENOEXEC，破坏 Linux 规定的 errno 优先级。
    let (abs_path, mut exec_file) = preflight_executable_path(path.as_str())?;

    let mut arg_budget = EXEC_ARG_MAX - EXEC_STACK_OVERHEAD;
    let argv = read_string_array(argv_ptr, &mut arg_budget)?;
    let envp = read_string_array(envp_ptr, &mut arg_budget)?;

    let argv_refs : Vec<&str> = argv.iter()
                                    .map(String::as_str)
                                    .collect();
    let loaded_program = match mm::kernel_mm::load_program_from_path(abs_path.as_str(), &argv_refs)
    {
        Ok(program) => program,
        Err(err) => {
            let errno = load_program_to_errno(err);
            return Err(errno);
        }
    };
    let new_elf = loaded_program.elf;
    let final_argv = loaded_program.argv;
    let executable_path = loaded_program.executable_path;
    // 脚本只使用最终解释器的身份位。属性读取和执行权限检查在提交点前完成。
    if executable_path != abs_path {
        exec_file = match executable_file(&executable_path) {
            Ok(file) => file,
            Err(error) => {
                mm::kernel_mm::drop_user_aspace(new_elf.user_aspace_ptr);
                return Err(error);
            }
        };
    }
    let final_argv_refs : Vec<&str> = final_argv.iter()
                                                .map(String::as_str)
                                                .collect();
    let envp_refs : Vec<&str> = envp.iter()
                                    .map(String::as_str)
                                    .collect();
    let prepared = match mm::kernel_mm::prepare_elf_user_stack(&new_elf, &final_argv_refs, &envp_refs)
    {
        Ok(new_sp) => new_sp,
        Err(err) => {
            let errno = prepare_stack_to_errno(err);
            mm::kernel_mm::drop_user_aspace(new_elf.user_aspace_ptr);
            return Err(errno);
        }
    };
    let new_sp = prepared.sp;

    let current_signal_task = match crate::sys::ipc::signal::ensure_current_signal_state() {
        Ok(state) => state.task_id,
        Err(errno) => {
            mm::kernel_mm::drop_user_aspace(new_elf.user_aspace_ptr);
            return Err(errno);
        }
    };
    // 在进入同组线程清理前分配信号状态；这是最后一个可能独立于线程组失败的准备步骤。
    crate::sys::ipc::robust::robust_exit_cleanup_siblings_for_exec();
    let terminated = match task::terminate_other_threads_for_exec() {
        Ok(terminated) => terminated,
        Err(_) => {
            mm::kernel_mm::drop_user_aspace(new_elf.user_aspace_ptr);
            return Err(ErrNo::EINVAL);
        }
    };
    crate::sys::ipc::signal::deliver_parent_death_notifications(
        terminated.parent_death_notifications.iter().copied());
    let killed_threads = terminated.exited_tasks;

    let (argc, argv_ptr, envp_ptr) = initial_entry_args(new_sp, final_argv_refs.len());

    let current_tid = current_signal_task;
    super::resources::exec(current_tid, &killed_threads);
    cred::on_exec(current_tid, exec_file);
    if let Err(e) = vfs::cwd::set_task_exe_path(current_tid, executable_path.as_str()) {
        log::warn!("[execve] set_task_exe_path failed (continuing): {:?}",
                   e);
    }
    let _ = vfs::cwd::set_task_argv(current_tid,
                                    final_argv.iter()
                                              .map(String::as_str));
    let _ = vfs::cwd::set_task_env(current_tid,
                                   envp.iter()
                                       .map(String::as_str));
    let _ = vfs::cwd::set_task_auxv(current_tid, prepared.auxv);
    let mut comm = [0u8; 16];
    let basename = executable_path.rsplit('/')
                                  .find(|part| !part.is_empty())
                                  .unwrap_or("");
    let len = core::cmp::min(15, basename.len());
    comm[..len].copy_from_slice(&basename.as_bytes()[..len]);
    let _ = task::set_thread_comm(current_tid, comm);

    let image_info = task::UserImageInfo::new(new_elf.image_base, new_elf.image_size);
    let stack_info = task::UserStack::from_range(new_elf.stack_bottom, new_elf.stack_top);
    task::execve_current(new_elf.entry_pc,
                         new_sp,
                         argc,
                         argv_ptr,
                         envp_ptr,
                         new_elf.satp,
                         new_elf.user_aspace_ptr,
                         image_info,
                         stack_info);
    super::vfork::complete_current();

    Ok(())
}

fn preflight_executable_path(path : &str) -> Result<(String, ExecFile), ErrNo> {
    let resolved = super::super::fs::path_at::resolve_path_at(super::super::fs::path_at::AT_FDCWD,
                                                              path)?;
    // 先展开中间符号链接（/bin -> usr/bin、/bin/sh -> dash）再检查父目录
    // 权限；否则非 root 进程 exec 经 symlink 的路径时，会把 /bin 这类链接
    // 误报为 ENOTDIR（su 切用户后 exec /bin/sh 即触发；root 因检查短路
    // 一直未暴露）。
    let resolved =
        super::super::fs::path_at::resolve_symlinks(resolved.as_str(), FinalSymlink::Follow)?;
    let file = executable_file(&resolved)?;
    Ok((resolved, file))
}

fn executable_file(resolved : &str) -> Result<ExecFile, ErrNo> {
    let credentials = cred::current_credentials();
    check_parent_search(resolved, &credentials)?;
    let metadata = vfs::active_impl::backend().metadata(resolved)
                                              .map_err(|error| match error {
                                                  VfsError::NotAFile => ErrNo::ENOTDIR,
                                                  other => vfs_error_to_errno(other),
                                              })?;
    if metadata.node_type != VfsNodeType::File || !allowed(&credentials, &metadata, X_OK) {
        return Err(ErrNo::EACCES);
    }
    Ok(ExecFile { uid : Uid(metadata.uid), gid : Gid(metadata.gid), mode : u32::from(metadata.mode) })
}

fn initial_entry_args(sp : usize, argc : usize) -> (usize, usize, usize) {
    let word = core::mem::size_of::<usize>();
    let argv = sp + word;
    let envp = argv + (argc + 1) * word;
    (argc, argv, envp)
}

fn prepare_stack_to_errno(e : PrepareUserStackError) -> ErrNo {
    match e {
        PrepareUserStackError::StackOverflow => ErrNo::E2BIG,
        PrepareUserStackError::AccessViolation | PrepareUserStackError::NoUserAspace => {
            ErrNo::EFAULT
        }
    }
}

fn load_program_to_errno(e : LoadProgramError) -> ErrNo {
    match e {
        LoadProgramError::Script(ExecResolveError::NotExecutable) => ErrNo::ENOEXEC,
        LoadProgramError::Script(ExecResolveError::InvalidShebang) => ErrNo::ENOEXEC,
        LoadProgramError::Script(ExecResolveError::RecursionLimit) => ErrNo::ELOOP,
        LoadProgramError::Elf(elf_err) => load_elf_to_errno(elf_err),
    }
}

fn load_elf_to_errno(e : LoadElfError) -> ErrNo {
    use mm::api::error::MmError;

    match e {
        LoadElfError::NoRootFs => ErrNo::ENOENT,
        LoadElfError::RootVolume(r) => root_volume_to_errno(r),
        LoadElfError::Mm(MmError::OutOfMemory) => ErrNo::ENOMEM,
        LoadElfError::Mm(_) => ErrNo::EFAULT,
        LoadElfError::TooSmall |
        LoadElfError::BadMagic |
        LoadElfError::BadClass |
        LoadElfError::BadEndian |
        LoadElfError::BadMachine |
        LoadElfError::Parse => ErrNo::ENOEXEC,
    }
}

fn root_volume_to_errno(e : RootVolumeReadError) -> ErrNo {
    match e {
        RootVolumeReadError::NotFound => ErrNo::ENOENT,
        RootVolumeReadError::NotAFile => ErrNo::EACCES,
        RootVolumeReadError::NotMounted |
        RootVolumeReadError::InvalidPath |
        RootVolumeReadError::NotUtf8 |
        RootVolumeReadError::Unsupported |
        RootVolumeReadError::Driver |
        RootVolumeReadError::Corrupt |
        RootVolumeReadError::Io => ErrNo::EIO,
    }
}

/// 从用户态 `char **` 数组读取字符串，并从 argv/envp 共享预算中扣除字符串和指针。
fn read_string_array(array_ptr : usize, budget : &mut usize) -> Result<Vec<String>, ErrNo> {
    let mut result = Vec::new();
    if array_ptr == 0 {
        return Ok(result);
    }
    let ops = ActiveUserMemoryOps::new(task::current_task_user_aspace_ptr());
    let word_size = core::mem::size_of::<usize>();
    let mut ptr_bytes = [0u8; core::mem::size_of::<usize>()];
    loop {
        let offset = result.len()
                           .checked_mul(word_size)
                           .and_then(|offset| array_ptr.checked_add(offset))
                           .ok_or(ErrNo::EFAULT)?;
        if *budget < word_size {
            return Err(ErrNo::E2BIG);
        }
        if ops.copy_from_user(&mut ptr_bytes,
                              mm::api::addr::VirtAddr(offset))
              .is_err()
        {
            return Err(ErrNo::EFAULT);
        }
        *budget -= word_size;
        let ptr = usize::from_le_bytes(ptr_bytes);
        if ptr == 0 {
            break;
        }
        let max_len = crate::user_copy::USER_PATH_MAX.min(*budget);
        if max_len == 0 {
            return Err(ErrNo::E2BIG);
        }
        let value = copy_user_path_cstr(ptr, max_len).map_err(|error| {
                                                         if error == ErrNo::ENAMETOOLONG {
                                                             ErrNo::E2BIG
                                                         } else {
                                                             error
                                                         }
                                                     })?;
        *budget = budget.checked_sub(value.len() + 1)
                        .ok_or(ErrNo::E2BIG)?;
        result.push(value);
    }
    Ok(result)
}
