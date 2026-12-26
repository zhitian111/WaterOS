//! Sv39 三级页表与 **4 KiB 叶子页** 实现；仅本 crate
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
//! 映射时预先置 PTE **A/D** 位，避免依赖 S 态 load/store 触发页故障来置位（早期
//! bring-up 策略）。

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sv39PteFlags(u16);

impl Sv39PteFlags {
    const V : Self = Self(1 << 0);
    const R : Self = Self(1 << 1);
    const W : Self = Self(1 << 2);
    const X : Self = Self(1 << 3);
    const U : Self = Self(1 << 4);
    const A : Self = Self(1 << 6);
    const D : Self = Self(1 << 7);
    const COW : Self = Self(1 << 8);
    const COW_WAS_WRITABLE : Self = Self(1 << 9);

    #[inline]
    const fn empty() -> Self { Self(0) }

    #[inline]
    const fn bits(self) -> u16 { self.0 }

    #[inline]
    const fn is_valid(self) -> bool { (self.0 & Self::V.0) != 0 }

    #[inline]
    const fn is_leaf(self) -> bool { (self.0 & (Self::R.0 | Self::W.0 | Self::X.0)) != 0 }

    #[inline]
    const fn writable(self) -> bool { (self.0 & Self::W.0) != 0 }

    #[inline]
    const fn cow(self) -> bool { (self.0 & Self::COW.0) != 0 }

    #[inline]
    const fn cow_was_writable(self) -> bool { (self.0 & Self::COW_WAS_WRITABLE.0) != 0 }

    #[inline]
    fn prepare_cow(self) -> Self {
        let mut f = self;
        f.0 &= !Self::W.0;
        f.0 |= Self::COW.0 | Self::COW_WAS_WRITABLE.0;
        f
    }

    #[inline]
    fn clear_cow(self) -> Self { Self(self.0 & !(Self::COW.0 | Self::COW_WAS_WRITABLE.0)) }

    #[inline]
    fn restore_cow_writable(self) -> Self {
        let mut f = self.clear_cow();
        f.0 |= Self::W.0 | Self::A.0 | Self::D.0;
        f
    }

    /// Sv39 在 level 0 的有效 PTE 即 4 KiB 叶子（含 `PROT_NONE`：V|U 无 R/W/X）；
    /// 更高层级仅 R/W/X 置位时为 superpage 叶子，否则为下一级页表指针。
    #[inline]
    const fn is_leaf_at_level(self, level : usize) -> bool {
        if level == 0 {
            self.is_valid()
        } else {
            self.is_leaf()
        }
    }

    #[inline]
    fn from_perm(perm : PagePerm) -> Self {
        let mut f = Self::empty();
        f.0 |= Self::V.0;
        if perm.readable() {
            f.0 |= Self::R.0;
        }
        if perm.writable() {
            f.0 |= Self::W.0;
        }
        if perm.executable() {
            f.0 |= Self::X.0;
        }
        if perm.user() {
            f.0 |= Self::U.0;
        }
        f.0 |= Self::A.0 | Self::D.0;
        f
    }

    #[inline]
    fn to_page_perm(self) -> PagePerm {
        let mut p = PagePerm::empty();
        if (self.0 & Self::R.0) != 0 {
            p = p | PagePerm::R;
        }
        if (self.0 & Self::W.0) != 0 {
            p = p | PagePerm::W;
        }
        if (self.0 & Self::X.0) != 0 {
            p = p | PagePerm::X;
        }
        if (self.0 & Self::U.0) != 0 {
            p = p | PagePerm::U;
        }
        p
    }
}

#[repr(transparent)]
#[derive(Clone, Copy)]
struct Sv39Pte(usize);

impl Sv39Pte {
    #[allow(dead_code)]
    #[inline]
    const fn zero() -> Self { Self(0) }

    #[inline]
    fn flags(self) -> Sv39PteFlags { Sv39PteFlags((self.0 & 0x3FF) as u16) }

    #[inline]
    fn ppn(self) -> PhysPageNum { PhysPageNum((self.0 >> 10) & ((1usize << 44) - 1)) }

    #[inline]
    fn set(&mut self, ppn : PhysPageNum, flags : Sv39PteFlags) {
        self.0 = (ppn.0 << 10) | (flags.bits() as usize);
    }

