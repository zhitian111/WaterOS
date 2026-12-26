//! 句柄由内核发布，handle == 0 表示未绑定。所有非零值都必须来自同一页表后端的
//! into_handle，不能接受用户输入的地址。页面释放后保留已销毁标志，拒绝过期句柄。

use crate::tlb::request_tlb_shootdown_targets;
use crate::{AddressSpace, PageTable};
use api_v0::addr::VirtAddr;
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::{MmError, MmResult};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use wateros_base::sync::MultiprocessorSafeCell;

/// 用同一个锁串行化地址翻译、VMA 状态与销毁。
pub struct UserAddressSpaceCell<P : PageTable> {
    /// 用户页表及其 VMA/帧状态，所有修改通过该锁串行化。
    inner : MultiprocessorSafeCell<AddressSpace<P>>,
    /// 是否已经进入销毁流程；置位后拒绝新的页表访问。
    dropped : AtomicBool,
    /// 所有可能缓存该 ASID TLB 项的 hart；ASID 有效期间只增不减。
    tlb_cpus : AtomicU64,
    token : usize,
}

impl<P : PageTable> UserAddressSpaceCell<P> {
    fn new(aspace : AddressSpace<P>) -> Self {
        let token = aspace.satp_value();
        Self { inner : MultiprocessorSafeCell::new(aspace),
               dropped : AtomicBool::new(false),
               tlb_cpus : AtomicU64::new(0),
               token }
    }

    fn is_dropped(&self) -> bool {
        self.dropped
            .load(Ordering::Acquire)
    }

    fn mark_dropped(&self) -> bool {
        !self.dropped
             .swap(true, Ordering::AcqRel)
    }

    /// 发布尚未调度的用户空间，返回内核内部使用的不透明句柄。
    pub fn into_handle(aspace : AddressSpace<P>) -> usize {
        alloc::boxed::Box::into_raw(alloc::boxed::Box::new(Self::new(aspace))) as usize
    }

