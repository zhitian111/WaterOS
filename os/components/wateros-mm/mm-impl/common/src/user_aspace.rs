//! 进程、TCB、用户访问和 procfs 传递的是可过期编号，0 表示未绑定。
//! 表锁串行化发布、借用和 CPU 记账。写者持有控制块直到 TLB 通知完成，
//! 页表写回、附属资源回收和 shootdown 均在表锁与地址空间锁外完成。

mod registry;

use self::registry::{HandleSequence, Registry, SpaceSlot};
use crate::tlb::request_tlb_shootdown_targets;
use crate::{AddressSpace, PageTable};
use alloc::sync::Arc;
use api_v0::addr::VirtAddr;
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::{MmError, MmResult};
use core::sync::atomic::{AtomicU64, Ordering};
use platform::arch::{interrupt, paging};
use wateros_base::cpu::{CpuId, CpuMask};

static HANDLES : HandleSequence = HandleSequence::new();
static SPACES : spin::Mutex<Registry> = spin::Mutex::new(Registry::new());

/// 调度器在关中断且持调度锁时也会访问该表。锁内不能取地址空间锁、
/// 调用调度器或析构最后一个 Arc。将摘下的引用作为返回值交给锁外调用方。
fn with_registry<R>(f : impl FnOnce(&mut Registry) -> R) -> R {
    let state = interrupt::read_global_interrupt_state().expect("MM requires local IRQ state");
    interrupt::disable_global_interrupt().expect("MM requires local IRQ masking");
    let result = f(&mut SPACES.lock());
    interrupt::restore_global_interrupt_state(state).expect("MM requires local IRQ restoration");
    result
}

/// 注册表和需要 TLB 失效的操作共同持有控制块。仅普通访问的代码（例如 procfs）
/// 只借内层槽位，不能在文件系统等调用方的锁上下文中接手回收、写回与 shootdown。
pub struct UserAddressSpaceCell<P : PageTable> {
    handle : usize,
    inner : Arc<SpaceSlot<AddressSpace<P>>>,
    /// 所有可能缓存该 ASID TLB 项的 CPU，与注册表中当前运行的 CPU 集分开记账。
    tlb_cpus : AtomicU64,
    token : usize,
}

impl<P : PageTable> Drop for UserAddressSpaceCell<P> {
    fn drop(&mut self) {
        // 最后一个运行 CPU 已离开，写者已完成通知。take 只等待进入闭包的读者，
        // 在以下清理操作前释放地址空间锁。只有本析构入口可取出页表。
        let mut space = self.inner
                            .take()
                            .expect("address space reclaimed twice");
        api_v0::user_aspace_lifecycle::release_address_space_attachments(self.handle);
        let asid = space.destroy_and_take_asid();
        if asid != P::KERNEL_ASID {
            P::flush_cached_asid(self.token);
            if self.request_tlb_shootdown() {
                P::release_asid(asid);
            } else {
                log::warn!("[tlb] retiring ASID {} because shootdown did not complete",
                           asid);
            }
        }
    }
}

impl<P : PageTable> UserAddressSpaceCell<P> {
    /// 发布新空间，返回不复用的内核句柄。编号耗尽时未发布的地址空间由调用栈回收。
    pub fn into_handle(aspace : AddressSpace<P>) -> MmResult<usize> {
        let handle = HANDLES.next()
                            .ok_or(MmError::OutOfMemory)?;
        let cell = Arc::new(Self { handle,
                                   token : aspace.satp_value(),
                                   inner : Arc::new(SpaceSlot::new(aspace)),
                                   tlb_cpus : AtomicU64::new(0) });
        with_registry(|spaces| spaces.publish(handle, cell));
        Ok(handle)
    }

    fn acquire(handle : usize) -> MmResult<Arc<Self>> {
        with_registry(|spaces| spaces.acquire(handle)).ok_or(MmError::InvalidAddress)
    }

    /// 立即拒绝新借用。尚有 CPU 使用时，最后的 leave 负责摘表。
    pub fn destroy(handle : usize) { drop(with_registry(|spaces| spaces.retire::<Self>(handle))); }

    /// 调度器持锁时只记账并在首次使用时失效本地旧转换。
    pub fn mark_active(handle : usize, cpu : CpuId) {
        if cpu.raw() >= u64::BITS as usize {
            return;
        }
        let bit = 1u64 << cpu.raw();
        let Some(cell) = with_registry(|spaces| spaces.enter::<Self>(handle, bit)) else {
            return;
        };
        if cell.tlb_cpus
               .fetch_or(bit, Ordering::AcqRel) &
           bit ==
           0
        {
            P::flush_cached_asid(cell.token);
        }
    }

    /// 切栈或 exec 更新完成后由本 CPU 在调度锁外调用。LoongArch 的用户 trap
    /// 仍可能沿用用户 PGDL，必须先切回常驻内核页表，才可交出最后一个活动引用。
    pub fn mark_inactive(handle : usize, cpu : CpuId) {
        if cpu.raw() >= u64::BITS as usize {
            return;
        }
        let kernel = api_v0::kernel_satp::get();
        if !platform::arch::trap::user_trap_requires_kernel_address_space() &&
           paging::active_address_space_token() != kernel
        {
            paging::activate_address_space_token_and_flush(kernel);
        }
        drop(with_registry(|spaces| spaces.leave::<Self>(handle, 1u64 << cpu.raw())));
    }

