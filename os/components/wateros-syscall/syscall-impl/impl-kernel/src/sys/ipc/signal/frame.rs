//! 用户态信号帧、备用栈和 sigreturn。布局断言与两个架构的编解码一起维护。

use super::{ensure_current_signal_state, notify_parent_sigchld, user_siginfo};
use crate::user_copy::{copy_from_user_struct, copy_to_user_struct, UserSigInfo};
use api_v0::{ErrNo, SyscallArgs, UserRet};
use ipc::signal::{SignalEffect, SignalError, SignalSet};
use platform::arch::trap::ActiveTrapFrame;
use wateros_platform_arch_api_v0::trap::{SignalFrameCodec, SignalMachineContext, TrapFrameRead};

const SS_ONSTACK : i32 = 1;
const SS_DISABLE : i32 = 2;
#[cfg(target_arch = "riscv64")]
const MINSIGSTKSZ : usize = 2048;
#[cfg(target_arch = "loongarch64")]
const MINSIGSTKSZ : usize = 4096;
#[cfg(target_arch = "riscv64")]
const SIGNAL_TRAMPOLINE : usize = 0x0000_0000_7FFF_B000;
#[cfg(target_arch = "loongarch64")]
const SIGNAL_TRAMPOLINE : usize = 0x0000_007F_FFFF_B000;

#[repr(C)]
#[derive(Clone, Copy, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct UserSignalStack {
    sp : usize,
    flags : i32,
    padding : u32,
    size : usize,
}

/// Linux 为 1024 位信号掩码预留空间，尽管当前 `rt_sigprocmask` 内核 ABI 只暴露一个 64 位字。
const USER_SIGMASK_PADDING : usize = 120;

#[cfg(target_arch = "riscv64")]
#[repr(C, align(16))]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct LinuxMachineContext {
    pc : usize,
    /// Linux 不保存 x0，并按顺序保存 x1..x31。
    gprs : [usize; 31],
    fpregs : [u64; 32],
    fcsr : u32,
    /// Linux 0x210 字节 FP union 的尾部。D 扩展的 `fcsr` 紧跟 32 个寄存器；
    /// 更大的 Q 成员只占用剩余存储，信号返回时必须为零。
    fp_union_tail : [u8; 0x10C],
}

#[cfg(target_arch = "loongarch64")]
#[repr(C, align(16))]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct LinuxMachineContext {
    pc : usize,
    gprs : [usize; 32],
    flags : u32,
    padding : [u8; 4],
}

#[repr(C, align(16))]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct UserUContext {
    flags : usize,
    link : usize,
    stack : UserSignalStack,
    sigmask : u64,
    reserved : [u8; USER_SIGMASK_PADDING],
    _pad_machine : [u8; 8],
    machine : LinuxMachineContext,
}

#[cfg(target_arch = "riscv64")]
#[repr(C, align(16))]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct UserRtSignalFrame {
    info : UserSigInfo,
    ucontext : UserUContext,
}

#[cfg(target_arch = "loongarch64")]
const LOONGARCH_SC_USED_FP : u32 = 1;
#[cfg(target_arch = "loongarch64")]
const LOONGARCH_LSX_CTX_MAGIC : u32 = 0x5358_0001;

#[cfg(target_arch = "loongarch64")]
#[repr(C, align(16))]
#[derive(Clone, Copy, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct LoongArchContextInfo {
    magic : u32,
    size : u32,
    padding : u64,
}

#[cfg(target_arch = "loongarch64")]
#[repr(C, align(16))]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct LoongArchLsxContext {
    regs : [u64; 64],
    fcc : u64,
    fcsr : u32,
    padding : u32,
}

#[cfg(target_arch = "loongarch64")]
#[repr(C, align(16))]
#[derive(Clone, Copy, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct UserRtSignalFrame {
    info : UserSigInfo,
    ucontext : UserUContext,
    lsx_info : LoongArchContextInfo,
    lsx : LoongArchLsxContext,
    end : LoongArchContextInfo,
}
const _ : () = assert!(core::mem::size_of::<UserSigInfo>() == 128);
const _ : () = assert!(core::mem::offset_of!(UserRtSignalFrame, ucontext) == 0x80);
const _ : () = assert!(core::mem::offset_of!(UserRtSignalFrame, ucontext.machine) == 0x130);
#[cfg(target_arch = "riscv64")]
const _ : () = assert!(core::mem::size_of::<LinuxMachineContext>() == 0x310);
#[cfg(target_arch = "riscv64")]
const _ : () = assert!(core::mem::size_of::<UserRtSignalFrame>() == 0x440);
#[cfg(target_arch = "loongarch64")]
const _ : () = assert!(core::mem::size_of::<LinuxMachineContext>() == 0x110);
#[cfg(target_arch = "loongarch64")]
const _ : () = assert!(core::mem::offset_of!(UserRtSignalFrame, lsx_info) == 0x240);
#[cfg(target_arch = "loongarch64")]
const _ : () = assert!(core::mem::size_of::<LoongArchContextInfo>() == 0x10);
#[cfg(target_arch = "loongarch64")]
const _ : () = assert!(core::mem::size_of::<LoongArchLsxContext>() == 0x210);
#[cfg(target_arch = "loongarch64")]
const _ : () = assert!(core::mem::size_of::<UserRtSignalFrame>() == 0x470);

