//! LoongArch64 三级页表与 **4 KiB 叶子页** 实现；仅本 crate
//! 内部可见，不通过聚合层对外暴露。
//!
//! ## 物理访问假设
//!
//! [`table_mut`] 将 PPN 转为指针读写页表，要求 **PPN
//! 对应物理内存在内核视角下可直接访问** （常见 bring-up：内核恒等映射
//! RAM/MMIO）。若改为偏移映射，必须同步改写该路径。
//!
//! ## 与 trap / 访问位
//!
//! 可写映射预先置 PTE **D** 位（脏位），只读映射必须保持 D=0，确保用户 store
//! 触发 Page Modified 异常并进入权限/COW 处理。

extern crate alloc;

use alloc::vec::Vec;

use api_v0::addr::{PhysAddr, PhysPageNum, VirtAddr, VirtPageNum, PAGE_SIZE};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::{MmError, MmResult};

use api_v0::perm::PagePerm;

use frame_alloctor::{
    frame_alloc_result, frame_alloc_zeroed_result, frame_dealloc_result, frame_inc_ref,
    frame_ref_count,
};
use impl_common::{AddressSpace, PageTable, UserLeafPage, VmArea, VmaSet};
pub(crate) use impl_common::{VmaBacking, VmaSharing};

/// 高 cached/uncached 段窗口只保留高 16 位；低 48 位是物理地址。
const LOONGARCH64_PHYS_ADDR_MASK : usize = 0x0000_FFFF_FFFF_FFFF;
#[cfg(feature = "loongson2k1000la")]
const LOONGARCH64_WINDOW_BASE_MASK : usize = 0xFFFF_0000_0000_0000;

#[inline]
fn kernel_va_window_base() -> usize {
    #[cfg(feature = "loongson2k1000la")]
    {
        // 2K1000 DMW1 is the cached direct-memory window. Keep this fixed
        // instead of deriving it from `kernel_start` in trap/page-fault paths.
        return 0x9000_0000_0000_0000;
    }
    #[cfg(not(feature = "loongson2k1000la"))]
    {
        0
    }
}

#[inline]
fn phys_to_kernel_va(pa : usize) -> usize {
    kernel_va_window_base() | (pa & LOONGARCH64_PHYS_ADDR_MASK)
}

/// LoongArch 页表项 MAT（Memory Access Type）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemoryAccessType {
    #[cfg(feature = "loongson2k1000la")]
    StronglyOrderedUncached = 0,
    CoherentCached = 1,
}

impl MemoryAccessType {
    #[inline]
    const fn pte_bits(self) -> usize { (self as usize) << 4 }
}

/// LoongArch64 PTE 标志位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LoongArch64PteFlags(usize);

impl LoongArch64PteFlags {
    const V : Self = Self(1 << 0); // Valid
    const D : Self = Self(1 << 1); // Dirty
                                   // 位 [2:3] 表示 PLV（特权级）。
                                   // 位 [4:5] 表示 MAT（内存访问类型）。
    const P : Self = Self(1 << 7); // Present (physical page exists)
    const W : Self = Self(1 << 8); // Writable
    const COW : Self = Self(1 << 9);
    const COW_WAS_WRITABLE : Self = Self(1 << 10);
    const NR : Self = Self(1 << 61); // Not Readable
    const NX : Self = Self(1 << 62); // Not Executable
    const RPLV : Self = Self(1 << 63); // Restricted PLV, reserved for future

    /// PLV = 3（用户态可访问）。
    const PLV_USER : usize = 3usize << 2;
    const PLV_MASK : usize = 3usize << 2;

    #[inline]
    const fn bits(self) -> usize { self.0 }

    #[inline]
    const fn is_valid(self) -> bool { (self.0 & Self::V.0) != 0 }

    #[inline]
    const fn is_present(self) -> bool { (self.0 & Self::P.0) != 0 }

    /// 判断是否为叶子页表项：LoongArch 普通页 PTE 使用 P 位表示物理页存在；
    /// 非叶目录项是纯物理地址，不能设置 V/P 等低位标志，否则硬件 LDDIR 会把
    /// 这些低位当作下一级表基址的一部分。
    #[inline]
    const fn is_leaf(self) -> bool { self.is_valid() && self.is_present() }

