//! 跨 CPU TLB 失效协议。内核只启用一个 MM 后端，所有地址空间共享请求序号与确认槽。

use core::sync::atomic::{AtomicUsize, Ordering};
use wateros_base_config::task::MAX_CPUS;

static TLB_SEQUENCE : AtomicUsize = AtomicUsize::new(0);
static TLB_PENDING : [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];
static TLB_COMPLETED : [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];
fn debug_cpu_id() -> usize { platform::arch::cpu::current_cpu_id().raw() }

static TLB_SHOOTDOWN_LOCK : debug::TrackedMutex<()> =
    debug::TrackedMutex::new((),
                             debug::DebugLockKind::AddressSpace,
                             debug_cpu_id);

/// syscall trap 期间全局中断处于关闭状态，不能直接无限自旋等待 shootdown 串行锁。
/// 否则两个共享地址空间的 CPU 可形成 A 持锁等待 B 的 TLB IPI 确认、B 关中断等待 A 释放锁的死锁。
/// 等锁期间主动消费本 CPU 已发布的请求，使 A 能完成并释放锁。稍后到达的 SSIP 仍会经过正常
/// trap 路径清除；由于 completed 已推进，不会重复刷新。
fn lock_tlb_shootdown() -> debug::TrackedMutexGuard<'static, ()> {
    let mut reported_wait = false;
    loop {
        if let Some(guard) = TLB_SHOOTDOWN_LOCK.try_lock() {
            return guard;
        }
        if debug::ENABLED && !reported_wait {
            let cpu = platform::arch::cpu::current_cpu_id().raw();
            let (kind, object) = TLB_SHOOTDOWN_LOCK.debug_identity();
            debug::lock_wait(cpu, 0, debug::NO_TASK, kind, object);
            reported_wait = true;
        }
        let _ = handle_tlb_shootdown_ipi();
        core::hint::spin_loop();
    }
}

pub(crate) fn request_tlb_shootdown_targets(mut targets : wateros_base::cpu::CpuMask) -> bool {
    // 串行化序列分配、pending 发布、IPI 投递和确认；没有该临界区时，
    // per-CPU pending 槽无法安全表示两个并发事务。
    let _request_guard = lock_tlb_shootdown();
    let current = platform::arch::cpu::current_cpu_id();
    targets =
        wateros_base::cpu::CpuMask::from_bits(targets.bits() & task::online_cpu_mask().bits());
    targets.remove(current);
    if targets.is_empty() {
        return true;
    }
    match platform::smp::flush_tlb_remote(targets) {
        Ok(()) => return true,
        Err(platform::smp::PlatformSmpError::Unsupported) => {}
        Err(error) => {
            log::warn!("[tlb] platform remote flush failed targets={:#x} error={:?}; falling \
                        back to software IPI",
                       targets.bits(),
                       error);
        }
    }
    let sequence = TLB_SEQUENCE.fetch_add(1, Ordering::AcqRel) + 1;
    let mut raw = targets.bits();
    while raw != 0 {
        let cpu = raw.trailing_zeros() as usize;
        raw &= raw - 1;
        if cpu < MAX_CPUS {
            TLB_PENDING[cpu].store(sequence, Ordering::Release);
        }
    }
    if let Err(error) = platform::smp::send_ipi(targets,
                                                platform::smp::IpiKind::TlbShootdown)
    {
        log::warn!("[tlb] shootdown IPI failed sequence={} targets={:#x} error={:?}",
                   sequence,
                   targets.bits(),
                   error);
        return false;
    }
    let mut completed = true;
    let mut raw = targets.bits();
    while raw != 0 {
        let cpu = raw.trailing_zeros() as usize;
        raw &= raw - 1;
        if cpu >= MAX_CPUS {
            continue;
        }
        let mut spins = 0usize;
        while TLB_COMPLETED[cpu].load(Ordering::Acquire) < sequence && spins < 10_000_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        if spins == 10_000_000 {
            log::warn!("[tlb] shootdown timeout cpu={} sequence={}",
                       cpu,
                       sequence);
            completed = false;
        }
    }
    completed
}

/// 刷新本 CPU 上挂起请求覆盖的 TLB 项，返回是否推进了确认序号。
pub fn handle_tlb_shootdown_ipi() -> bool {
    let cpu = platform::arch::cpu::current_cpu_id().raw();
    if cpu >= MAX_CPUS {
        return false;
    }
    let pending = TLB_PENDING[cpu].load(Ordering::Acquire);
    let completed = TLB_COMPLETED[cpu].load(Ordering::Relaxed);
    if pending <= completed {
        return false;
    }
    platform::arch::paging::flush_tlb_local(platform::arch::paging::TlbFlushRange::All);
    TLB_COMPLETED[cpu].store(pending, Ordering::Release);
    true
}