#[cfg(target_arch = "riscv64")]
fn encode_machine_context(context : &SignalMachineContext) -> LinuxMachineContext {
    let mut gprs = [0; 31];
    gprs.copy_from_slice(&context.gprs[1..]);
    LinuxMachineContext { pc : context.pc,
                          gprs,
                          fpregs : context.fpregs,
                          fcsr : context.fcsr,
                          fp_union_tail : [0; 0x10C] }
}

#[cfg(target_arch = "riscv64")]
fn decode_machine_context(context : &LinuxMachineContext) -> SignalMachineContext {
    let mut decoded = SignalMachineContext::default();
    decoded.pc = context.pc;
    decoded.gprs[1..].copy_from_slice(&context.gprs);
    decoded.fpregs = context.fpregs;
    decoded.fcsr = context.fcsr;
    decoded
}

#[cfg(target_arch = "loongarch64")]
fn encode_machine_context(context : &SignalMachineContext) -> LinuxMachineContext {
    LinuxMachineContext { pc : context.pc,
                          gprs : context.gprs,
                          flags : LOONGARCH_SC_USED_FP,
                          padding : [0; 4] }
}

#[cfg(target_arch = "loongarch64")]
fn encode_lsx_context(context : &SignalMachineContext) -> LoongArchLsxContext {
    let mut regs = [0; 64];
    for (slot, vector) in regs.chunks_exact_mut(2)
                              .zip(context.vectors
                                          .iter())
    {
        slot.copy_from_slice(vector);
    }
    LoongArchLsxContext { regs,
                          fcc : context.fcc,
                          fcsr : context.fcsr,
                          padding : 0 }
}

#[cfg(target_arch = "loongarch64")]
fn decode_machine_context(context : &LinuxMachineContext,
                          lsx : &LoongArchLsxContext)
                          -> SignalMachineContext {
    let mut decoded = SignalMachineContext::default();
    decoded.pc = context.pc;
    decoded.gprs = context.gprs;
    decoded.fcc = lsx.fcc;
    decoded.fcsr = lsx.fcsr;
    for (vector, slot) in decoded.vectors
                                 .iter_mut()
                                 .zip(lsx.regs
                                         .chunks_exact(2))
    {
        vector.copy_from_slice(slot);
    }
    for (fpreg, vector) in decoded.fpregs
                                  .iter_mut()
                                  .zip(decoded.vectors
                                              .iter())
    {
        *fpreg = vector[0];
    }
    decoded
}

#[cfg(target_arch = "riscv64")]
fn build_user_signal_frame(info : UserSigInfo,
                           stack : UserSignalStack,
                           mask : u64,
                           context : &SignalMachineContext)
                           -> UserRtSignalFrame {
    UserRtSignalFrame { info,
                        ucontext : UserUContext { flags : 0,
                                                  link : 0,
                                                  stack,
                                                  sigmask : mask,
                                                  reserved : [0; USER_SIGMASK_PADDING],
                                                  _pad_machine : [0; 8],
                                                  machine : encode_machine_context(context) } }
}

#[cfg(target_arch = "loongarch64")]
fn build_user_signal_frame(info : UserSigInfo,
                           stack : UserSignalStack,
                           mask : u64,
                           context : &SignalMachineContext)
                           -> UserRtSignalFrame {
    UserRtSignalFrame { info,
                        ucontext : UserUContext { flags : 0,
                                                  link : 0,
                                                  stack,
                                                  sigmask : mask,
                                                  reserved : [0; USER_SIGMASK_PADDING],
                                                  _pad_machine : [0; 8],
                                                  machine : encode_machine_context(context) },
                        lsx_info:
                            LoongArchContextInfo { magic : LOONGARCH_LSX_CTX_MAGIC,
                                                   size:
                                                       (core::mem::size_of::<LoongArchContextInfo>() +
                                                        core::mem::size_of::<LoongArchLsxContext>())
                                                       as u32,
                                                   padding : 0 },
                        lsx : encode_lsx_context(context),
                        end : LoongArchContextInfo::default() }
}