    #[inline]
    const fn writable(self) -> bool { (self.0 & Self::W.0) != 0 }

    #[inline]
    const fn dirty(self) -> bool { (self.0 & Self::D.0) != 0 }

    #[inline]
    const fn user(self) -> bool { (self.0 & Self::PLV_MASK) == Self::PLV_USER }

    #[inline]
    const fn cow(self) -> bool { (self.0 & Self::COW.0) != 0 }

    #[inline]
    const fn cow_was_writable(self) -> bool { (self.0 & Self::COW_WAS_WRITABLE.0) != 0 }

    #[inline]
    fn prepare_cow(self) -> Self {
        let mut f = self;
        // LoongArch 的 W/P 是软件页表遍历辅助位，不会进入 TLB 权限检查；
        // 清 D 位让用户 store 触发 PME，再由 trap 路径完成写时复制。
        f.0 &= !(Self::W.0 | Self::D.0);
        f.0 |= Self::COW.0 | Self::COW_WAS_WRITABLE.0;
        f
    }

    #[inline]
    fn clear_cow(self) -> Self { Self(self.0 & !(Self::COW.0 | Self::COW_WAS_WRITABLE.0)) }

    #[inline]
    fn restore_cow_writable(self) -> Self {
        let mut f = self.clear_cow();
        f.0 |= Self::W.0 | Self::D.0;
        f
    }

    /// 从 [`PagePerm`] 构造普通 RAM 的 PTE 标志。
    #[inline]
    fn from_perm(perm : PagePerm) -> Self {
        Self::from_perm_with_mat(perm, MemoryAccessType::CoherentCached)
    }

    /// 从 [`PagePerm`] 构造强序非缓存 MMIO 的 PTE 标志。
    #[inline]
    fn from_mmio_perm(perm : PagePerm) -> Self {
        #[cfg(feature = "loongson2k1000la")]
        {
            Self::from_perm_with_mat(perm,
                                     MemoryAccessType::StronglyOrderedUncached)
        }
        #[cfg(not(feature = "loongson2k1000la"))]
        {
            Self::from_perm_with_mat(perm, MemoryAccessType::CoherentCached)
        }
    }

    #[inline]
    fn from_perm_with_mat(perm : PagePerm, mat : MemoryAccessType) -> Self {
        let mut f = Self::V; // 页表项始终有效。
        f.0 |= Self::P.0; // 物理页已存在。
        f.0 |= mat.pte_bits();
        if perm.user() {
            f.0 |= Self::PLV_USER; // PLV = 3。
        }
        // 否则保持 PLV=0，仅内核可访问。
        if perm.writable() {
            f.0 |= Self::W.0 | Self::D.0;
        }
        if !perm.readable() {
            f.0 |= Self::NR.0;
        }
        if !perm.executable() {
            f.0 |= Self::NX.0;
        }
        f
    }

    #[inline]
    fn to_page_perm(self) -> PagePerm {
        let mut p = PagePerm::empty();
        if (self.0 & Self::NR.0) == 0 {
            p = p | PagePerm::R;
        }
        if (self.0 & Self::W.0) != 0 {
            p = p | PagePerm::W;
        }
        if (self.0 & Self::NX.0) == 0 {
            p = p | PagePerm::X;
        }
        if (self.0 & Self::PLV_MASK) == Self::PLV_USER {
            p = p | PagePerm::U;
        }
        p
    }
}

/// LoongArch64 PTE：64 位，低 12 位为标志，高 52 位为 PPN。
#[repr(transparent)]
#[derive(Clone, Copy)]
struct LoongArch64Pte(usize);

impl LoongArch64Pte {
    #[allow(dead_code)]
    #[inline]
    /// 创建无效/空 PTE；仅用于新分配并清零的页表。
    const fn zero() -> Self { Self(0) }

    #[inline]
    fn flags(self) -> LoongArch64PteFlags {
        LoongArch64PteFlags((self.0 & 0x7FF) |
                            (self.0 &
                             (LoongArch64PteFlags::NR.0 |
                              LoongArch64PteFlags::NX.0 |
                              LoongArch64PteFlags::RPLV.0)))
    }

