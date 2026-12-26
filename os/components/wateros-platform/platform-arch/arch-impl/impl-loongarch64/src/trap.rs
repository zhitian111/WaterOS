//! LoongArch64 **异常入口与帧语义**：与 `asm/trap.S` 中 `__alltraps`
//! 保存顺序一致； `TrapContext` 字段与 CSR
//! 槽位（`prmd`/`era`/`estat`/`badv`）变更时必须同步汇编。
//!
//! **ABI**：用户态系统调用按 LoongArch Linux 约定使用 `$r4`–`r9` 为参数、`$r11`
//! 为 系统调用号；返回值写入 `$r4`（见 `TrapSyscallWrite`）。

use api_v0::kernel_trap;
use api_v0::trap::{
    Exception, Interrupt, SignalFrameCodec, SignalMachineContext, TrapCause, TrapFrameRead,
    TrapFrameWrite,
};
use core::arch::asm;
use syscall_api::{SyscallArgs, SyscallNumber, UserRet};

/// 字段顺序/大小必须与 `asm/trap.S` 的偏移保持一致。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrapContext {
    x : [usize; 32],
    prmd : usize,
    era : usize,
    estat : usize,
    badv : usize,
    return_address_space_token : usize,
    /// 32 个 128-bit LSX 向量寄存器，按每个寄存器低/高 64 位保存。
    lsx : [[u64; 2]; 32],
    /// 浮点控制状态；基础 FPR 是对应 LSX 寄存器的低 64 位。
    fcsr : usize,
    /// 浮点条件码 FCC0..FCC7，按 bit0..bit7 打包。
    fcc : usize,
    /// 保持 trap 帧和调用 Rust handler 时的 16 字节栈对齐。
    reserved : usize,
}

const _ : () = assert!(core::mem::size_of::<TrapContext>() == 832);
const _ : () = assert!(core::mem::offset_of!(TrapContext, fcsr) == 808);
const _ : () = assert!(core::mem::offset_of!(TrapContext, fcc) == 816);
const _ : () = assert!(core::mem::offset_of!(TrapContext, reserved) == 824);

/// 异常入口向量 CSR（`EENTRY`）：`trap.S` 中 `__alltraps` 的物理入口地址写入此
/// CSR。
const CSR_EENTRY : usize = 0xC;
const CSR_ASID : usize = 0x18;
const CSR_PWCL : usize = 0x1C;
const CSR_PWCH : usize = 0x1D;
const CSR_STLBPS : usize = 0x1E;
const CSR_TLBRENTRY : usize = 0x88;
const CSR_TLBREHI : usize = 0x8E;
#[cfg(not(feature = "loongson2k1000la"))]
const CSR_DMW0 : usize = 0x180;
const CSR_EUEN : usize = 0x2;
const LOONGARCH_PAGE_SIZE_BITS : usize = 12;
const LOONGARCH_PWCL_4K_3LEVEL : usize = 12 | (9 << 5) | (21 << 10) | (9 << 15);
const LOONGARCH_PWCH_4K_3LEVEL : usize = 30 | (9 << 6);
#[cfg(not(feature = "loongson2k1000la"))]
const LOONGARCH_DMW0_PLV0_CACHED : usize = 0x11;
/// `PRMD.PPLV`：返回后特权级域（与 `returns_to_user` 判定一致）。
const LOONGARCH_PRMD_PPLV_MASK : usize = 0x3;
/// `PRMD.PIE`：返回时全局中断使能快照位（与 `set_return_to_user_raw` 配合）。
const LOONGARCH_PRMD_PIE : usize = 1 << 2;
/// 用户态 PLV 编码（与手册中 PLV=3 对应；用于区分返回到用户还是内核）。
const LOONGARCH_USER_PLV : usize = 0x3;
/// `ESTAT.IS.TI`：定时器中断挂起位（与 `decode_loongarch64_trap_cause` 一致）。
const TIMER_INTERRUPT_PENDING : usize = 1 << 11;
/// `ESTAT.IS.IPI`：核间中断挂起位。
const IPI_INTERRUPT_PENDING : usize = 1 << 12;
/// `ESTAT.IS.HWI0..HWI7`：板级外部中断挂起位（LoongArch 位 2..=9）。
const EXTERNAL_INTERRUPT_PENDING : usize = 0b1111_1111 << 2;
/// 单次定时器中断后重新武装的切片长度（StableCounter
/// 刻度）；与调度策略相关，非用户 ABI。
const TIMER_SLICE_TICKS : u64 = 10_000_000;
/// `EUEN.FPE|SXE`：允许当前执行流使用基础浮点与 LSX 寄存器。
///
/// LSX 状态随用户 trap 帧保存和恢复，因此定时器抢占和跨核调度不会串改用户状态。
/// 基础浮点状态仍由现有信号上下文路径管理。
const LOONGARCH_EUEN_FPE_SXE : usize = (1 << 0) | (1 << 1);