#[cfg(target_arch = "riscv64")]
fn restore_user_machine_context(frame : &UserRtSignalFrame) -> Option<SignalMachineContext> {
    Some(decode_machine_context(&frame.ucontext
                                      .machine))
}

#[cfg(target_arch = "loongarch64")]
fn restore_user_machine_context(frame : &UserRtSignalFrame) -> Option<SignalMachineContext> {
    let expected_size = (core::mem::size_of::<LoongArchContextInfo>() +
                         core::mem::size_of::<LoongArchLsxContext>())
                        as u32;
    if frame.lsx_info.magic != LOONGARCH_LSX_CTX_MAGIC ||
       frame.lsx_info.size != expected_size ||
       frame.end.magic != 0 ||
       frame.end.size != 0
    {
        return None;
    }
    Some(decode_machine_context(&frame.ucontext
                                      .machine,
                                &frame.lsx))
}

pub(crate) fn deliver_pending_signal(frame : *mut u8,
                                     restart : Option<(usize, SyscallArgs)>)
                                     -> Result<bool, ErrNo> {
    if let Some(process) = task::current_process_snapshot() {
        match process.state {
            task::ProcessState::Stopped { .. } => {
                if task::current_task_id().is_some_and(ipc::signal::take_sigkill) {
                    let task_id = task::current_task_id().ok_or(ErrNo::ESRCH)?;
                    let exit_code =
                        crate::sys::task::wait::signal_terminate_exit_code(ipc::signal::SIGKILL,
                                                                           task_id);
                    crate::sys::task::exit_group_with_wait_code(exit_code);
                    unreachable!("exit_group_with_wait_code must not return");
                }
                task::block_current(task::TaskWaitTarget::Manual);
            }
            task::ProcessState::Exiting(exit_code) | task::ProcessState::Exited(exit_code) => {
                crate::sys::task::exit_current_with_wait_code(exit_code);
                unreachable!("exit_current_with_wait_code must not return");
            }
            task::ProcessState::Running => {}
        }
    }
    let snapshot = ensure_current_signal_state()?;
    let effect = ipc::signal::take_deliverable(snapshot.task_id);
    let Some(effect) = effect else {
        return Ok(false);
    };
    let pending = match effect {
        SignalEffect::Handler(pending) => pending,
        SignalEffect::Terminate { signal } => {
            let exit_code =
                crate::sys::task::wait::signal_terminate_exit_code(signal, snapshot.task_id);
            crate::sys::task::exit_group_with_wait_code(exit_code);
            unreachable!("exit_group_with_wait_code must not return");
        }
        SignalEffect::Stop { signal } => {
            if task::mark_process_stopped(snapshot.pid, signal as u8).is_ok() {
                notify_parent_sigchld(snapshot.pid);
                task::wake_parent_child_waiters(snapshot.pid);
            }
            if let Some(task_ids) = task::task_ids_for_process(snapshot.pid) {
                for member in task_ids {
                    if member != snapshot.task_id {
                        task::request_task_reschedule(member);
                    }
                }
            }
            task::block_current(task::TaskWaitTarget::Manual);
            return Ok(false);
        }
        SignalEffect::Continue { .. } => return Ok(false),
    };

    let context = unsafe { &mut *(frame.cast::<ActiveTrapFrame>()) };
    let mut original = context.capture_signal_context();
    if pending.action.flags & ipc::signal::SA_RESTART != 0 {
        if let Some((syscall_nr, args)) = restart {
            ActiveTrapFrame::prepare_syscall_restart(&mut original,
                                                     syscall_nr,
                                                     args.as_regs(),
                                                     4);
        }
    }
    let alternate_stack = ipc::signal::alternate_stack(snapshot.task_id).map_err(|_| ErrNo::ESRCH)?;
    let interrupted_sp = TrapFrameRead::user_sp(context);
    let already_on_alternate =
        alternate_stack.active_frames != 0 || alternate_stack.contains(interrupted_sp);
    let switch_to_alternate = pending.action.flags & ipc::signal::SA_ONSTACK != 0 &&
                              alternate_stack.is_enabled() &&
                              !already_on_alternate;
    let stack_top = if switch_to_alternate {
        alternate_stack.sp
                       .checked_add(alternate_stack.size)
                       .ok_or(ErrNo::EFAULT)?
    } else {
        interrupted_sp
    };
    let frame_size = core::mem::size_of::<UserRtSignalFrame>();
    let frame_sp = stack_top.checked_sub(frame_size)
                            .map(|sp| sp & !0xF)
                            .ok_or(ErrNo::EFAULT)?;
    let frame_on_alternate = already_on_alternate || switch_to_alternate;
    let user_frame = build_user_signal_frame(user_siginfo(pending.signal, pending.source),
                                             signal_stack_for_user(alternate_stack,
                                                                   already_on_alternate),
                                             pending.previous_mask
                                                    .bits(),
                                             &original);
    copy_to_user_struct(frame_sp, &user_frame)?;
    ipc::signal::enter_signal_frame(snapshot.task_id, frame_on_alternate).map_err(|_| {
                                                                             ErrNo::ESRCH
                                                                         })?;

    let info_ptr = frame_sp;
    let ucontext_ptr = frame_sp + core::mem::offset_of!(UserRtSignalFrame, ucontext);
    let restorer = if pending.action
                             .restorer >
                      1 &&
                      pending.action
                             .restorer <
                      usize::MAX - 4096
    {
        pending.action
               .restorer
    } else {
        SIGNAL_TRAMPOLINE
    };
    context.prepare_signal_handler(pending.action
                                          .handler,
                                   restorer,
                                   frame_sp,
                                   pending.signal,
                                   info_ptr,
                                   ucontext_ptr);
    Ok(true)
}