    #[inline]
    fn ppn(self) -> PhysPageNum { PhysPageNum((self.0 >> 12) & ((1usize << (48 - 12)) - 1)) }

    #[inline]
    fn set(&mut self, ppn : PhysPageNum, flags : LoongArch64PteFlags) {
        self.0 = (ppn.0 << 12) | flags.bits();
    }

    #[inline]
    fn set_table(&mut self, ppn : PhysPageNum) { self.0 = ppn.0 << 12; }

    #[inline]
    fn clear(&mut self) { self.0 = 0; }
}

const LOONGARCH64_LEVELS : usize = 3;
const LOONGARCH64_ENTRIES : usize = 512;
const VPN_INDEX_BITS : usize = 9;
pub(crate) const USER_VA_LIMIT : usize = 0x0000_0080_0000_0000;

/// 将 VPN 拆分为三级索引：`[VPN[0], VPN[1], VPN[2]]`，
/// 与 Sv39 `vpn_indexes` 语义相同。
#[inline]
fn vpn_indexes(vpn : VirtPageNum) -> [usize; 3] {
    let v = vpn.0;
    [(v >> 0) & 0x1FF,
     (v >> 9) & 0x1FF,
     (v >> 18) & 0x1FF]
}

/// # Safety
///
/// 调用方保证 `ppn` 指向已映射且 **4 KiB 对齐** 的页表存储。
#[inline]
unsafe fn table_mut(ppn : PhysPageNum) -> &'static mut [LoongArch64Pte; LOONGARCH64_ENTRIES] {
    let pa = ppn.0 * PAGE_SIZE;
    let va = phys_to_kernel_va(pa);
    unsafe { &mut *(va as *mut [LoongArch64Pte; LOONGARCH64_ENTRIES]) }
}

unsafe fn collect_user_leaf_pages(ppn : PhysPageNum,
                                  level : usize,
                                  vpn_prefix : usize,
                                  out : &mut Vec<UserLeafPage>) {
    let table = unsafe { table_mut(ppn) };
    for i in 0..LOONGARCH64_ENTRIES {
        let pte = table[i];
        if pte.0 == 0 {
            continue;
        }
        let flags = pte.flags();
        let prefix = vpn_prefix | (i << (level * VPN_INDEX_BITS));
        if flags.is_leaf() {
            let addr = VirtPageNum(prefix).start_addr()
                                          .0;
            let mut perm = flags.to_page_perm();
            if flags.cow_was_writable() {
                perm |= PagePerm::W;
            }
            if addr < USER_VA_LIMIT && perm.user() {
                out.push(UserLeafPage { addr, perm });
            }
        } else if level > 0 {
            unsafe { collect_user_leaf_pages(pte.ppn(), level - 1, prefix, out) };
        }
    }
}

#[inline]
fn alloc_table_frame_zeroed() -> MmResult<PhysPageNum> {
    frame_alloc_zeroed_result().map_err(MmError::from)
}

/// LoongArch64 根页表与 walk 状态；所有映射均为 **4 KiB 叶子**。
pub struct LoongArch64PageTable {
    /// 根页表物理页号；始终由地址空间独占，销毁时递归释放。
    root : PhysPageNum,
    /// 硬件 TLB 地址空间标识；0 仅供内核地址空间使用。
    asid : u16,
}

pub type LoongArch64AddressSpace = AddressSpace<LoongArch64PageTable>;

impl LoongArch64PageTable {
    /// 沿 VPN 三级索引向下 walk，必要时分配中间页表；返回目标叶子 PTE 槽位。
    #[inline]
    fn walk_create(&mut self, vpn : VirtPageNum) -> MmResult<(&'static mut LoongArch64Pte, usize)> {
        self.walk_create_from(vpn, alloc_table_frame_zeroed)
    }

