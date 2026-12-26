//! 进程地址空间的生命周期。页表负责硬件格式，本层负责地址布局、VMA 与资源释放顺序。

use crate::{handle_vma_fault, VmaSet};
use alloc::vec::Vec;
use api_v0::addr::{PhysAddr, PhysPageNum, VirtAddr, VirtPageNum};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::MmResult;
use api_v0::mmap::PageFaultAccess;
use api_v0::perm::PagePerm;

/// 架构遍历得到的用户叶页。COW 叶的权限已还原为用户看到的语义权限。
pub struct UserLeafPage {
    pub addr : usize,
    pub perm : PagePerm,
}

/// MM 实现内部的硬件边界，不扩充稳定的 AddressSpaceOps 契约。
///
/// # Safety
/// 实现必须拥有独立的根页表、正确报告叶页的物理地址和权限，并在 fork 和拆表时
/// 按 VMA 所有权处理帧引用。硬件访问同一页表时，调用者持有地址空间锁，
/// 修改后由调用路径执行对应的本地和远端 TLB 失效。
pub unsafe trait PageTable: AddressSpaceOps + Sized + Send + Sync + 'static {
    /// 可映射用户地址的上界，不含端点。
    const USER_VA_LIMIT : usize;
    /// ASID 0 保留给内核或硬件不支持 ASID 时的用户空间。
    const KERNEL_ASID : u16;
    fn allocate_asid() -> MmResult<u16>;
    fn release_asid(asid : u16);
    /// 首次在 CPU 上激活或回收 ASID 时清除本地旧转换。
    fn flush_cached_asid(token : usize);
    fn allocate(asid : u16) -> MmResult<Self>;
    /// 复制页树，共享只读和 COW 页。失败时由调用方释放已挂接的子树。
    fn fork_into(&mut self, child : &mut Self, vmas : &VmaSet) -> MmResult<()>;
    /// 释放页表并取走 ASID。先前已经拆表时返回内核 ASID。
    fn destroy(&mut self, vmas : &VmaSet) -> u16;
    fn user_leaves(&self) -> Vec<UserLeafPage>;
    /// 若区间内存在用户页表中的内核保留映射，返回最后一个保留页的末端。
    fn kernel_reserved_overlap_end(&self, _start : VirtAddr, _end : VirtAddr) -> Option<VirtAddr> {
        None
    }
    /// 每个目录页的表项数。连续 VPN 跨过同级目录边界时才需再次预留该级目录。
    const TABLE_ENTRIES : usize;
    /// 硬件 refill 不能越过空目录时，lazy VMA 也要预留到叶表的路径。
    const LAZY_NEEDS_PATHS : bool = false;
    /// 返回当前 VPN 缺少的目录页数。中途遇到大页必须在修改前拒绝。
    fn missing_table_levels(&self, vpn : VirtPageNum) -> MmResult<usize>;
    /// 从预留的零页安装目录，不能临时分配。调用者须在同一独占期内预检并备足帧。
    fn install_reserved_path(&mut self, vpn : VirtPageNum, frames : &mut Vec<PhysPageNum>);
    /// 需要预建 refill 目录的架构在此准备，保留无效的叶 PTE。
    fn ensure_lazy_refill_paths(&mut self, _start : VirtAddr, _end : VirtAddr) -> MmResult<()> {
        Ok(())
    }
    /// 内核设备窗口，平台有特殊缓存属性时由后端覆盖。
    fn map_mmio_page_to_ppn(&mut self,
                            vpn : VirtPageNum,
                            ppn : PhysPageNum,
                            perm : PagePerm)
                            -> MmResult<()> {
        self.map_page_to_ppn(vpn, ppn, perm)
    }
    fn translate_addr_with_perm(&self, va : VirtAddr) -> MmResult<Option<(PhysAddr, PagePerm)>>;
    fn handle_cow_page(&mut self, vpn : VirtPageNum) -> MmResult<bool>;
    fn handle_cow_fault_no_flush(&mut self, addr : VirtAddr) -> MmResult<bool> {
        self.handle_cow_page(addr.floor_page())
    }
    /// 只处理不属于共享 VMA 的叶子，必要时复制共享物理帧。
    fn ensure_private_leaf(&mut self, vpn : VirtPageNum) -> MmResult<bool>;
}

