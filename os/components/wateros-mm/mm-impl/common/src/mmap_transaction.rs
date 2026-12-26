//! 在同一次地址空间独占期间准备映射、提交或取消。失败前从不触碰旧叶 PTE，
//! 因而硬件权限、COW 标志、只读缓存引用和外部设备租约都不需要事后重建。

use alloc::vec::Vec;
use api_v0::addr::{PhysPageNum, VirtAddr, VirtPageNum, PAGE_SIZE};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::{MmError, MmResult};
use api_v0::flags::MapFlags;
use api_v0::frame_allocator::PhysicalFrameAllocator;
use api_v0::mmap::MmapRequest;

use crate::{
    alloc_zeroed_frame_with_alloc, phys_access_addr, AddressSpace, PageTable, PreparedRemoval,
    VmArea, VmaKind,
};

/// 私有新帧只有两种去向。准备失败由此对象归还，提交后由页表接管。
struct Reservation<'a, A : PhysicalFrameAllocator<FrameId = PhysPageNum>> {
    allocator : &'a mut A,
    tables : Vec<PhysPageNum>,
    data : Vec<PhysPageNum>,
}

impl<A : PhysicalFrameAllocator<FrameId = PhysPageNum>> Drop for Reservation<'_, A> {
    fn drop(&mut self) {
        for &ppn in self.tables
                        .iter()
                        .chain(&self.data)
        {
            self.allocator
                .dealloc_frame(ppn)
                .expect("unpublished mmap frame lost its owner");
        }
    }
}

fn reserve_frames<A : PhysicalFrameAllocator<FrameId = PhysPageNum>>(allocator : &mut A,
                                                                     frames : &mut Vec<PhysPageNum>,
                                                                     count : usize)
                                                                     -> MmResult<()> {
    frames.try_reserve_exact(count)
          .map_err(|_| MmError::OutOfMemory)?;
    for _ in 0..count {
        frames.push(alloc_zeroed_frame_with_alloc(allocator)?);
    }
    Ok(())
}

/// 每张叶表只探测一次。首张表可能从中间开始，以后均从表边界开始。
fn leaf_tables<P : PageTable>(area : &VmArea) -> impl Iterator<Item = VirtPageNum> {
    let first = area.start
                    .floor_page()
                    .0 /
                P::TABLE_ENTRIES;
    let last = (area.end
                    .floor_page()
                    .0 -
                1) /
               P::TABLE_ENTRIES;
    (first..=last).map(|index| VirtPageNum(index * P::TABLE_ENTRIES))
}

fn missing_directories<P : PageTable>(table : &P, area : &VmArea) -> MmResult<usize> {
    let mut count = 0;
    for (i, vpn) in leaf_tables::<P>(area).enumerate() {
        let levels = table.missing_table_levels(vpn)?;
        if area.demand_paged && !P::LAZY_NEEDS_PATHS {
            continue;
        }
        // 连续 VPN 共享上层目录。首次遇到缺口时预留整条路径，此后只在
        // 跨过对应级别的边界时再计入它。目录仍未挂到活动页表。
        let mut index = vpn.0;
        for _ in 0..levels {
            if i != 0 && index % P::TABLE_ENTRIES != 0 {
                break;
            }
            count += 1;
            index /= P::TABLE_ENTRIES;
        }
    }
    Ok(count)
}

/// 只有外部对象需要把提交拆成两步。SHM 可在取到 base 后登记 attachment，
/// 登记失败直接丢弃本对象。持有它时不能重入同一地址空间。
#[must_use = "dropping a prepared mapping cancels it"]
pub struct PreparedMapping<'a, P : PageTable, A : PhysicalFrameAllocator<FrameId = PhysPageNum>> {
    space : &'a mut AddressSpace<P>,
    frames : Reservation<'a, A>,
    area : VmArea,
    remove : Option<PreparedRemoval>,
    external : &'a [PhysPageNum],
    advance_cursor : bool,
}