/// 在共用入口（ECFG.VS=0）上，Ecode=0 表示中断。IS 反映当前电平，
/// 从 CPU 接受中断到汇编保存 ESTAT 之间，设备可以撤销请求。
#[inline]
fn withdrawn_interrupt(estat : usize, prmd : usize) -> bool {
    estat == 0 && prmd & LOONGARCH_PRMD_PIE != 0
}

#[inline]
fn decode_loongarch64_trap_cause(estat : usize) -> TrapCause {
    let ecode = (estat >> 16) & 0x3F;
    // 同步异常也可能同时观察到挂起的 HWI，此时必须先按 Ecode 处理异常。
    if ecode == 0 {
        let interrupt = if estat & IPI_INTERRUPT_PENDING != 0 {
            Interrupt::SupervisiorSoft
        } else if estat & TIMER_INTERRUPT_PENDING != 0 {
            Interrupt::SupervisiorTimer
        } else if estat & EXTERNAL_INTERRUPT_PENDING != 0 {
            Interrupt::SupervisiorExternel
        } else {
            Interrupt::Unsupported(estat)
        };
        return TrapCause::Interrupt(interrupt);
    }
    match ecode {
        1 | 7 | 8 => TrapCause::Exception(Exception::LoadPageFault),
        // ecode 2 = PIS (store invalid), ecode 4 = PME (page modified).
        2 | 4 => TrapCause::Exception(Exception::StorePageFault),
        3 | 6 => TrapCause::Exception(Exception::InstructionPageFault),
        // ALE: LA264 raises this for unaligned loads/stores when UAL is disabled.
        9 => TrapCause::Exception(Exception::AddressError),
        11 => TrapCause::Exception(Exception::UserEnvCall),
        12 => TrapCause::Exception(Exception::Breakpoint),
        13 => TrapCause::Exception(Exception::IllegalInstruction),
        other => TrapCause::Exception(Exception::Unsupported(other)),
    }
}


unsafe extern "C" {
    fn __alltraps();
    fn __tlb_refill();
}

/// `csrwr`：写 CSR 并返回旧值；此处丢弃旧值，仅作副作用写。
#[inline]
fn write_csr<const CSR: usize>(value : usize) {
    let old = value;
    unsafe {
        asm!("csrwr {0}, {1}", inout(reg) old => _, const CSR);
    }
}

/// 安装异常入口：将 `__alltraps` 写入 `EENTRY`（与 `trap.S` 中符号地址一致）。
pub fn init_trap() {
    let addr = __alltraps as *const () as usize;
    #[cfg(not(feature = "loongson2k1000la"))]
    write_csr::<CSR_DMW0>(LOONGARCH_DMW0_PLV0_CACHED);
    write_csr::<CSR_EENTRY>(addr);
    write_csr::<CSR_TLBRENTRY>(__tlb_refill as *const () as usize);
    write_csr::<CSR_STLBPS>(LOONGARCH_PAGE_SIZE_BITS);
    write_csr::<CSR_TLBREHI>(LOONGARCH_PAGE_SIZE_BITS);
    write_csr::<CSR_PWCL>(LOONGARCH_PWCL_4K_3LEVEL);
    write_csr::<CSR_PWCH>(LOONGARCH_PWCH_4K_3LEVEL);
    write_csr::<CSR_ASID>(0);
    write_csr::<CSR_EUEN>(LOONGARCH_EUEN_FPE_SXE);
    unsafe {
        asm!("invtlb 0, $zero, $zero");
    }
}