    fn walk_create_from(&mut self,
                        vpn : VirtPageNum,
                        mut alloc : impl FnMut() -> MmResult<PhysPageNum>)
                        -> MmResult<(&'static mut LoongArch64Pte, usize)> {
        let idx = vpn_indexes(vpn);
        let mut ppn = self.root;

        for level in (0..LOONGARCH64_LEVELS).rev() {
            let table = unsafe { table_mut(ppn) };
            let pte = &mut table[idx[level]];
            let flags = pte.flags();

            if level == 0 {
                return Ok((pte, level));
            }

            if pte.0 == 0 {
                // 目录项为空：分配子表，仅写入 PPN（非叶格式，不设 V/P）
                let child = alloc()?;
                pte.set_table(child);
            } else if flags.is_leaf() {
                return Err(MmError::AlreadyMapped);
            }

            ppn = pte.ppn();
        }

        Err(MmError::InvalidAddress)
    }

    /// 返回叶子或首个缺失的目录项。仅探测路径，不能在这里分配物理页。
    #[inline]
    fn walk_slot(&self, vpn : VirtPageNum) -> MmResult<(&'static mut LoongArch64Pte, usize)> {
        let idx = vpn_indexes(vpn);
        let mut ppn = self.root;
        for level in (0..LOONGARCH64_LEVELS).rev() {
            // SAFETY: 根和每一级有效目录均指向当前页表持有的 RAM 帧。
            let pte = &mut unsafe { table_mut(ppn) }[idx[level]];
            let flags = pte.flags();
            if level == 0 || pte.0 == 0 || flags.is_leaf() {
                return Ok((pte, level));
            }
            ppn = pte.ppn();
        }
        Err(MmError::InvalidAddress)
    }

    #[inline]
    fn walk_find(&self,
                 vpn : VirtPageNum)
                 -> MmResult<Option<(&'static mut LoongArch64Pte, usize)>> {
        let (pte, level) = self.walk_slot(vpn)?;
        Ok((pte.0 != 0).then_some((pte, level)))
    }

    fn map_page_to_ppn_with_flags(&mut self,
                                  vpn : VirtPageNum,
                                  ppn : PhysPageNum,
                                  flags : LoongArch64PteFlags)
                                  -> MmResult<()> {
        let (pte, _level) = self.walk_create(vpn)?;
        if pte.flags()
              .is_valid()
        {
            return Err(MmError::AlreadyMapped);
        }
        pte.set(ppn, flags);
        Ok(())
    }
}

// SAFETY: 根帧独占，fork_table 与 destroy_table 依据同一份 VMA 识别外部映射。
unsafe impl PageTable for LoongArch64PageTable {
    const USER_VA_LIMIT : usize = USER_VA_LIMIT;
    const KERNEL_ASID : u16 = crate::asid::KERNEL_ASID;
    const TABLE_ENTRIES : usize = LOONGARCH64_ENTRIES;
    const LAZY_NEEDS_PATHS : bool = true;

    fn missing_table_levels(&self, vpn : VirtPageNum) -> MmResult<usize> {
        let (pte, level) = self.walk_slot(vpn)?;
        if level != 0 && pte.flags().is_leaf() {
            return Err(MmError::AlreadyMapped);
        }
        Ok(level)
    }

    fn install_reserved_path(&mut self, vpn : VirtPageNum, frames : &mut Vec<PhysPageNum>) {
        self.walk_create_from(vpn, || frames.pop().ok_or(MmError::OutOfMemory))
            .expect("mmap path changed after reservation");
    }

    fn allocate_asid() -> MmResult<u16> { crate::asid::allocate_user() }
    fn release_asid(asid : u16) { crate::asid::release_user(asid) }
    fn allocate(asid : u16) -> MmResult<Self> {
        Ok(Self { root : alloc_table_frame_zeroed()?,
                  asid })
    }

    fn user_leaves(&self) -> Vec<UserLeafPage> {
        let mut leaves = Vec::new();
        // SAFETY: 调用者保持页表存活且在遍历期间不修改映射。
        unsafe {
            collect_user_leaf_pages(self.root,
                                    LOONGARCH64_LEVELS - 1,
                                    0,
                                    &mut leaves)
        };
        leaves
    }

    fn fork_into(&mut self, child : &mut Self, vmas : &VmaSet) -> MmResult<()> {
        // SAFETY: 子页树尚未发布，根帧刚分配并清零，父地址空间被独占。
        unsafe {
            fork_table(self.root,
                       child.root,
                       LOONGARCH64_LEVELS - 1,
                       0,
                       vmas)
        }
    }

