//! 进程间通信（IPC）相关的 syscall 实现。

use api_v0::ErrNo;
use ipc::futex::FutexError;

mod permission;
mod abi;
pub(crate) mod eventfd;
pub(crate) mod futex;
mod kill_target;
pub(crate) mod robust;
pub(crate) mod shm;
pub(crate) mod signal;
pub(crate) mod signalfd;
pub(crate) mod sysv_msg;
pub(crate) mod sysv_sem;

pub(crate) use eventfd::sys_eventfd2;
pub(crate) use futex::sys_futex;
pub(crate) use robust::{sys_get_robust_list, sys_set_robust_list};
pub(crate) use shm::{sys_shmat, sys_shmctl, sys_shmdt, sys_shmget};
pub(crate) use signal::{
    deliver_pending_signal, raise_current_fault_signal, raise_current_thread,
    send_kernel_signal_to_process_group,
    restore_signal_frame, sys_kill, sys_rt_sigaction, sys_rt_sigpending, sys_rt_sigprocmask,
    sys_rt_sigsuspend, sys_rt_sigtimedwait, sys_sigaltstack, sys_tgkill, sys_tkill, timer_tick,
};
pub(crate) use signalfd::sys_signalfd4;
pub(crate) use sysv_msg::{sys_msgctl, sys_msgget, sys_msgrcv, sys_msgsnd};
pub(crate) use sysv_sem::{sys_semctl, sys_semget, sys_semop, sys_semtimedop};

fn futex_error_to_errno(error : FutexError) -> ErrNo {
    match error {
        FutexError::Again => ErrNo::EAGAIN,
        FutexError::Fault => ErrNo::EFAULT,
        FutexError::Invalid => ErrNo::EINVAL,
        FutexError::Nosys => ErrNo::ENOSYS,
        FutexError::TimedOut => ErrNo::ETIMEDOUT,
        FutexError::Interrupted => ErrNo::EINTR,
    }
}

#[cfg(feature = "self_test")]
pub(crate) fn self_test() {
    signalfd::self_test();
    shm::self_test();
}