/// Emulate an integer unaligned access on LA264, whose UAL bit is disabled.
///
/// Instruction and data access must go through the caller-provided fallible
/// user-memory callbacks. A failed or cross-page access therefore returns
/// `false` instead of causing a nested kernel fault. LL/SC is deliberately not
/// emulated because byte copies cannot preserve its atomic reservation
/// semantics.
#[cfg(feature = "loongson2k1000la")]
fn read_unaligned_value<ReadUser>(read_user : &mut ReadUser,
                                  address : usize,
                                  size : usize)
                                  -> Option<usize>
where ReadUser : FnMut(usize, &mut [u8]) -> bool {
    let mut bytes = [0u8; core::mem::size_of::<usize>()];
    read_user(address, &mut bytes[..size]).then_some(usize::from_le_bytes(bytes))
}

#[cfg(feature = "loongson2k1000la")]
fn write_unaligned_value<WriteUser>(write_user : &mut WriteUser,
                                    address : usize,
                                    value : usize,
                                    size : usize)
                                    -> bool
where WriteUser : FnMut(usize, &[u8]) -> bool {
    write_user(address, &value.to_le_bytes()[..size])
}

#[cfg(feature = "loongson2k1000la")]
pub fn emulate_unaligned_access<ReadUser, WriteUser>(cx : &mut TrapContext,
                                                     mut read_user : ReadUser,
                                                     mut write_user : WriteUser)
                                                     -> bool
where ReadUser : FnMut(usize, &mut [u8]) -> bool,
      WriteUser : FnMut(usize, &[u8]) -> bool {
    let mut instruction = [0u8; core::mem::size_of::<u32>()];
    if !read_user(cx.era, &mut instruction) {
        return false;
    }
    let inst = u32::from_le_bytes(instruction) as usize;

    // 2RI12: ld/st.{b,h,w,d} with a signed 12-bit byte offset.
    let opcode10 = (inst >> 22) & 0x3ff;
    if (0xa0..=0xaa).contains(&opcode10) {
        let immediate = ((inst >> 10) & 0xfff) as isize;
        let immediate = if immediate & 0x800 != 0 { immediate - 0x1000 } else { immediate };
        let base = (inst >> 5) & 0x1f;
        let register = inst & 0x1f;
        let address = (cx.x[base] as isize).wrapping_add(immediate) as usize;
        let (size, store) = match opcode10 {
            0xa0 | 0xa8 => (1, false),
            0xa1 | 0xa9 => (2, false),
            0xa2 | 0xaa => (4, false),
            0xa3 => (8, false),
            0xa4 => (1, true),
            0xa5 => (2, true),
            0xa6 => (4, true),
            0xa7 => (8, true),
            _ => return false,
        };
        if store {
            if !write_unaligned_value(&mut write_user, address, cx.x[register], size) {
                return false;
            }
        } else {
            let Some(value) = read_unaligned_value(&mut read_user, address, size) else {
                return false;
            };
            let value = match opcode10 {
                0xa0 => (value as u8 as i8) as isize as usize,
                0xa1 => (value as u16 as i16) as isize as usize,
                0xa2 => (value as u32 as i32) as isize as usize,
                _ => value,
            };
            if register != 0 {
                cx.x[register] = value;
            }
        }
        cx.era = cx.era.wrapping_add(4);
        return true;
    }

    // 3R: indexed ldx/stx forms, including unsigned loads.
    let opcode17 = (inst >> 15) & 0x1ffff;
    if (0x7000..=0x7050).contains(&opcode17) {
        let index = (inst >> 10) & 0x1f;
        let base = (inst >> 5) & 0x1f;
        let register = inst & 0x1f;
        let address = cx.x[base].wrapping_add(cx.x[index]);
        let (size, store) = match opcode17 {
            0x7000 | 0x7040 => (1, false),
            0x7008 | 0x7048 => (2, false),
            0x7010 | 0x7050 => (4, false),
            0x7018 => (8, false),
            0x7020 => (1, true),
            0x7028 => (2, true),
            0x7030 => (4, true),
            0x7038 => (8, true),
            _ => return false,
        };
        if store {
            if !write_unaligned_value(&mut write_user, address, cx.x[register], size) {
                return false;
            }
        } else {
            let Some(value) = read_unaligned_value(&mut read_user, address, size) else {
                return false;
            };
            let value = match opcode17 {
                0x7000 => (value as u8 as i8) as isize as usize,
                0x7008 => (value as u16 as i16) as isize as usize,
                0x7010 => (value as u32 as i32) as isize as usize,
                _ => value,
            };
            if register != 0 {
                cx.x[register] = value;
            }
        }
        cx.era = cx.era.wrapping_add(4);
        return true;
    }

    // 2RI14: only ldptr/stptr are safe to emulate. LL/SC (0x20..=0x23)
    // requires architectural reservation semantics and is rejected above.
    let opcode8 = (inst >> 24) & 0xff;
    if (0x24..=0x27).contains(&opcode8) {
        let immediate = ((inst >> 10) & 0x3fff) as isize;
        let immediate = if immediate & 0x2000 != 0 { immediate - 0x4000 } else { immediate } << 2;
        let base = (inst >> 5) & 0x1f;
        let register = inst & 0x1f;
        let address = (cx.x[base] as isize).wrapping_add(immediate) as usize;
        let (size, store) = match opcode8 {
            0x24 => (4, false),
            0x25 => (4, true),
            0x26 => (8, false),
            0x27 => (8, true),
            _ => return false,
        };
        if store {
            if !write_unaligned_value(&mut write_user, address, cx.x[register], size) {
                return false;
            }
        } else {
            let Some(value) = read_unaligned_value(&mut read_user, address, size) else {
                return false;
            };
            let value = if size == 4 {
                (value as u32 as i32) as isize as usize
            } else {
                value
            };
            if register != 0 {
                cx.x[register] = value;
            }
        }
        cx.era = cx.era.wrapping_add(4);
        return true;
    }

    false
}