    fn destroy(&mut self, vmas : &VmaSet) -> u16 {
        if self.root.0 != 0 {
            // SAFETY: 页树仍完整，调用方已禁止新的页表操作。
            unsafe {
                destroy_table(self.root,
                              LOONGARCH64_LEVELS - 1,
                              0,
                              vmas)
            };
            self.root = PhysPageNum(0);
        }
        core::mem::replace(&mut self.asid, Self::KERNEL_ASID)
    }

    /// 映射内核设备页，使用 MAT=0（Strongly-ordered UnCached）。
    fn map_mmio_page_to_ppn(&mut self,
                            vpn : VirtPageNum,
                            ppn : PhysPageNum,
                            perm : PagePerm)
                            -> MmResult<()> {
        self.map_page_to_ppn_with_flags(vpn,
                                        ppn,
                                        LoongArch64PteFlags::from_mmio_perm(perm))
    }


    fn flush_cached_asid(_token : usize) {
        platform::arch::paging::flush_tlb_local(platform::arch::paging::TlbFlushRange::All);
    }
    /// 分配硬件 refill walker 所需的各级目录。
    ///
    /// Linux 会让空目录项指向共享的无效下级表；WaterOS 使用清零目录，因此惰性 VMA 必须先物化
    /// 目录路径，同时保持叶 PTE 无效，直到真正发生缺页。
    fn ensure_lazy_refill_paths(&mut self, start : VirtAddr, end : VirtAddr) -> MmResult<()> {
        const LEAF_TABLE_SPAN : usize = PAGE_SIZE * LOONGARCH64_ENTRIES;

        let last = end.0
                      .checked_sub(1)
                      .ok_or(MmError::InvalidAddress)?;
        let mut address = start.floor_page()
                               .start_addr()
                               .0;
        loop {
            let _ = self.walk_create(VirtAddr(address).floor_page())?;
            let next = address.checked_div(LEAF_TABLE_SPAN)
                              .and_then(|span| span.checked_add(1))
                              .and_then(|span| span.checked_mul(LEAF_TABLE_SPAN))
                              .ok_or(MmError::InvalidAddress)?;
            if next > last {
                return Ok(());
            }
            address = next;
        }
    }

