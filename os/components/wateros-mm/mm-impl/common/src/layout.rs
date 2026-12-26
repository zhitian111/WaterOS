//! 用户布局、驻留页登记、VMA 区间检查和共享文件回写。
//! 只通过 PageTable 查询架构保留页和准备硬件 refill 目录。

use crate::{
    phys_access_addr, AddressSpace, PageTable, VmArea, VmaBacking, VmaKind, VmaSet, VmaSharing,
};
use alloc::boxed::Box;
use api_v0::addr::{PhysPageNum, VirtAddr, VirtPageNum, PAGE_SIZE};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::{MmError, MmResult};
use api_v0::mmap::DemandPageLoader;
use api_v0::perm::PagePerm;

impl<P : PageTable> AddressSpace<P> {
    /// ELF 装载完成后初始化用户堆与匿名映射区游标（须在泄漏页表对象前调用一次）。
    pub fn init_user_layout(&mut self,
                            brk_start : VirtAddr,
                            brk_current_end : VirtAddr,
                            brk_max : VirtAddr,
                            mmap_anon_cursor : VirtAddr,
                            stack_bottom : VirtAddr,
                            stack_top : VirtAddr)
                            -> MmResult<()> {
        self.user_brk_start = brk_start;
        self.user_brk_current_end = brk_current_end;
        self.user_brk_max = brk_max;
        self.mmap_anon_cursor = mmap_anon_cursor;
        self.mmap_file_cursor = mmap_anon_cursor;
        self.mmap_base = mmap_anon_cursor;
        self.user_stack_bottom = stack_bottom;
        self.user_stack_top = stack_top;
        if brk_start.0 < brk_current_end.0 {
            self.vmas
                .insert(VmArea::anonymous(brk_start.floor_page()
                                                   .start_addr(),
                                          brk_current_end.ceil_page()
                                                         .start_addr(),
                                          PagePerm::R | PagePerm::W | PagePerm::U,
                                          VmaSharing::Private,
                                          VmaKind::Heap,
                                          true))?;
        }
        if stack_bottom.0 < stack_top.0 {
            self.vmas
                .insert(VmArea::anonymous(stack_bottom.floor_page()
                                                      .start_addr(),
                                          stack_top.ceil_page()
                                                   .start_addr(),
                                          PagePerm::R | PagePerm::W | PagePerm::U,
                                          VmaSharing::Private,
                                          VmaKind::Stack,
                                          true))?;
        }
        self.register_untracked_resident_user_leaves()?;
        Ok(())
    }

    /// 为 eager ELF/兼容页补建 VMA；lazy ELF、heap 和 stack 已有条目时不会重复登记。
    fn register_untracked_resident_user_leaves(&mut self) -> MmResult<()> {
        let leaves = self.table
                         .user_leaves();
        for leaf in leaves {
            let start = VirtAddr(leaf.addr);
            if self.vmas
                   .lookup(start)
                   .is_some()
            {
                continue;
            }
            let end = VirtAddr(leaf.addr
                                   .checked_add(PAGE_SIZE)
                                   .ok_or(MmError::InvalidAddress)?);
            self.vmas
                .insert(VmArea::anonymous(start,
                                          end,
                                          leaf.perm,
                                          VmaSharing::Private,
                                          VmaKind::Anonymous,
                                          false))?;
        }
        Ok(())
    }

    /// 为 eager `PT_LOAD` 的已驻留页登记文件段语义；与相邻段共享的页只合并权限。
    pub fn register_resident_file_segment(&mut self,
                                          segment_start : VirtAddr,
                                          segment_end : VirtAddr,
                                          perm : PagePerm,
                                          file_offset : usize,
                                          file_size : usize)
                                          -> MmResult<()> {
        if segment_start.0 >= segment_end.0 {
            return Ok(());
        }
        let first_page = segment_start.floor_page()
                                      .start_addr();
        let file_origin = file_offset.checked_sub(segment_start.0 - first_page.0)
                                     .ok_or(MmError::InvalidAddress)?;
        let mapped_file_size = file_size.checked_add(segment_start.0 - first_page.0)
                                        .ok_or(MmError::InvalidAddress)?;
        let mut page = first_page;
        let page_end = segment_end.ceil_page()
                                  .start_addr();
        while page.0 < page_end.0 {
            let next = VirtAddr(page.0
                                    .checked_add(PAGE_SIZE)
                                    .ok_or(MmError::InvalidAddress)?);
            if self.translate_addr(page)?
                   .is_none()
            {
                page = next;
                continue;
            }
            if self.vmas
                   .lookup(page)
                   .is_some()
            {
                self.vmas
                    .merge_perm(page, next, perm)?;
                page = next;
                continue;
            }

            let run_start = page;
            let mut run_end = next;
            while run_end.0 < page_end.0 &&
                  self.translate_addr(run_end)?
                      .is_some() &&
                  self.vmas
                      .lookup(run_end)
                      .is_none()
            {
                run_end = VirtAddr(run_end.0
                                          .checked_add(PAGE_SIZE)
                                          .ok_or(MmError::InvalidAddress)?);
            }
            let run_offset = file_origin.checked_add(run_start.0 - first_page.0)
                                        .ok_or(MmError::InvalidAddress)?;
            self.vmas
                .insert(VmArea::file(run_start,
                                     run_end,
                                     perm,
                                     VmaSharing::Private,
                                     false,
                                     run_offset,
                                     mapped_file_size,
                                     None))?;
            page = run_end;
        }
        Ok(())
    }