/// LoongArch64 当前不需要 RISC-V `SUM` 一类的用户页访问准备。
#[inline]
pub fn prepare_user_trap_frame_access() {}

/// PLV0 通过 DMW0 直接访问内核 RAM/MMIO，用户 trap 处理期间可以保留用户
/// PGDL。这样普通 syscall 返回同一地址空间时无需往返切换 PGDL 和清空 TLB。
#[inline]
pub const fn user_trap_requires_kernel_address_space() -> bool { false }

/// 当前 LoongArch64 trap 调度时间片长度。
#[inline]
pub const fn timer_slice_ticks() -> u64 { TIMER_SLICE_TICKS }

/// 汇编 `bl trap_entry_rust` 转入：在权威 trap 帧指针上完成 syscall / 定时器 /
/// 其它异常的组合层分发；本层只负责保持帧布局和解码语义。
///
/// # Safety
/// 仅由 `__alltraps` 传入本次异常已完整保存的、可独占访问的 trap 帧。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn trap_entry_rust(cx_ptr : *mut TrapContext) {
    // SAFETY: 汇编已按 TrapContext 布局写入 ESTAT 和 PRMD，仅读取本次快照。
    let cx = unsafe { &*cx_ptr };
    if withdrawn_interrupt(cx.estat, cx.prmd) {
        // 没有待确认的中断源。由汇编按原 ERA 和 PRMD 恢复，被重新置位的请求会再次进入。
        return;
    }
    kernel_trap::invoke_kernel_trap_handler(cx_ptr.cast());
}

impl TrapFrameRead for TrapContext {
    fn raw_cause(&self) -> usize { self.estat }

    fn trap_cause(&self) -> TrapCause { decode_loongarch64_trap_cause(self.estat) }

    fn fault_addr(&self) -> usize { self.badv }

    fn user_pc(&self) -> usize { self.era }

    fn user_sp(&self) -> usize { self.x[3] }

    fn user_tls(&self) -> usize { self.x[2] }

    fn returns_to_user(&self) -> bool {
        (self.prmd & LOONGARCH_PRMD_PPLV_MASK) == LOONGARCH_USER_PLV
    }

    fn return_address_space_token(&self) -> usize { self.return_address_space_token }
    fn syscall_args(&self) -> SyscallArgs {
        SyscallArgs::from_regs([self.x[4], self.x[5], self.x[6], self.x[7], self.x[8], self.x[9]])
    }
    fn syscall_nr(&self) -> SyscallNumber { SyscallNumber(self.x[11]) }
}


impl TrapFrameWrite for TrapContext {
    fn set_user_pc(&mut self, pc : usize) { self.era = pc; }

    fn add_user_pc(&mut self, bytes : usize) {
        self.era = self.era
                       .wrapping_add(bytes);
    }

    fn set_user_sp(&mut self, sp : usize) { self.x[3] = sp; }