    fn handle_cow_fault_no_flush(&mut self, fault_addr : VirtAddr) -> MmResult<bool> {
        let vpn = fault_addr.floor_page();
        if self.handle_cow_page(vpn)? {
            return Ok(true);
        }

        // 另一 CPU 可能在本 CPU 因旧的 D=0 TLB 项收到 PME 后、但在本 CPU 获取地址空间锁前，
        // 已解决同一 COW 页。此时当前 PTE 已是可写且脏的用户叶项；报告为已处理，让外层失效
        // 本 CPU 的旧转换（并保守通知其它 CPU）后重试写入。真正只读或未映射的页仍返回 false，
        // 由 trap 层转换为 SIGSEGV。
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(false);
        };
        let flags = pte.flags();
        Ok(level == 0 && flags.is_leaf() && flags.writable() && flags.dirty() && flags.user())
    }

    fn handle_cow_page(&mut self, vpn : VirtPageNum) -> MmResult<bool> {
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(false);
        };
        let flags = pte.flags();
        if level != 0 || !flags.is_leaf() || !flags.cow() || !flags.cow_was_writable() {
            return Ok(false);
        }
        let old_ppn = pte.ppn();
        let new_flags = flags.restore_cow_writable();
        if frame_ref_count(old_ppn).map_err(MmError::from)? <= 1 {
            pte.set(old_ppn, new_flags);
            return Ok(true);
        }

        // 引用计数 > 1：复制整页并切换 PTE 指向新帧
        let new_ppn = frame_alloc_result().map_err(MmError::from)?;
        let src = phys_to_kernel_va(old_ppn.0 * PAGE_SIZE);
        let dst = phys_to_kernel_va(new_ppn.0 * PAGE_SIZE);
        unsafe {
            core::ptr::copy_nonoverlapping(src as *const u8,
                                           dst as *mut u8,
                                           PAGE_SIZE);
        }
        frame_dealloc_result(old_ppn).map_err(MmError::from)?;
        pte.set(new_ppn, new_flags);
        Ok(true)
    }

    /// 处理用户写故障并在本方法内刷新当前地址空间的本地转换。
    fn ensure_private_leaf(&mut self, vpn : VirtPageNum) -> MmResult<bool> {
        if self.handle_cow_page(vpn)? {
            return Ok(true);
        }
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(false);
        };
        let flags = pte.flags();
        if level != 0 ||
           !flags.is_leaf() ||
           !flags.to_page_perm()
                 .user()
        {
            return Ok(false);
        }
        let old_ppn = pte.ppn();
        if frame_ref_count(old_ppn).map_err(MmError::from)? <= 1 {
            return Ok(true);
        }
        let new_ppn = frame_alloc_result().map_err(MmError::from)?;
        let src = phys_to_kernel_va(old_ppn.0 * PAGE_SIZE);
        let dst = phys_to_kernel_va(new_ppn.0 * PAGE_SIZE);
        unsafe {
            core::ptr::copy_nonoverlapping(src as *const u8,
                                           dst as *mut u8,
                                           PAGE_SIZE);
        }
        frame_dealloc_result(old_ppn).map_err(MmError::from)?;
        pte.set(new_ppn, flags.clear_cow());
        platform::arch::paging::flush_address_space_translations();
        Ok(true)
    }
    fn translate_addr_with_perm(&self, va : VirtAddr) -> MmResult<Option<(PhysAddr, PagePerm)>> {
        let vpn = va.floor_page();
        let off = va.page_offset();
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(None);
        };
        if level != 0 ||
           !pte.flags()
               .is_leaf()
        {
            return Ok(None);
        }
        Ok(Some((PhysAddr(pte.ppn().0 *
                          PAGE_SIZE +
                          off),
                 pte.flags()
                    .to_page_perm())))
    }
}

/// 递归销毁页表树：释放 PLV==3（用户）的叶子页对应的物理帧，并释放本地址空间拥有的页表帧。
///
/// # Safety
/// 调用方确保 `ppn` 指向有效的 4 KiB 页表帧。
unsafe fn destroy_table(ppn : PhysPageNum, level : usize, vpn_prefix : usize, vmas : &VmaSet) {
    let table = unsafe { table_mut(ppn) };
    for i in 0..LOONGARCH64_ENTRIES {
        let pte = table[i];
        let flags = pte.flags();
        if pte.0 == 0 {
            continue;
        }
        let child_ppn = pte.ppn();

        if flags.is_leaf() {
            if flags.to_page_perm()
                    .user()
            {
                let page = VirtPageNum(vpn_prefix | (i << (level * VPN_INDEX_BITS))).start_addr();
                let is_non_owned = vmas.lookup(page)
                                       .and_then(|index| vmas.get(index))
                                       .is_some_and(VmArea::is_non_owned);
                if !is_non_owned {
                    let _ = frame_dealloc_result(child_ppn);
                }
            }
        } else if level > 0 {
            let child_prefix = vpn_prefix | (i << (level * VPN_INDEX_BITS));
            unsafe {
                destroy_table(child_ppn, level - 1, child_prefix, vmas);
            }
        }
    }
    let _ = frame_dealloc_result(ppn);
}