    pub(crate) fn range_overlaps_stack(&self, start : VirtAddr, end : VirtAddr) -> bool {
        self.user_stack_bottom
            .0 <
        self.user_stack_top
            .0 &&
        start.0 <
        self.user_stack_top
            .0 &&
        end.0 >
        self.user_stack_bottom
            .0
    }

    fn stack_overlap_end(&self, start : VirtAddr, end : VirtAddr) -> Option<VirtAddr> {
        self.range_overlaps_stack(start, end)
            .then(|| {
                self.user_stack_top
                    .ceil_page()
                    .start_addr()
            })
    }


    pub(crate) fn range_overlaps_kernel_reserved(&self, start : VirtAddr, end : VirtAddr) -> bool {
        self.table
            .kernel_reserved_overlap_end(start, end)
            .is_some()
    }

    pub(crate) fn validate_user_mapping_range(&self,
                                              start : VirtAddr,
                                              end : VirtAddr)
                                              -> MmResult<()> {
        if start.0 >= end.0 || end.0 > P::USER_VA_LIMIT {
            return Err(MmError::InvalidAddress);
        }
        if self.range_overlaps_stack(start, end) || self.range_overlaps_kernel_reserved(start, end)
        {
            return Err(MmError::InvalidAddress);
        }
        Ok(())
    }

    /// 判断固定地址区间是否已经属于任意用户映射。
    ///
    /// PTE 扫描覆盖 ELF/brk 等 eager 映射；VMA 检查覆盖尚未缺页的 lazy 映射。
    pub(crate) fn user_mapping_range_occupied(&self,
                                              start : VirtAddr,
                                              end : VirtAddr)
                                              -> MmResult<bool> {
        if self.vmas
               .overlaps(start, end)
        {
            return Ok(true);
        }
        let mut vpn = start.floor_page();
        let end_vpn = end.ceil_page();
        while vpn.0 < end_vpn.0 {
            if self.translate_addr(vpn.start_addr())?
                   .is_some()
            {
                return Ok(true);
            }
            vpn = VirtPageNum(vpn.0 + 1);
        }
        Ok(false)
    }

    pub fn demand_vma_contains(&self, page : VirtAddr) -> bool {
        self.vmas
            .lookup(page)
            .and_then(|index| self.vmas.get(index))
            .is_some_and(|vma| vma.demand_paged)
    }

    pub fn merge_demand_vma_perm(&mut self,
                                 start : VirtAddr,
                                 end : VirtAddr,
                                 perm : PagePerm)
                                 -> MmResult<()> {
        self.vmas
            .merge_perm(start, end, perm)
    }

    pub(crate) fn shared_vma_contains(&self, page : VirtAddr) -> bool {
        self.vmas
            .lookup(page)
            .and_then(|index| self.vmas.get(index))
            .is_some_and(VmArea::is_shared)
    }

    /// 页是否不由物理帧分配器管理，解除 PTE 时不得回收物理页。
    ///
    /// 普通 MAP_SHARED 页仍是引用计数帧：fork 增加引用，每个地址空间在
    /// munmap/销毁时各自释放一次。设备页和 SysV SHM 页由外部对象持有。
    pub(crate) fn non_owned_vma_contains(&self, page : VirtAddr) -> bool {
        self.vmas
            .lookup(page)
            .and_then(|index| self.vmas.get(index))
            .is_some_and(VmArea::is_non_owned)
    }