pub(crate) fn restore_signal_frame(frame : *mut u8) -> Result<(), ErrNo> {
    let snapshot = ensure_current_signal_state()?;
    let context = unsafe { &mut *(frame.cast::<ActiveTrapFrame>()) };
    let frame_sp = TrapFrameRead::user_sp(context);
    if frame_sp & 0xF != 0 {
        return Err(ErrNo::EFAULT);
    }
    let user_frame = copy_from_user_struct::<UserRtSignalFrame>(frame_sp)?;
    let restored = restore_user_machine_context(&user_frame).ok_or(ErrNo::EFAULT)?;
    if !context.restore_signal_context(&restored) {
        return Err(ErrNo::EFAULT);
    }
    ipc::signal::leave_signal_frame(snapshot.task_id,
                                    SignalSet::from_bits(user_frame.ucontext
                                                                   .sigmask),
                                    frame_sp).map_err(|_| ErrNo::ESRCH)
}

fn signal_stack_for_user(stack : ipc::signal::AlternateSignalStack,
                         on_stack : bool)
                         -> UserSignalStack {
    if !stack.is_enabled() {
        UserSignalStack { sp : 0,
                          flags : SS_DISABLE,
                          padding : 0,
                          size : 0 }
    } else {
        UserSignalStack { sp : stack.sp,
                          flags : if on_stack { SS_ONSTACK } else { 0 },
                          padding : 0,
                          size : stack.size }
    }
}

pub(crate) fn sys_sigaltstack(args : SyscallArgs) -> UserRet {
    let new_stack_ptr = args.arg(0);
    let old_stack_ptr = args.arg(1);
    let task_id = match ensure_current_signal_state() {
        Ok(snapshot) => snapshot.task_id,
        Err(error) => return UserRet::from_error(error),
    };
    let current = match ipc::signal::alternate_stack(task_id) {
        Ok(stack) => stack,
        Err(_) => return UserRet::from_error(ErrNo::ESRCH),
    };
    if old_stack_ptr != 0 {
        let old = signal_stack_for_user(current, current.active_frames != 0);
        if let Err(error) = copy_to_user_struct(old_stack_ptr, &old) {
            return UserRet::from_error(error);
        }
    }
    if new_stack_ptr == 0 {
        return UserRet::from_success(0);
    }
    let requested = match copy_from_user_struct::<UserSignalStack>(new_stack_ptr) {
        Ok(stack) => stack,
        Err(error) => return UserRet::from_error(error),
    };
    let replacement = match parse_signal_stack(requested) {
        Ok(stack) => stack,
        Err(error) => return UserRet::from_error(error),
    };
    match ipc::signal::replace_alternate_stack(task_id, replacement) {
        Ok(_) => UserRet::from_success(0),
        Err(SignalError::AlternateStackActive) => UserRet::from_error(ErrNo::EPERM),
        Err(_) => UserRet::from_error(ErrNo::ESRCH),
    }
}

fn parse_signal_stack(stack : UserSignalStack) -> Result<ipc::signal::AlternateSignalStack, ErrNo> {
    if stack.flags == SS_DISABLE {
        return Ok(ipc::signal::AlternateSignalStack::default());
    }
    if stack.flags != 0 {
        return Err(ErrNo::EINVAL);
    }
    if stack.size < MINSIGSTKSZ {
        return Err(ErrNo::ENOMEM);
    }
    if stack.sp == 0 ||
       stack.sp
            .checked_add(stack.size)
            .is_none()
    {
        return Err(ErrNo::EINVAL);
    }
    Ok(ipc::signal::AlternateSignalStack { sp : stack.sp,
                                           size : stack.size,
                                           active_frames : 0 })
}