impl<'a, P : PageTable, A : PhysicalFrameAllocator<FrameId = PhysPageNum>>
    PreparedMapping<'a, P, A>
{
    pub(crate) fn prepare(space : &'a mut AddressSpace<P>,
                          allocator : &'a mut A,
                          req : MmapRequest,
                          mut area : VmArea,
                          external : &'a [PhysPageNum],
                          bytes : Option<&[u8]>)
                          -> MmResult<Self> {
        let (base, end) = (area.start, area.end);
        space.validate_user_mapping_range(base, end)?;
        if base.0 % PAGE_SIZE != 0 || end.0 % PAGE_SIZE != 0 {
            return Err(MmError::InvalidAddress);
        }
        let remove = if req.flags
                           .contains(MapFlags::FIXED)
        {
            // SysV 挂接的生命周期由 shmdt 管理，不能绕过 attachment 表拆除。
            if space.vmas
                    .overlaps_where(base, end, VmArea::is_external)
            {
                return Err(MmError::Unsupported);
            }
            Some(space.vmas
                      .prepare_removal(base, end)?)
        } else {
            if space.user_mapping_range_occupied(base, end)? {
                return Err(MmError::AlreadyMapped);
            }
            None
        };
        let mut frames = Reservation { allocator,
                                       tables : Vec::new(),
                                       data : Vec::new() };
        let dirs = missing_directories(&space.table, &area)?;
        reserve_frames(frames.allocator,
                       &mut frames.tables,
                       dirs)?;
        if !area.demand_paged && !area.is_non_owned() {
            reserve_frames(frames.allocator,
                           &mut frames.data,
                           (end.0 - base.0) / PAGE_SIZE)?;
        }

        // 旧共享映射和新文件可能指向同一 inode。先回写，再从文件装入新页。
        // 写回成功部分是正常文件 I/O，不能撤回；发生错误时原映射仍然可用。
        if remove.is_some() {
            space.sync_shared_file_vmas(base, end)?;
        }
        if area.kind == VmaKind::File {
            for (i, ppn) in frames.data
                                  .iter()
                                  .enumerate()
            {
                // SAFETY: 新帧由 Reservation 独占，尚未发布到页表或页缓存。
                let page = unsafe {
                    core::slice::from_raw_parts_mut(phys_access_addr(ppn.0 * PAGE_SIZE) as *mut u8,
                                                    PAGE_SIZE)
                };
                let start = i * PAGE_SIZE;
                if let Some(src) = bytes {
                    let chunk = &src[start..(start + PAGE_SIZE).min(src.len())];
                    page[..chunk.len()].copy_from_slice(chunk);
                } else {
                    let offset = area.file_offset
                                     .checked_add(start)
                                     .ok_or(MmError::InvalidAddress)?;
                    area.backing
                        .load_page(offset, page)?;
                }
            }
        }
        Ok(Self { space,
                  frames,
                  area,
                  remove,
                  external,
                  advance_cursor : req.addr_hint
                                      .is_none() })
    }

    /// 只读查询已选定的映射起点，供外部所有者登记。
    pub fn base(&self) -> VirtAddr { self.area.start }

    /// 在同一独占期内提交。目录探测与 VMA 分片完成后，提交不再分配物理帧、
    /// 复制 loader 或发起文件 I/O。失效本地及远端 TLB 仍由地址空间句柄层负责。
    pub fn commit(self) -> VirtAddr {
        let Self { space,
                   mut frames,
                   area,
                   remove,
                   external,
                   advance_cursor, } = self;
        let (base, end) = (area.start, area.end);
        if !frames.tables
                  .is_empty()
        {
            for vpn in leaf_tables::<P>(&area) {
                space.table
                     .install_reserved_path(vpn, &mut frames.tables);
            }
            assert!(frames.tables
                          .is_empty(),
                    "mmap directory reservation mismatch");
        }
        if let Some(prepared) = remove {
            space.unmap_mmap_range(frames.allocator, base, end)
                 .expect("validated mmap range must contain only removable leaves");
            space.vmas
                 .commit_removal(prepared);
        }
        if !area.demand_paged {
            for (i, index) in (base.floor_page().0..end.floor_page().0).enumerate() {
                let ppn = if let Some(first) = area.device_phys_start() {
                    PhysPageNum(first.0 + i)
                } else if area.is_external() {
                    external[i]
                } else {
                    frames.data[i]
                };
                space.map_page_to_ppn(VirtPageNum(index), ppn, area.perm)
                     .expect("mmap reserved an empty leaf slot");
            }
            frames.data.clear();
        }
        if advance_cursor {
            match area.kind {
                VmaKind::File | VmaKind::Device => space.mmap_file_cursor = end,
                _ => space.mmap_anon_cursor = end,
            }
        }
        let non_owned = area.is_non_owned();
        space.vmas
             .insert(area)
             .expect("mmap removed the entire destination range");
        if non_owned {
            platform::arch::paging::flush_address_space_translations();
        }
        base
    }
}

#[cfg(feature = "self_test")]
mod self_test;
#[cfg(feature = "self_test")]
pub use self_test::test_mmap_transaction;