    pub(crate) fn device_vma_overlaps(&self, start : VirtAddr, end : VirtAddr) -> bool {
        self.vmas
            .overlaps_where(start, end, VmArea::is_device)
    }

    pub(crate) fn register_device_vma(&mut self, vma : VmArea) -> MmResult<()> {
        if !vma.is_device() {
            return Err(MmError::InvalidAddress);
        }
        self.vmas
            .insert(vma)
    }

    pub(crate) fn register_external_vma(&mut self, vma : VmArea) -> MmResult<()> {
        if !vma.is_external() {
            return Err(MmError::InvalidAddress);
        }
        self.vmas
            .insert(vma)
    }

    pub(crate) fn remove_vmas(&mut self, start : VirtAddr, end : VirtAddr) -> MmResult<()> {
        self.vmas
            .remove_range(start, end)
    }

    pub(crate) fn protect_vmas(&mut self,
                               start : VirtAddr,
                               end : VirtAddr,
                               perm : PagePerm)
                               -> MmResult<()> {
        self.vmas
            .protect_range(start, end, perm)
    }

    /// 解除 mmap 区间；设备页只断开 PTE，引用计数内存页正常回收。
    pub(crate) fn unmap_mmap_range<A>(&mut self,
                                      allocator : &mut A,
                                      start : VirtAddr,
                                      end : VirtAddr)
                                      -> MmResult<bool>
        where A : api_v0::frame_allocator::PhysicalFrameAllocator<FrameId = PhysPageNum>
    {
        if self.vmas
               .overlaps_where(start, end, VmArea::is_external)
        {
            // SysV SHM 还需要同步更新 registry attachment；普通 MM 路径不能绕过 shmdt。
            return Err(MmError::Unsupported);
        }
        let mut changed = false;
        let mut vpn = start.floor_page();
        let vpn_end = end.ceil_page();
        while vpn.0 < vpn_end.0 {
            if self.non_owned_vma_contains(vpn.start_addr()) {
                changed |= self.unmap_page_to_ppn(vpn)?
                               .is_some();
            } else {
                changed |= self.unmap_page_with_alloc(allocator, vpn)?;
            }
            vpn = VirtPageNum(vpn.0 + 1);
        }
        Ok(changed)
    }

    pub(crate) fn register_shared_anon_vma(&mut self,
                                           start : VirtAddr,
                                           end : VirtAddr,
                                           perm : PagePerm)
                                           -> MmResult<()> {
        self.vmas
            .insert(VmArea::anonymous(start,
                                      end,
                                      perm,
                                      VmaSharing::Shared,
                                      VmaKind::Anonymous,
                                      false))
    }

    pub(crate) fn register_shared_file_vma(&mut self,
                                           start : VirtAddr,
                                           end : VirtAddr,
                                           perm : PagePerm,
                                           file_offset : usize,
                                           loader : Box<dyn DemandPageLoader>)
                                           -> MmResult<()> {
        self.vmas
            .insert(VmArea::file(start,
                                 end,
                                 perm,
                                 VmaSharing::Shared,
                                 false,
                                 file_offset,
                                 0,
                                 Some(loader)))
    }

    pub(crate) fn sync_shared_file_vmas(&mut self,
                                        start : VirtAddr,
                                        end : VirtAddr)
                                        -> MmResult<()> {
        let mut vmas = core::mem::replace(&mut self.vmas, VmaSet::new());
        let result = (|| {
            for vma in vmas.iter_mut() {
                if !vma.is_shared_file() || !vma.overlaps(start, end) {
                    continue;
                }
                let mut page = VirtAddr(core::cmp::max(start.0, vma.start.0)).floor_page()
                                                                             .start_addr();
                let page_end = VirtAddr(core::cmp::min(end.0, vma.end.0)).ceil_page()
                                                                         .start_addr();
                while page.0 < page_end.0 {
                    if let Some(pa) = self.translate_addr(page)? {
                        // SAFETY: 地址空间独占，translate_addr 返回本次写回期间仍驻留的文件帧。
                        let src = unsafe {
                            core::slice::from_raw_parts(phys_access_addr(pa.page_start().0)
                                                        as *const u8,
                                                        PAGE_SIZE)
                        };
                        let file_offset = vma.file_offset
                                             .checked_add(page.0 - vma.start.0)
                                             .ok_or(MmError::InvalidAddress)?;
                        vma.backing
                           .write_page(file_offset, src)?;
                    }
                    page.0 += PAGE_SIZE;
                }
                vma.backing
                   .flush()?;
            }
            Ok(())
        })();
        self.vmas = vmas;
        result
    }