    #[inline]
    fn clear(&mut self) { self.0 = 0; }
}

const SV39_LEVELS : usize = 3;
const SV39_ENTRIES : usize = 512;
const VPN_INDEX_BITS : usize = 9;
const SV39_SATP_MODE : usize = 8usize << 60;
pub(crate) const USER_VA_LIMIT : usize = 0x0000_0040_0000_0000;

unsafe extern "C" {
    static __alltraps: u8;
    static __wateros_riscv_restore_user_from_frame: u8;
    static __wateros_riscv_kernel_satp: usize;
    static __wateros_riscv_return_frame: u8;
}

#[inline]
fn page_range_overlaps_addr(start : VirtAddr, end : VirtAddr, addr : usize) -> bool {
    let page_start = VirtAddr(addr).floor_page()
                                   .start_addr()
                                   .0;
    let page_end = page_start + PAGE_SIZE;
    start.0 < page_end && end.0 > page_start
}

#[inline]
fn make_satp(root : PhysPageNum, asid : usize) -> usize {
    SV39_SATP_MODE |
    ((asid & crate::asid::TOKEN_ASID_MASK) << crate::asid::TOKEN_ASID_SHIFT) |
    (root.0 & ((1usize << 44) - 1))
}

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
unsafe fn table_mut(ppn : PhysPageNum) -> &'static mut [Sv39Pte; SV39_ENTRIES] {
    let pa = ppn.0 * PAGE_SIZE;
    unsafe { &mut *(pa as *mut [Sv39Pte; SV39_ENTRIES]) }
}