    fn set_user_entry_args(&mut self, _argc : usize, _argv : usize, _envp : usize) {
        // Linux/LoongArch libc 从用户栈读 argc/argv/envp；a0 供动态链接器 rtld_fini，
        // 内核直接 exec 的静态程序须置 0。
        self.x[4] = 0;
    }

    fn set_return_to_user(&mut self) {
        self.prmd = (self.prmd & !(LOONGARCH_PRMD_PPLV_MASK | LOONGARCH_PRMD_PIE)) |
                    LOONGARCH_USER_PLV |
                    LOONGARCH_PRMD_PIE;
    }

    fn set_return_to_kernel(&mut self) { self.prmd &= !LOONGARCH_PRMD_PPLV_MASK; }
    fn set_return_address_space_token(&mut self, token : usize) {
        self.return_address_space_token = token;
    }
    fn set_syscall_ret(&mut self, ret : UserRet) { self.x[4] = ret.0 as usize; }
    fn set_user_tls(&mut self, tls : usize) {
        // LoongArch64 psABI：线程指针为 $r2。
        self.x[2] = tls;
    }
}


impl SignalFrameCodec for TrapContext {
    fn capture_signal_context(&self) -> SignalMachineContext {
        let mut fpregs = [0; 32];
        for (fpreg, vector) in fpregs.iter_mut()
                                     .zip(self.lsx.iter())
        {
            *fpreg = vector[0];
        }
        SignalMachineContext { gprs : self.x,
                               pc : self.era,
                               status : self.prmd,
                               fpregs,
                               fcsr : self.fcsr as u32,
                               fcc : self.fcc as u64,
                               vectors : self.lsx }
    }

    fn restore_signal_context(&mut self, context : &SignalMachineContext) -> bool {
        if context.pc == 0 || context.pc & 3 != 0 {
            return false;
        }
        self.x = context.gprs;
        self.x[0] = 0;
        self.era = context.pc;
        self.lsx = context.vectors;
        for (vector, fpreg) in self.lsx.iter_mut()
                                       .zip(context.fpregs.iter())
        {
            vector[0] = *fpreg;
        }
        self.fcsr = context.fcsr as usize;
        self.fcc = context.fcc as usize;
        self.set_return_to_user();
        true
    }

    fn prepare_signal_handler(&mut self,
                              handler : usize,
                              restorer : usize,
                              frame_sp : usize,
                              signal : usize,
                              siginfo : usize,
                              ucontext : usize) {
        self.x[1] = restorer;
        self.x[3] = frame_sp;
        self.x[4] = signal;
        self.x[5] = siginfo;
        self.x[6] = ucontext;
        self.era = handler;
        self.set_return_to_user();
    }

    fn prepare_syscall_restart(context : &mut SignalMachineContext,
                               syscall_nr : usize,
                               args : [usize; 6],
                               instruction_bytes : usize) {
        context.pc = context.pc
                            .wrapping_sub(instruction_bytes);
        context.gprs[4..10].copy_from_slice(&args);
        context.gprs[11] = syscall_nr;
    }
}

#[cfg(test)]
mod cause_tests {
    use super::*;

    #[test]
    fn only_an_empty_snapshot_with_interrupts_enabled_can_return_early() {
        assert!(withdrawn_interrupt(0, LOONGARCH_PRMD_PIE));
        assert!(!withdrawn_interrupt(0, 0));
        for bit in 0..usize::BITS {
            assert!(!withdrawn_interrupt(1 << bit, LOONGARCH_PRMD_PIE));
        }
        assert!(matches!(decode_loongarch64_trap_cause(1 << 10),
                         TrapCause::Interrupt(Interrupt::Unsupported(_))));
    }

    #[test]
    fn pending_external_interrupt_cannot_hide_a_synchronous_exception() {
        let hwi = 1 << 2;
        assert!(matches!(decode_loongarch64_trap_cause(hwi),
                         TrapCause::Interrupt(Interrupt::SupervisiorExternel)));
        assert!(matches!(decode_loongarch64_trap_cause((11 << 16) | hwi),
                         TrapCause::Exception(Exception::UserEnvCall)));
        assert!(matches!(decode_loongarch64_trap_cause((2 << 16) | hwi),
                         TrapCause::Exception(Exception::StorePageFault)));
        assert!(matches!(decode_loongarch64_trap_cause((63 << 16) | hwi),
                         TrapCause::Exception(Exception::Unsupported(63))));
    }
}
