//! PT_LOAD 统一映射。立即装页路径接受内存镜像或文件，按需路径持有文件身份。

use super::{header::Segment, loader::Source, reader::ElfPathSegmentLoader, ElfTarget};
use crate::{phys_access_addr, AddressSpace, VmaBacking, VmaSharing};
use alloc::boxed::Box;
use api_v0::addr::{VirtAddr, VirtPageNum, PAGE_SIZE};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::MmError;
use api_v0::kernel_bringup::LoadElfError;
use api_v0::perm::PagePerm;
use frame_alloctor::{
    frame_alloc_zeroed_result, frame_dealloc_result, try_alloc_zeroed_frame_for_prefault,
};

/// 只在 PTE 安装成功后才转移帧所有权。首次写入前可填充信号返回指令。
pub(super) fn map_zeroed<P : ElfTarget>(aspace : &mut AddressSpace<P>,
                                        vpn : VirtPageNum,
                                        perm : PagePerm,
                                        code : Option<&[u8; 8]>)
                                        -> Result<(), LoadElfError> {
    let ppn = frame_alloc_zeroed_result().map_err(MmError::from)?;
    if let Some(code) = code {
        // SAFETY: 新分配的独占页尚未发布，八字节指令序列不跨页。
        unsafe {
            core::ptr::copy_nonoverlapping(code.as_ptr(),
                                           phys_access_addr(ppn.start_addr().0) as *mut u8,
                                           code.len());
        }
    }
    if let Err(error) = aspace.map_page_to_ppn(vpn, ppn, perm) {
        let _ = frame_dealloc_result(ppn);
        return Err(error.into());
    }
    Ok(())
}

pub(super) fn map_segment<P : ElfTarget>(aspace : &mut AddressSpace<P>,
                                         source : Source<'_>,
                                         segment : Segment,
                                         previous : &[Segment])
                                         -> Result<(), LoadElfError> {
    if segment.end == segment.base {
        return Ok(());
    }
    if let Source::Path(path) = source &&
       P::LAZY
    {
        return map_lazy(aspace, path, segment, previous);
    }
    map_resident(aspace, source, segment, previous)
}

fn map_resident<P : ElfTarget>(aspace : &mut AddressSpace<P>,
                               source : Source<'_>,
                               segment : Segment,
                               previous : &[Segment])
                               -> Result<(), LoadElfError> {
    let Segment { base,
                  end,
                  filesz,
                  offset,
                  perm, } = segment;
    let start = VirtAddr(base);
    let limit = VirtAddr(end);
    for raw in start.floor_page().0..limit.ceil_page().0 {
        let vpn = VirtPageNum(raw);
        let page = vpn.start_addr();
        if let Some(old) = aspace.leaf_page_perm(vpn)? {
            // 同页前段必须属于当前映像，不能接管内核保留页、栈、主程序或共享缓存帧。
            if !old.user() ||
               !previous.iter()
                        .any(|s| {
                            s.on_page(page.0)
                             .is_some()
                        })
            {
                return Err(LoadElfError::Parse);
            }
            aspace.protect_page(vpn, old | perm)?;
        } else {
            if aspace.demand_vma_contains(page) {
                return Err(LoadElfError::Parse);
            }
            map_zeroed(aspace, vpn, perm, None)?;
        }
        let part = segment.on_page(page.0)
                          .ok_or(LoadElfError::Parse)?;
        let pa = aspace.translate_addr(VirtAddr(part.base))?
                       .ok_or(MmError::NotMapped)?;
        // SAFETY: 映像未发布，此处只接触本次装载分配的私有页。片段不跨页，
        // 也不清零相邻 PT_LOAD 在页首或页尾已经写入的数据。
        let dst = unsafe {
            core::slice::from_raw_parts_mut(phys_access_addr(pa.0) as *mut u8,
                                            part.end - part.base)
        };
        source.fill_segment(part, dst)?;
    }
    aspace.register_resident_file_segment(start, limit, perm, offset, filesz)?;
    Ok(())
}