unsafe fn collect_user_leaf_pages(ppn : PhysPageNum,
                                  level : usize,
                                  vpn_prefix : usize,
                                  out : &mut Vec<UserLeafPage>) {
    let table = unsafe { table_mut(ppn) };
    for i in 0..SV39_ENTRIES {
        let pte = table[i];
        let flags = pte.flags();
        if !flags.is_valid() {
            continue;
        }
        let prefix = vpn_prefix | (i << (level * VPN_INDEX_BITS));
        if flags.is_leaf_at_level(level) {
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

/// Sv39 根页表与 walk 状态；所有映射均为 **4 KiB 叶子**。
pub struct Sv39PageTable {
    root : PhysPageNum,
    asid : u16,
}

pub type Sv39AddressSpace = AddressSpace<Sv39PageTable>;

impl Sv39PageTable {
    /// 沿 VPN 三级索引向下 walk，必要时分配中间页表；返回目标叶子 PTE 槽位。
    #[inline]
    fn walk_create(&mut self, vpn : VirtPageNum) -> MmResult<(&'static mut Sv39Pte, usize)> {
        self.walk_create_from(vpn, alloc_table_frame_zeroed)
    }

    fn walk_create_from(&mut self,
                        vpn : VirtPageNum,
                        mut alloc : impl FnMut() -> MmResult<PhysPageNum>)
                        -> MmResult<(&'static mut Sv39Pte, usize)> {
        let idx = vpn_indexes(vpn);
        let mut ppn = self.root;

        // 自根向叶：level 2 → 1 → 0；level=0 为待写入的 4 KiB 叶子槽
        for level in (0..SV39_LEVELS).rev() {
            let table = unsafe { table_mut(ppn) };
            let pte = &mut table[idx[level]];
            let flags = pte.flags();

            if level == 0 {
                return Ok((pte, level));
            }

            if !flags.is_valid() {
                // 中间节点空缺：分配清零子表，PTE 仅置 V（非 R/W/X 叶子）
                let child = alloc()?;
                pte.set(child, Sv39PteFlags::V);
            } else if flags.is_leaf() {
                // 中途命中叶子：VPN 与已有映射粒度冲突，无法继续向下
                return Err(MmError::AlreadyMapped);
            }

            // 进入下一级页表
            ppn = pte.ppn();
        }

        Err(MmError::InvalidAddress)
    }

    /// 返回叶子或首个缺失的目录项。仅探测路径，不能在这里分配物理页。
    #[inline]
    fn walk_slot(&self, vpn : VirtPageNum) -> MmResult<(&'static mut Sv39Pte, usize)> {
        let idx = vpn_indexes(vpn);
        let mut ppn = self.root;
        for level in (0..SV39_LEVELS).rev() {
            // SAFETY: 根和每一级有效目录均指向当前页表持有的 RAM 帧。
            let pte = &mut unsafe { table_mut(ppn) }[idx[level]];
            let flags = pte.flags();
            if level == 0 || !flags.is_valid() || flags.is_leaf() {
                return Ok((pte, level));
            }
            ppn = pte.ppn();
        }
        Err(MmError::InvalidAddress)
    }

    #[inline]
    fn walk_find(&self, vpn : VirtPageNum) -> MmResult<Option<(&'static mut Sv39Pte, usize)>> {
        let (pte, level) = self.walk_slot(vpn)?;
        Ok((pte.flags().is_valid()).then_some((pte, level)))
    }
}

// SAFETY: 根帧独占，fork_table 与 destroy_table 依据同一份 VMA 识别外部映射。
unsafe impl PageTable for Sv39PageTable {
    const USER_VA_LIMIT : usize = USER_VA_LIMIT;
    const KERNEL_ASID : u16 = crate::asid::KERNEL_ASID;
    const TABLE_ENTRIES : usize = SV39_ENTRIES;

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
                                    SV39_LEVELS - 1,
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
                       SV39_LEVELS - 1,
                       0,
                       vmas)
        }
    }

    fn destroy(&mut self, vmas : &VmaSet) -> u16 {
        if self.root.0 != 0 {
            // SAFETY: 页树仍完整，调用方已禁止新的页表操作。
            unsafe { destroy_table(self.root, SV39_LEVELS - 1, 0, vmas) };
            self.root = PhysPageNum(0);
        }
        core::mem::replace(&mut self.asid, Self::KERNEL_ASID)
    }

    fn flush_cached_asid(token : usize) {
        if crate::asid::from_token(token) != 0 {
            platform::arch::paging::flush_tlb_local(platform::arch::paging::TlbFlushRange::AddressSpace{token});
        }
    }
    fn kernel_reserved_overlap_end(&self, start : VirtAddr, end : VirtAddr) -> Option<VirtAddr> {
        let reserved = [core::ptr::addr_of!(__alltraps) as usize,
                        core::ptr::addr_of!(__wateros_riscv_restore_user_from_frame) as usize,
                        core::ptr::addr_of!(__wateros_riscv_kernel_satp) as usize,
                        core::ptr::addr_of!(__wateros_riscv_return_frame) as usize];
        reserved.iter()
                .copied()
                .filter(|addr| page_range_overlaps_addr(start, end, *addr))
                .map(|addr| {
                    VirtAddr(addr).floor_page()
                                  .start_addr()
                                  .0 +
                    PAGE_SIZE
                })
                .max()
                .map(VirtAddr)
    }

    fn handle_cow_page(&mut self, vpn : VirtPageNum) -> MmResult<bool> {
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(false);
        };
        let flags = pte.flags();
        if !flags.is_leaf_at_level(level) || !flags.cow() || !flags.cow_was_writable() {
            return Ok(false);
        }
        let old_ppn = pte.ppn();
        let new_flags = flags.restore_cow_writable();
        // 独占帧：原地恢复 W，无需复制
        if frame_ref_count(old_ppn).map_err(MmError::from)? <= 1 {
            pte.set(old_ppn, new_flags);
            return Ok(true);
        }

        // 共享帧：分配新页、复制 4 KiB、递减旧帧引用
        let new_ppn = frame_alloc_result().map_err(MmError::from)?;
        let src = old_ppn.0 * PAGE_SIZE;
        let dst = new_ppn.0 * PAGE_SIZE;
        unsafe {
            core::ptr::copy_nonoverlapping(src as *const u8,
                                           dst as *mut u8,
                                           PAGE_SIZE);
        }
        frame_dealloc_result(old_ppn).map_err(MmError::from)?;
        pte.set(new_ppn, new_flags);
        Ok(true)
    }

    fn ensure_private_leaf(&mut self, vpn : VirtPageNum) -> MmResult<bool> {
        if self.handle_cow_page(vpn)? {
            return Ok(true);
        }
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(false);
        };
        let flags = pte.flags();
        if !flags.is_leaf_at_level(level) ||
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
        let src = old_ppn.0 * PAGE_SIZE;
        let dst = new_ppn.0 * PAGE_SIZE;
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
        if !pte.flags()
               .is_leaf_at_level(level)
        {
            return Ok(None);
        }
        if level != 0 {
            return Err(MmError::Unsupported);
        }
        Ok(Some((PhysAddr(pte.ppn().0 *
                          PAGE_SIZE +
                          off),
                 pte.flags()
                    .to_page_perm())))
    }
}