/// 递归复制一级页表：遍历 `parent_ppn` 对应的页表项，将
/// 映射关系同步到 `child_ppn` 对应的已清零子表中。
///
/// # Safety
///
/// 调用方确保 `parent_ppn` 和 `child_ppn` 均指向有效的 4 KiB 页表帧，
/// 且 `child_ppn` 内容已清零。`level`
/// 为当前层级：2=根（VPN[2]），1=中间（VPN[1]），0=叶子（VPN[0]）。
unsafe fn fork_table(parent_ppn : PhysPageNum,
                     child_ppn : PhysPageNum,
                     level : usize,
                     vpn_prefix : usize,
                     vmas : &VmaSet)
                     -> MmResult<()> {
    let parent_table = unsafe { table_mut(parent_ppn) };
    let child_table = unsafe { table_mut(child_ppn) };

    for i in 0..LOONGARCH64_ENTRIES {
        let pte = parent_table[i];
        let flags = pte.flags();
        if pte.0 == 0 {
            continue;
        }
        let ppn = pte.ppn();

        if flags.is_leaf() {
            let perm = flags.to_page_perm();
            if perm.user() {
                let page = VirtPageNum(vpn_prefix | (i << (level * VPN_INDEX_BITS))).start_addr();
                let vma = vmas.lookup(page)
                              .and_then(|index| vmas.get(index));
                let is_shared = vma.is_some_and(VmArea::is_shared);
                let is_non_owned = vma.is_some_and(VmArea::is_non_owned);
                if !is_non_owned {
                    frame_inc_ref(ppn).map_err(MmError::from)?;
                }
                let child_flags = if is_shared || is_non_owned {
                    flags
                } else if flags.writable() {
                    let cow_flags = flags.prepare_cow();
                    parent_table[i].set(ppn, cow_flags);
                    cow_flags
                } else {
                    flags
                };
                child_table[i].set(ppn, child_flags);
            } else {
                child_table[i].set(ppn, flags);
            }
        } else if level > 0 {
            let child_prefix = vpn_prefix | (i << (level * VPN_INDEX_BITS));
            let child_sub = alloc_table_frame_zeroed()?;
            if let Err(err) = unsafe {
                fork_table(ppn,
                           child_sub,
                           level - 1,
                           child_prefix,
                           vmas)
            } {
                unsafe {
                    destroy_table(child_sub, level - 1, child_prefix, vmas);
                }
                return Err(err);
            }
            child_table[i].set_table(child_sub);
        }
    }
    Ok(())
}

impl AddressSpaceOps for LoongArch64PageTable {
    /// 返回 WaterOS LA 地址空间 token：低 48 位为 PGDL，高位携带 10 位 ASID。
    fn satp_value(&self) -> usize { crate::asid::encode_token(self.root.0 * PAGE_SIZE, self.asid) }

    fn map_page_to_ppn(&mut self,
                       vpn : VirtPageNum,
                       ppn : PhysPageNum,
                       perm : PagePerm)
                       -> MmResult<()> {
        self.map_page_to_ppn_with_flags(vpn,
                                        ppn,
                                        LoongArch64PteFlags::from_perm(perm))
    }

    fn unmap_page_to_ppn(&mut self, vpn : VirtPageNum) -> MmResult<Option<PhysPageNum>> {
        let Some((pte, _level)) = self.walk_find(vpn)? else {
            return Ok(None);
        };
        if !pte.flags()
               .is_leaf()
        {
            return Ok(None);
        }
        let old = pte.ppn();
        pte.clear();
        Ok(Some(old))
    }

    fn protect_page(&mut self, vpn : VirtPageNum, perm : PagePerm) -> MmResult<()> {
        let Some((pte, _level)) = self.walk_find(vpn)? else {
            return Err(MmError::NotMapped);
        };
        if !pte.flags()
               .is_leaf()
        {
            return Err(MmError::NotMapped);
        }
        let ppn = pte.ppn();
        pte.set(ppn,
                LoongArch64PteFlags::from_perm(perm));
        Ok(())
    }

    fn translate_addr(&self, va : VirtAddr) -> MmResult<Option<PhysAddr>> {
        let vpn = va.floor_page();
        let off = va.page_offset();
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(None);
        };
        if !pte.flags()
               .is_leaf()
        {
            return Ok(None);
        }
        if level != 0 {
            return Err(MmError::Unsupported);
        }
        Ok(Some(PhysAddr(pte.ppn().0 * PAGE_SIZE + off)))
    }

    fn leaf_page_perm(&self, vpn : VirtPageNum) -> MmResult<Option<PagePerm>> {
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(None);
        };
        if level != 0 ||
           !pte.flags()
               .is_leaf()
        {
            return Ok(None);
        }
        Ok(Some(pte.flags()
                   .to_page_perm()))
    }

    fn fork(&self) -> MmResult<Self> { Err(MmError::Unsupported) }
}