/// 一个地址空间独占一棵硬件页表和一份用户映射元数据。
pub struct AddressSpace<P : PageTable> {
    pub(crate) table : P,
    /// 用户堆起点（页对齐，位于 ELF 镜像尾之后）。
    pub(crate) user_brk_start : VirtAddr,
    /// 当前 program break（堆尾上界，可非页对齐）。
    pub(crate) user_brk_current_end : VirtAddr,
    /// `brk` 允许增长到的最大虚拟地址（不含）。
    pub(crate) user_brk_max : VirtAddr,
    /// 匿名 `mmap` bump 指针（下一段匿名映射的起始 VA）。
    pub(crate) mmap_anon_cursor : VirtAddr,
    /// 文件 `mmap` bump 指针（与匿名区分离，避免交错碎片）。
    pub(crate) mmap_file_cursor : VirtAddr,
    /// mmap arena 起点，用于 first-fit 复用 `munmap` 后的空洞。
    pub(crate) mmap_base : VirtAddr,
    /// 用户栈保留区，可由合法读/写缺页按需补页。
    pub(crate) user_stack_bottom : VirtAddr,
    pub(crate) user_stack_top : VirtAddr,
    /// 地址空间内所有用户虚拟区间的唯一语义注册表。
    pub(crate) vmas : VmaSet,
}


// SAFETY: 用户空间经 SpaceSlot 共享，内核空间经 MultiprocessorSafeCell 共享。
// 锁串行化页表、VMA 和其中非 Send 的加载器。未发布的地址空间由构造者独占。
unsafe impl<P : PageTable> Send for AddressSpace<P> {}
unsafe impl<P : PageTable> Sync for AddressSpace<P> {}

impl<P : PageTable> AddressSpace<P> {
    /// 创建用户空间。分配根页表失败时立即归还未安装的 ASID。
    pub fn new() -> MmResult<Self> {
        let asid = P::allocate_asid()?;
        match P::allocate(asid) {
            Ok(table) => Ok(Self::empty(table)),
            Err(error) => {
                P::release_asid(asid);
                Err(error)
            }
        }
    }

    /// 创建内核空间，不占用用户 ASID。
    pub fn new_kernel() -> MmResult<Self> { Ok(Self::empty(P::allocate(P::KERNEL_ASID)?)) }

    fn empty(table : P) -> Self {
        Self { table,
               user_brk_start : VirtAddr(0),
               user_brk_current_end : VirtAddr(0),
               user_brk_max : VirtAddr(0),
               mmap_anon_cursor : VirtAddr(0),
               mmap_file_cursor : VirtAddr(0),
               mmap_base : VirtAddr(0),
               user_stack_bottom : VirtAddr(0),
               user_stack_top : VirtAddr(0),
               vmas : VmaSet::new() }
    }

    /// 按板级内存属性建立内核设备映射，不通过用户映射路径分配 RAM 帧。
    pub fn map_mmio_page_to_ppn(&mut self,
                                vpn : VirtPageNum,
                                ppn : PhysPageNum,
                                perm : PagePerm)
                                -> MmResult<()> {
        self.table
            .map_mmio_page_to_ppn(vpn, ppn, perm)
    }

    /// 先复制 VMA 加载器，再复制页表。失败的子树从未装入 CPU，能直接回收 ASID。
    pub fn fork_cow(&mut self) -> MmResult<Self> {
        let vmas = self.vmas
                       .duplicate()?;
        let mut child = Self::new()?;
        if let Err(error) = self.table
                                .fork_into(&mut child.table, &self.vmas)
        {
            // 尚未发布子 VMA，不可触发一次额外共享文件写回。用父 VMA 辨别外部页。
            let asid = child.table
                            .destroy(&self.vmas);
            P::release_asid(asid);
            return Err(error);
        }
        platform::arch::paging::flush_address_space_translations();
        child.user_brk_start = self.user_brk_start;
        child.user_brk_current_end = self.user_brk_current_end;
        child.user_brk_max = self.user_brk_max;
        child.mmap_anon_cursor = self.mmap_anon_cursor;
        child.mmap_file_cursor = self.mmap_file_cursor;
        child.mmap_base = self.mmap_base;
        child.user_stack_bottom = self.user_stack_bottom;
        child.user_stack_top = self.user_stack_top;
        child.vmas = vmas;
        Ok(child)
    }