/// 递归销毁页表树：释放 U 标志的叶子页对应的物理帧，并释放本地址空间拥有的页表帧。
///
/// # Safety
/// 调用方确保 `ppn` 指向有效的 4 KiB 页表帧。
unsafe fn destroy_table(ppn : PhysPageNum, level : usize, vpn_prefix : usize, vmas : &VmaSet) {
    let table = unsafe { table_mut(ppn) };
    for i in 0..SV39_ENTRIES {
        let pte = table[i];
        let flags = pte.flags();
        if !flags.is_valid() {
            continue;
        }
        let child_ppn = pte.ppn();

        if flags.is_leaf_at_level(level) {
            // 用户叶：每个地址空间释放自己持有的一次物理帧引用；外部页除外。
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
            // 内核恒等叶（无 U）：不释放，仅断开本地址空间 PTE
        } else if level > 0 {
            // 中间页表：递归销毁子树
            let child_prefix = vpn_prefix | (i << (level * VPN_INDEX_BITS));
            unsafe {
                destroy_table(child_ppn, level - 1, child_prefix, vmas);
            }
        }
    }
    // 释放当前层页表帧本身
    let _ = frame_dealloc_result(ppn);
}

/// 递归复制一级页表：遍历 `parent_ppn` 对应的 Sv39 页表项，将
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

    for i in 0..SV39_ENTRIES {
        let pte = parent_table[i];
        let flags = pte.flags();
        if !flags.is_valid() {
            continue;
        }
        let ppn = pte.ppn();

        if flags.is_leaf_at_level(level) {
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
                // 可写私有页：父子共享物理帧，父 PTE 清 W 并打 COW 标记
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
                // 内核叶：子表与父表共享同一 PPN
                child_table[i].set(ppn, flags);
            }
        } else if level > 0 {
            // 中间节点：为子地址空间复制一整棵子页表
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
            child_table[i].set(child_sub, Sv39PteFlags::V);
        }
    }
    Ok(())
}

impl AddressSpaceOps for Sv39PageTable {
    fn satp_value(&self) -> usize { make_satp(self.root, self.asid as usize) }

    fn map_page_to_ppn(&mut self,
                       vpn : VirtPageNum,
                       ppn : PhysPageNum,
                       perm : PagePerm)
                       -> MmResult<()> {
        let (pte, _level) = self.walk_create(vpn)?;
        if pte.flags()
              .is_valid()
        {
            return Err(MmError::AlreadyMapped);
        }
        pte.set(ppn, Sv39PteFlags::from_perm(perm));
        Ok(())
    }

    fn unmap_page_to_ppn(&mut self, vpn : VirtPageNum) -> MmResult<Option<PhysPageNum>> {
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(None);
        };
        if !pte.flags()
               .is_leaf_at_level(level)
        {
            return Ok(None);
        }
        let old = pte.ppn();
        pte.clear();
        Ok(Some(old))
    }

    fn protect_page(&mut self, vpn : VirtPageNum, perm : PagePerm) -> MmResult<()> {
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Err(MmError::NotMapped);
        };
        if !pte.flags()
               .is_leaf_at_level(level)
        {
            return Err(MmError::NotMapped);
        }
        let ppn = pte.ppn();
        pte.set(ppn, Sv39PteFlags::from_perm(perm));
        Ok(())
    }

    fn translate_addr(&self, va : VirtAddr) -> MmResult<Option<PhysAddr>> {
        let vpn = va.floor_page();
        let off = va.page_offset();
        let Some((pte, level)) = self.walk_find(vpn)? else {
            return Ok(None);
        };
        if !pte.flags()
               .is_leaf_at_level(level)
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
        if !pte.flags()
               .is_leaf_at_level(level)
        {
            return Ok(None);
        }
        Ok(Some(pte.flags()
                   .to_page_perm()))
    }

    fn fork(&self) -> MmResult<Self> { Err(MmError::Unsupported) }
}