    // SAFETY: 句柄只能来自同一实现的 into_handle。即便销毁页表也不会释放这个 cell。
    unsafe fn cell(handle : usize) -> Option<&'static Self> {
        (handle != 0).then(|| unsafe { &*(handle as *const Self) })
    }

    /// 销毁页表并回收 ASID。远端确认失败时隔离该编号，防止下一地址空间复用。
    pub fn destroy(handle : usize) {
        let Some(cell) = (unsafe { Self::cell(handle) }) else {
            return;
        };
        if !cell.mark_dropped() {
            return;
        }
        let cached = cell.tlb_cpus
                         .swap(0, Ordering::AcqRel);
        let asid = cell.inner
                       .exclusive_access()
                       .destroy_and_take_asid();
        if asid != P::KERNEL_ASID {
            P::flush_cached_asid(cell.token);
            if request_tlb_shootdown_targets(wateros_base::cpu::CpuMask::from_bits(cached)) {
                P::release_asid(asid);
            } else {
                log::warn!("[tlb] retiring ASID {} because shootdown did not complete",
                           asid);
            }
        }
    }

    /// 记录可能缓存转换的 CPU，首次使用时执行架构要求的本地失效。
    pub fn mark_active(handle : usize, cpu : wateros_base::cpu::CpuId) {
        let Some(cell) = (unsafe { Self::cell(handle) }) else {
            return;
        };
        if cell.is_dropped() || cpu.raw() >= u64::BITS as usize {
            return;
        }
        let cpu_bit = 1u64 << cpu.raw();
        let previous = cell.tlb_cpus
                           .fetch_or(cpu_bit, Ordering::AcqRel);
        if previous & cpu_bit == 0 {
            // 首次在本 hart 使用该 ASID：清除可能由复用遗留的项，同时使页表构造
            // 写入先于后续地址翻译可见。
            P::flush_cached_asid(cell.token);
        }
    }

    /// 离开地址空间不保证本地缓存已清空，因此不缩小 shootdown 目标集合。
    pub fn mark_inactive(_handle : usize, _cpu : wateros_base::cpu::CpuId) {
        // 页表切换不再全量刷新后，hart 离开地址空间并不代表其 TLB 中已无该 ASID。
        // 该位保持到地址空间销毁，保证页表修改与 ASID 回收会通知所有缓存 hart。
    }

    /// 在地址空间锁内构造只读映射快照。
    pub fn snapshot_user_mappings(
        handle : usize)
        -> MmResult<alloc::vec::Vec<api_v0::user_mapping::UserMappingSnapshot>> {
        Self::with_user_aspace_mut(handle, |aspace| {
            Ok(aspace.user_mapping_snapshot())
        })
    }

    fn request_tlb_shootdown(handle : usize) {
        let cached = unsafe { Self::cell(handle) }.map(|cell| {
                                                      cell.tlb_cpus
                                                          .load(Ordering::Acquire)
                                                  })
                                                  .unwrap_or(0);
        let _ = request_tlb_shootdown_targets(wateros_base::cpu::CpuMask::from_bits(cached));
    }

    #[inline]
    /// 在有效用户地址空间上执行 `f`；`handle == 0` 返回 [`MmError::InvalidAddress`]。
    pub fn with_user_aspace_mut<R>(handle : usize,
                                   f : impl FnOnce(&mut AddressSpace<P>) -> MmResult<R>)
                                   -> MmResult<R> {
        let cell = unsafe { Self::cell(handle) }.ok_or(MmError::InvalidAddress)?;
        if cell.is_dropped() {
            return Err(MmError::InvalidAddress);
        }
        let mut guard = cell.inner
                            .exclusive_access();
        if cell.is_dropped() {
            return Err(MmError::InvalidAddress);
        }
        f(&mut guard)
    }

    /// 即使闭包返回错误也刷新全部翻译。
    pub fn with_user_aspace_mut_and_flush<R>(handle : usize,
                                             f : impl FnOnce(&mut AddressSpace<P>) -> MmResult<R>)
                                             -> MmResult<R> {
        let result = Self::with_user_aspace_mut(handle, f);
        platform::arch::paging::flush_tlb_local(platform::arch::paging::TlbFlushRange::All);
        Self::request_tlb_shootdown(handle);
        result
    }

    /// 执行 `f`，仅在它报告 PTE 发生变化时失效地址空间。
    /// 错误仍保留保守刷新，因为 `f` 可能先修改了前面的 PTE，之后才发现后续页非法。
    pub fn with_user_aspace_mut_and_flush_if_changed<R>(handle : usize,
                                                        f : impl FnOnce(&mut AddressSpace<P>)
                                                               -> MmResult<(R, bool)>)
                                                        -> MmResult<R> {
        match Self::with_user_aspace_mut(handle, f) {
            Ok((value, false)) => Ok(value),
            Ok((value, true)) => {
                platform::arch::paging::flush_tlb_local(platform::arch::paging::TlbFlushRange::All);
                Self::request_tlb_shootdown(handle);
                Ok(value)
            }
            Err(error) => {
                platform::arch::paging::flush_tlb_local(platform::arch::paging::TlbFlushRange::All);
                Self::request_tlb_shootdown(handle);
                Err(error)
            }
        }
    }

    /// 执行 `f`，始终在本地失效故障页；仅在 `f` 报告 PTE 变化时通知其它 CPU。
    /// 共享地址空间必须无条件本地失效：另一 CPU 可能已解决 COW PTE 并完成远端 shootdown，
    /// 而本 CPU 正在进入同一写故障；此时页表已可写，但本 hart 仍可能持有导致 trap 的旧只读转换。
    pub fn with_user_aspace_mut_and_page_flush<R>(handle : usize,
                                                  page : usize,
                                                  f : impl FnOnce(&mut AddressSpace<P>)
                                                         -> MmResult<(R, bool)>)
                                                  -> MmResult<R> {
        let (value, changed) = Self::with_user_aspace_mut(handle, f)?;
        platform::arch::paging::flush_tlb_local(
        platform::arch::paging::TlbFlushRange::Page { addr: page },
    );
        if changed {
            Self::request_tlb_shootdown(handle);
        }
        Ok(value)
    }

    /// 基于父地址空间创建 COW 子空间，返回子句柄和硬件 token。
    pub fn fork_user_aspace(handle : usize) -> MmResult<(usize, usize)> {
        if handle == 0 {
            return Err(MmError::InvalidAddress);
        }
        let child = Self::with_user_aspace_mut_and_flush(handle, |parent| parent.fork_cow())?;
        let token = child.satp_value();
        Ok((Self::into_handle(child), token))
    }

    /// 其他 CPU 已经解决 COW 时，调用 CPU 可能仍持有只读转换。此时只需本地刷新。
    pub fn handle_cow_fault(handle : usize, addr : usize) -> MmResult<bool> {
        Self::with_user_aspace_mut_and_page_flush(handle, addr, |aspace| {
            let va = VirtAddr(addr);
            let changed = aspace.table
                                .handle_cow_fault_no_flush(va)?;
            let stale_writable = !changed &&
                                 aspace.leaf_page_perm(va.floor_page())?
                                       .is_some_and(|perm| perm.user() && perm.writable());
            Ok((changed || stale_writable, changed))
        })
    }
}