    /// 已发布的空间由句柄层在远端 TLB 失效完成后才归还 ASID。
    pub(crate) fn destroy_and_take_asid(&mut self) -> u16 {
        if let Err(error) = self.sync_shared_file_vmas(VirtAddr(0), VirtAddr(P::USER_VA_LIMIT)) {
            log::warn!("[mm] shared file writeback during address-space destroy failed: {error:?}");
        }
        let asid = self.table
                       .destroy(&self.vmas);
        drop(self.vmas.take());
        asid
    }

    /// 对 COW 写故障执行本地刷新。跨核 trap 路径改由句柄层统一安排刷新。
    pub fn handle_cow_fault(&mut self, fault_addr : VirtAddr) -> MmResult<bool> {
        let changed = self.table
                          .handle_cow_page(fault_addr.floor_page())?;
        if changed {
            platform::arch::paging::flush_address_space_translations();
        }
        Ok(changed)
    }


    /// 处理用户惰性缺页，命中时始终刷新发生故障的本地页。
    pub fn handle_vma_page_fault<A>(&mut self,
                                    allocator : &mut A,
                                    fault_addr : VirtAddr,
                                    access : PageFaultAccess)
                                    -> MmResult<bool>
        where A : api_v0::frame_allocator::PhysicalFrameAllocator<FrameId = PhysPageNum>
    {
        let page = fault_addr.floor_page()
                             .start_addr();
        let handled = handle_vma_fault(self, allocator, fault_addr, access)?;
        if handled {
            platform::arch::paging::flush_tlb_local(
                platform::arch::paging::TlbFlushRange::Page { addr : page.0 });
        }
        Ok(handled)
    }


    /// MAP_SHARED 和外部对象必须保留原物理页，只有私有页可触发复制。
    pub fn ensure_private_for_write(&mut self, vpn : VirtPageNum) -> MmResult<bool> {
        if self.shared_vma_contains(vpn.start_addr()) {
            return Ok(self.translate_addr(vpn.start_addr())?
                          .is_some());
        }
        self.table
            .ensure_private_leaf(vpn)
    }
}

impl<P : PageTable> Drop for AddressSpace<P> {
    fn drop(&mut self) {
        // 未发布的空间不可能留下远端 TLB；已发布的空间在句柄销毁时已取走 ASID。
        let asid = self.destroy_and_take_asid();
        P::release_asid(asid);
    }
}

impl<P : PageTable> AddressSpaceOps for AddressSpace<P> {
    fn satp_value(&self) -> usize {
        self.table
            .satp_value()
    }
    fn map_page_to_ppn(&mut self,
                       vpn : VirtPageNum,
                       ppn : PhysPageNum,
                       perm : PagePerm)
                       -> MmResult<()> {
        self.table
            .map_page_to_ppn(vpn, ppn, perm)
    }
    fn unmap_page_to_ppn(&mut self, vpn : VirtPageNum) -> MmResult<Option<PhysPageNum>> {
        self.table
            .unmap_page_to_ppn(vpn)
    }
    fn protect_page(&mut self, vpn : VirtPageNum, perm : PagePerm) -> MmResult<()> {
        self.table
            .protect_page(vpn, perm)
    }
    fn translate_addr(&self, va : VirtAddr) -> MmResult<Option<PhysAddr>> {
        self.table
            .translate_addr(va)
    }
    fn leaf_page_perm(&self, vpn : VirtPageNum) -> MmResult<Option<PagePerm>> {
        self.table
            .leaf_page_perm(vpn)
    }
}