    /// 在地址空间锁内构造只读映射快照。
    pub fn snapshot_user_mappings(
        handle : usize)
        -> MmResult<alloc::vec::Vec<api_v0::user_mapping::UserMappingSnapshot>> {
        Self::with_user_aspace_mut(handle, |aspace| {
            Ok(aspace.user_mapping_snapshot())
        })
    }


    fn request_tlb_shootdown(&self) -> bool {
        request_tlb_shootdown_targets(CpuMask::from_bits(self.tlb_cpus
                                                             .load(Ordering::Acquire)))
    }

    fn access<R>(&self, f : impl FnOnce(&mut AddressSpace<P>) -> MmResult<R>) -> MmResult<R> {
        self.inner
            .access(f)
            .ok_or(MmError::InvalidAddress)?
    }

    /// 在有效空间上执行闭包。未绑定、已注销和后端不符的句柄均返回 InvalidAddress。
    pub fn with_user_aspace_mut<R>(handle : usize,
                                   f : impl FnOnce(&mut AddressSpace<P>) -> MmResult<R>)
                                   -> MmResult<R> {
        // 表锁内从控制块借出槽位，临时控制块引用也在此处归还。注册表仍持有
        // 一份强引用，故此处不能成为最后一次析构。离开表锁后才能取地址空间锁。
        let slot = with_registry(|spaces| {
                       spaces.acquire::<Self>(handle)
                             .map(|cell| cell.inner.clone())
                   }).ok_or(MmError::InvalidAddress)?;
        slot.access(f)
            .ok_or(MmError::InvalidAddress)?
    }

    /// 即使闭包返回错误也刷新全部翻译。
    pub fn with_user_aspace_mut_and_flush<R>(handle : usize,
                                             f : impl FnOnce(&mut AddressSpace<P>) -> MmResult<R>)
                                             -> MmResult<R> {
        Self::with_user_aspace_mut_and_flush_if_changed(handle, |aspace| {
            f(aspace).map(|result| (result, true))
        })
    }

    /// 错误仍保留保守刷新，因为闭包可能先修改了前面的 PTE，之后才发现后续页非法。
    pub fn with_user_aspace_mut_and_flush_if_changed<R>(handle : usize,
                                                        f : impl FnOnce(&mut AddressSpace<P>)
                                                               -> MmResult<(R, bool)>)
                                                        -> MmResult<R> {
        let cell = Self::acquire(handle)?;
        let result = cell.access(f);
        if !matches!(result, Ok((_, false))) {
            paging::flush_tlb_local(paging::TlbFlushRange::All);
            cell.request_tlb_shootdown();
        }
        result.map(|(value, _)| value)
    }

    /// 执行 `f`，始终在本地失效故障页；仅在 `f` 报告 PTE 变化时通知其它 CPU。
    /// 共享地址空间必须无条件本地失效：另一 CPU 可能已解决 COW PTE 并完成远端 shootdown，
    /// 而本 CPU 正在进入同一写故障；此时页表已可写，但本 hart 仍可能持有导致 trap 的旧只读转换。
    pub fn with_user_aspace_mut_and_page_flush<R>(handle : usize,
                                                  page : usize,
                                                  f : impl FnOnce(&mut AddressSpace<P>)
                                                         -> MmResult<(R, bool)>)
                                                  -> MmResult<R> {
        let cell = Self::acquire(handle)?;
        let (value, changed) = cell.access(f)?;
        paging::flush_tlb_local(paging::TlbFlushRange::Page { addr : page });
        if changed {
            cell.request_tlb_shootdown();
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
        Ok((Self::into_handle(child)?, token))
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

#[cfg(feature = "self_test")]
impl<P : PageTable> UserAddressSpaceCell<P> {
    /// 启动期运行，要求已安装页表和调度器，期间没有并行发布其它用户映像。
    pub fn test_lifetime() {
        let cpu = platform::arch::cpu::current_cpu_id();
        let count = || with_registry(|spaces| spaces.len());
        let initial = count();
        let mut stale = 0;
        for _ in 0..16 {
            let space = AddressSpace::new().expect("address-space self-test allocation");
            let parent = Self::into_handle(space).expect("address-space self-test publish");
            let (child, token) =
                Self::fork_user_aspace(parent).expect("address-space self-test fork");
            assert_eq!(count(), initial + 2);
            assert!(Self::acquire(stale).is_err());
            let writer = Self::acquire(child).expect("live child handle");
            let delayed = writer.inner.clone();
            let weak = Arc::downgrade(&writer);
            Self::mark_active(child, cpu);
            Self::destroy(child);
            Self::destroy(child);
            assert!(matches!(Self::snapshot_user_mappings(child),
                             Err(MmError::InvalidAddress)));
            assert_eq!(count(), initial + 2);
            Self::mark_inactive(child, cpu);
            assert_eq!(count(), initial + 1);
            assert_eq!(writer.access(|a| Ok(a.satp_value())),
                       Ok(token));
            drop(writer);
            assert!(delayed.access(|_| ())
                           .is_none());
            assert!(weak.upgrade()
                        .is_none());
            let owner = Arc::downgrade(&Self::acquire(parent).expect("live parent handle"));
            Self::destroy(parent);
            assert!(owner.upgrade()
                         .is_none());
            assert_eq!(count(), initial);
            stale = child;
        }
        log::info!("[mm] address-space lifetime: 16 rounds, live handles back to {initial}");
    }
}
