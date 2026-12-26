//! 锁页预取和 madvise 只依赖公共 VMA 与地址翻译。

use crate::{AddressSpace, PageTable, VmaKind};
use alloc::vec::Vec;
use api_v0::addr::{PhysPageNum, VirtAddr, VirtPageNum};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::{MmError, MmResult};
use api_v0::frame_allocator::PhysicalFrameAllocator;
use api_v0::mmap::{MmapOps, PageFaultAccess};

impl<P : PageTable> AddressSpace<P> {
    /// 将当前地址空间中所有可按需装入的 VMA 变为驻留。
    ///
    /// eager mmap、共享映射和设备映射在创建时已有 PTE；这里只覆盖统一表中
    /// `demand_paged` 的 VMA。先复制轻量元数据，避免在调用 fault 时仍借用 VMA。
    pub fn prefault_all_current_user_ranges<A>(&mut self, allocator : &mut A) -> MmResult<()>
        where A : PhysicalFrameAllocator<FrameId = PhysPageNum> {
        let ranges : Vec<(VirtAddr, VirtAddr, PageFaultAccess)> =
            self.vmas
                .iter()
                .filter(|vma| vma.demand_paged)
                .filter_map(|vma| {
                    let access = if vma.perm.writable() {
                        PageFaultAccess::Write
                    } else if vma.perm.readable() {
                        PageFaultAccess::Read
                    } else if vma.perm
                                 .executable()
                    {
                        PageFaultAccess::Execute
                    } else {
                        // PROT_NONE 区域没有可执行的用户访问，也没有已驻留页需要补。
                        return None;
                    };
                    Some((vma.start, vma.end, access))
                })
                .collect();
        for (start, end, access) in ranges {
            let mut vpn = start.floor_page();
            let vpn_end = end.ceil_page();
            while vpn.0 < vpn_end.0 {
                let page = vpn.start_addr();
                if self.translate_addr(page)?
                       .is_none() &&
                   !MmapOps::handle_page_fault(self, allocator, page, access)?
                {
                    return Err(MmError::InvalidAddress);
                }
                vpn = VirtPageNum(vpn.0 + 1);
            }
        }
        Ok(())
    }

    pub fn madvise_range_mapped(&self, addr : VirtAddr, len : usize) -> bool {
        if len == 0 {
            return true;
        }
        let Some(end) = addr.0
                            .checked_add(len)
                            .map(VirtAddr)
        else {
            return false;
        };
        let mut vpn = addr.floor_page();
        let vpn_end = end.ceil_page();
        while vpn.0 < vpn_end.0 {
            let page = vpn.start_addr();
            if self.translate_addr(page)
                   .ok()
                   .flatten()
                   .is_some()
            {
                vpn = VirtPageNum(vpn.0 + 1);
                continue;
            }
            if self.vmas
                   .lookup(page)
                   .is_none()
            {
                return false;
            }
            vpn = VirtPageNum(vpn.0 + 1);
        }
        true
    }

    pub fn madvise_range_shared_or_file(&self, addr : VirtAddr, len : usize) -> bool {
        if len == 0 {
            return false;
        }
        let Some(end) = addr.0
                            .checked_add(len)
                            .map(VirtAddr)
        else {
            return true;
        };
        self.vmas
            .overlaps_where(addr, end, |vma| {
                vma.is_shared() || vma.kind == VmaKind::File || vma.is_device()
            })
    }

    /// `MADV_DONTNEED` / `MADV_FREE`：丢弃已映射用户页，保留 lazy VMA 以便再次 fault。
    pub fn madvise_discard_mapped_pages<A : PhysicalFrameAllocator<FrameId = PhysPageNum>>(
        &mut self,
        allocator : &mut A,
        addr : VirtAddr,
        len : usize)
        -> MmResult<()> {
        if len == 0 {
            return Ok(());
        }
        let end = VirtAddr(addr.0
                               .checked_add(len)
                               .ok_or(MmError::InvalidAddress)?);
        let mut vpn = addr.floor_page();
        let vpn_end = end.ceil_page();
        while vpn.0 < vpn_end.0 {
            if self.translate_addr(vpn.start_addr())?
                   .is_some()
            {
                self.unmap_page_with_alloc(allocator, vpn)?;
            }
            vpn = VirtPageNum(vpn.0 + 1);
        }
        platform::arch::paging::flush_address_space_translations();
        Ok(())
    }
}