    pub(crate) fn find_free_mmap_base_considering_vmas(&self,
                                                       cursor : VirtAddr,
                                                       len : usize)
                                                       -> MmResult<VirtAddr> {
        const MAX_SEARCH_PAGES : usize = 1 << 20;
        if len == 0 {
            return Err(MmError::InvalidAddress);
        }
        let n_pages = len.checked_add(PAGE_SIZE - 1)
                         .ok_or(MmError::InvalidAddress)? /
                      PAGE_SIZE;
        let brk_guard = self.user_brk_current_end
                            .ceil_page()
                            .start_addr();
        let search_start = core::cmp::max(cursor.0,
                                          core::cmp::max(self.mmap_base.0, brk_guard.0));
        let mut base = VirtAddr(search_start).ceil_page()
                                             .start_addr();
        let mut skipped = 0usize;
        loop {
            if base.0 >= P::USER_VA_LIMIT {
                return Err(MmError::InvalidAddress);
            }
            if skipped > MAX_SEARCH_PAGES {
                return Err(MmError::InvalidAddress);
            }
            let end = VirtAddr(base.0
                                   .checked_add(n_pages.checked_mul(PAGE_SIZE)
                                                       .ok_or(MmError::InvalidAddress)?)
                                   .ok_or(MmError::InvalidAddress)?);
            if end.0 > P::USER_VA_LIMIT {
                let jump = VirtAddr(P::USER_VA_LIMIT);
                skipped = skipped.saturating_add((jump.0 - base.0).div_ceil(PAGE_SIZE));
                base = jump.ceil_page()
                           .start_addr();
                continue;
            }
            if let Some(jump) = self.stack_overlap_end(base, end)
                                    .or_else(|| {
                                        self.table
                                            .kernel_reserved_overlap_end(base, end)
                                    })
            {
                let jump = VirtAddr(core::cmp::max(jump.0, base.0 + PAGE_SIZE));
                skipped = skipped.saturating_add((jump.0 - base.0).div_ceil(PAGE_SIZE));
                base = jump.ceil_page()
                           .start_addr();
                continue;
            }
            if let Some(jump) = self.vmas
                                    .overlap_end(base, end)
            {
                let jump = VirtAddr(core::cmp::max(jump.0, base.0 + PAGE_SIZE));
                skipped = skipped.saturating_add((jump.0 - base.0).div_ceil(PAGE_SIZE));
                base = jump.ceil_page()
                           .start_addr();
                continue;
            }
            let mut mapped_after = None;
            for i in 0..n_pages {
                let va = VirtAddr(base.0
                                      .checked_add(i.checked_mul(PAGE_SIZE)
                                                    .ok_or(MmError::InvalidAddress)?)
                                      .ok_or(MmError::InvalidAddress)?);
                if self.translate_addr(va)?
                       .is_some()
                {
                    mapped_after = Some(va);
                    break;
                }
            }
            let Some(mapped) = mapped_after else {
                return Ok(base);
            };
            let jump = VirtAddr(core::cmp::min(mapped.0
                                                     .saturating_add(PAGE_SIZE),
                                               P::USER_VA_LIMIT));
            skipped = skipped.saturating_add((jump.0 - base.0).div_ceil(PAGE_SIZE));
            base = jump.ceil_page()
                       .start_addr();
            if base.0 >= P::USER_VA_LIMIT {
                return Err(MmError::InvalidAddress);
            }
        }
    }

    pub fn register_demand_vma(&mut self,
                               start : VirtAddr,
                               end : VirtAddr,
                               perm : PagePerm,
                               sharing : VmaSharing,
                               file_offset : usize,
                               file_size : usize,
                               backing : VmaBacking)
                               -> MmResult<()> {
        self.validate_user_mapping_range(start, end)?;
        self.table
            .ensure_lazy_refill_paths(start, end)?;
        let vma = match backing {
            VmaBacking::Anonymous => VmArea::anonymous(start,
                                                       end,
                                                       perm,
                                                       sharing,
                                                       VmaKind::Anonymous,
                                                       true),
            VmaBacking::File { loader } => VmArea::file(start,
                                                        end,
                                                        perm,
                                                        sharing,
                                                        true,
                                                        file_offset,
                                                        file_size,
                                                        loader),
            VmaBacking::External | VmaBacking::Device { .. } => {
                return Err(MmError::InvalidAddress);
            }
        };
        self.vmas
            .insert(vma)
    }
}