fn map_lazy<P : ElfTarget>(aspace : &mut AddressSpace<P>,
                           path : &str,
                           segment : Segment,
                           previous : &[Segment])
                           -> Result<(), LoadElfError> {
    let mut run = None;
    let end = VirtAddr(segment.end).ceil_page();
    for raw in VirtAddr(segment.base).floor_page()
                                     .0..end.0
    {
        let vpn = VirtPageNum(raw);
        let page = vpn.start_addr();
        let resident = aspace.translate_addr(page)?
                             .is_some();
        if !resident && !aspace.demand_vma_contains(page) {
            run.get_or_insert(page);
            continue;
        }
        if let Some(start) = run.take() {
            register_lazy_segment_run(aspace, path, start, page, segment)?;
        }
        // 在所有 PT_LOAD 登记完毕前不会触发该映像的缺页或 BSS 预取。首次共页时
        // 拆出前段的这一页，按程序头顺序在私有帧上组装。其它页仍由原 loader 负责。
        let source = Source::Path(path);
        if !resident {
            let first = previous.iter()
                                .find_map(|s| s.on_page(page.0))
                                .ok_or(LoadElfError::Parse)?;
            aspace.remove_vmas(page, VirtAddr(page.0 + PAGE_SIZE))?;
            map_resident(aspace, source, first, &[])?;
        }
        let part = segment.on_page(page.0)
                          .ok_or(LoadElfError::Parse)?;
        map_resident(aspace, source, part, previous)?;
    }
    if let Some(start) = run {
        register_lazy_segment_run(aspace,
                                  path,
                                  start,
                                  end.start_addr(),
                                  segment)?;
    }
    Ok(())
}

fn register_lazy_segment_run<P : ElfTarget>(aspace : &mut AddressSpace<P>,
                                            path : &str,
                                            run_start : VirtAddr,
                                            run_end : VirtAddr,
                                            segment : Segment)
                                            -> Result<(), LoadElfError> {
    // 共页拆出后，后半段 VMA 的文件偏移也必须随起点推进。
    let Segment { base: vbase,
                  offset: p_offset,
                  filesz,
                  perm,
                  .. } = segment.clip(run_start.0, run_end.0)
                                .ok_or(LoadElfError::Parse)?;
    let vma_file_origin = p_offset.checked_sub(vbase.saturating_sub(run_start.0))
                                  .ok_or(LoadElfError::Parse)?;
    let vma_file_size = filesz.checked_add(vbase.saturating_sub(run_start.0))
                              .ok_or(LoadElfError::Parse)?;
    let loader = Box::new(ElfPathSegmentLoader::new(path,
                                                    vbase,
                                                    p_offset,
                                                    filesz,
                                                    run_start.0,
                                                    !perm.writable())?);
    aspace.register_demand_vma(run_start,
                               run_end,
                               perm,
                               VmaSharing::Private,
                               vma_file_origin,
                               vma_file_size,
                               VmaBacking::File { loader : Some(loader) })
          .map_err(LoadElfError::Mm)
}


/// 惰性文件段已有后备 VMA，预清零池耗尽时可直接退出。交叠文件字节必须交给 loader。
pub(super) fn prefault_bss<P : ElfTarget>(aspace : &mut AddressSpace<P>,
                                          segments : &[Segment])
                                          -> Result<(), LoadElfError> {
    for segment in segments {
        for page in segment.full_bss_pages()
                           .step_by(PAGE_SIZE)
        {
            let va = VirtAddr(page);
            if aspace.translate_addr(va)?
                     .is_some()
            {
                continue;
            }
            let end = page + PAGE_SIZE;
            let mut perm = PagePerm::empty();
            let mut file = false;
            for other in segments {
                if other.base < end && page < other.end {
                    perm |= other.perm;
                    if other.filesz != 0 && page < other.base + other.filesz {
                        file = true;
                        break;
                    }
                }
            }
            if file {
                continue;
            }
            let Some(ppn) = try_alloc_zeroed_frame_for_prefault() else {
                return Ok(());
            };
            if let Err(error) = aspace.map_page_to_ppn(va.floor_page(), ppn, perm) {
                let _ = frame_dealloc_result(ppn);
                return Err(error.into());
            }
        }
    }
    Ok(())
}
