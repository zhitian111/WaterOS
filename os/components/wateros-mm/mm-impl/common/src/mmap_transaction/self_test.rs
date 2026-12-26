//! 在当前架构的真实页表上改变故障点。仅测试分配器有预算，不影响其它 CPU。

use crate::{cache, phys_access_addr, AddressSpace, PageTable};
use alloc::{boxed::Box, sync::Arc};
use api_v0::addr::{PhysPageNum, VirtAddr, VirtPageNum, PAGE_SIZE};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::{MmError, MmResult};
use api_v0::flags::MapFlags;
use api_v0::frame_allocator::{FrameAllocError, FrameAllocResult, PhysicalFrameAllocator};
use api_v0::mmap::{
    DemandPageLoader, DeviceMapping, MmapKind, MmapOps, MmapRequest, PageFaultAccess,
};
use api_v0::perm::PagePerm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use frame_alloctor::{frame_ref_count, GlobalPhysFrameAllocator, OwnedPhysPage};
use vfs_api::VfsFileContentIdentity;

struct Budget {
    remaining : usize,
    outstanding : usize,
}

impl PhysicalFrameAllocator for Budget {
    type FrameId = PhysPageNum;

    fn alloc_frame(&mut self) -> FrameAllocResult<Self::FrameId> {
        if self.remaining == 0 {
            return Err(FrameAllocError::OutOfMemory);
        }
        self.remaining -= 1;
        let frame = GlobalPhysFrameAllocator.alloc_frame()?;
        self.outstanding += 1;
        Ok(frame)
    }

    fn dealloc_frame(&mut self, frame : PhysPageNum) -> FrameAllocResult<()> {
        self.outstanding = self.outstanding
                               .checked_sub(1)
                               .expect("freed an old mmap frame");
        GlobalPhysFrameAllocator.dealloc_frame(frame)
    }
}

#[derive(Clone)]
struct File {
    identity : VfsFileContentIdentity,
    fail_duplicate : Arc<AtomicBool>,
}

impl DemandPageLoader for File {
    fn duplicate_box(&self) -> MmResult<Box<dyn DemandPageLoader>> {
        if self.fail_duplicate
               .load(Ordering::Relaxed)
        {
            return Err(MmError::Unsupported);
        }
        Ok(Box::new(self.clone()))
    }

    fn load_page(&mut self, offset : usize, page : &mut [u8]) -> MmResult<()> {
        if offset != 0 {
            return Err(MmError::AccessViolation);
        }
        page[0] = 0x77;
        Ok(())
    }

    fn load_shared_page(&mut self, offset : usize) -> MmResult<Option<PhysPageNum>> {
        cache::load_or_get_readonly_mmap_page(&self.identity,
                                              offset,
                                              2 * PAGE_SIZE,
                                              |page| {
                                                  page[0] = 0x5A;
                                                  Ok(())
                                              }).map(Some)
    }
}

fn shared(base : VirtAddr, len : usize) -> MmapRequest {
    MmapRequest { addr_hint : Some(base),
                  len,
                  prot : PagePerm::R | PagePerm::W,
                  flags : MapFlags::FIXED | MapFlags::SHARED | MapFlags::ANONYMOUS,
                  kind : MmapKind::Anonymous }
}

fn check_file_replacement<P : PageTable>() {
    let mut space = AddressSpace::<P>::new().expect("test address space");
    let mut allocator = GlobalPhysFrameAllocator;
    let file = File { identity : VfsFileContentIdentity::new(u64::MAX - 8,
                                                             u64::MAX - 7,
                                                             u64::MAX - 6,
                                                             Arc::new(AtomicU64::new(1))),
                      fail_duplicate : Arc::new(AtomicBool::new(false)) };
    // 保留一个 lazy 左片段。替换页在旧叶表末端，第二页需要另一张叶表。
    let next = VirtPageNum(2 * P::TABLE_ENTRIES);
    let base = VirtPageNum(next.0 - 1).start_addr();
    let left = VirtPageNum(next.0 - 2).start_addr();
    let request = MmapRequest { addr_hint : Some(left),
                                len : 2 * PAGE_SIZE,
                                prot : PagePerm::R,
                                flags : MapFlags::FIXED | MapFlags::PRIVATE,
                                kind : MmapKind::File { fd : 1, offset : 0 } };
    space.mmap_file_lazy(&mut allocator,
                         request,
                         request.len,
                         Box::new(file.clone()))
         .unwrap();
    assert!(space.handle_page_fault(&mut allocator,
                                    base,
                                    PageFaultAccess::Read)
                 .unwrap());
    let old = space.translate_addr(base)
                   .unwrap()
                   .unwrap();
    let original = space.user_mapping_snapshot();
    let verify = |space : &AddressSpace<P>| {
        assert_eq!(space.user_mapping_snapshot(), original);
        assert_eq!(space.translate_addr(base),
                   Ok(Some(old)));
        assert_eq!(space.leaf_page_perm(base.floor_page()),
                   Ok(Some(PagePerm::R | PagePerm::U)));
        assert_eq!(space.translate_addr(left), Ok(None));
        assert_eq!(space.translate_addr(next.start_addr()),
                   Ok(None));
        assert_eq!(space.table
                        .missing_table_levels(next),
                   Ok(1));
        assert_eq!(frame_ref_count(old.floor_page()), Ok(2)); // 页缓存和原映射
                                                              // SAFETY: 上面的 PTE 和引用计数保证测试缓存帧仍驻留且只读。
        assert_eq!(unsafe { *(phys_access_addr(old.0) as *const u8) },
                   0x5A);
    };
    verify(&space);
    let replacement = shared(base, 2 * PAGE_SIZE);
    file.fail_duplicate
        .store(true, Ordering::Relaxed);
    assert_eq!(space.mmap(&mut allocator, replacement, None),
               Err(MmError::Unsupported));
    file.fail_duplicate
        .store(false, Ordering::Relaxed);
    verify(&space);
    // 分别在目录帧、第一与第二张数据帧耗尽预算。
    for remaining in 0..3 {
        let mut budget = Budget { remaining,
                                  outstanding : 0 };
        assert_eq!(space.mmap(&mut budget, replacement, None),
                   Err(MmError::OutOfMemory));
        assert_eq!((budget.remaining, budget.outstanding),
                   (0, 0));
        verify(&space);
    }
    let eager = MmapRequest { kind : request.kind,
                              flags : MapFlags::SHARED | MapFlags::FIXED,
                              ..replacement };
    let mut budget = Budget { remaining : 3,
                              outstanding : 0 };
    assert_eq!(space.mmap_file_shared(&mut budget,
                                      eager,
                                      Box::new(file.clone())),
               Err(MmError::AccessViolation));
    assert_eq!((budget.remaining, budget.outstanding),
               (0, 0));
    verify(&space);
    assert_eq!(space.mmap(&mut allocator, replacement, None),
               Ok(base));
    assert_eq!(frame_ref_count(old.floor_page()), Ok(1));
    assert_ne!(space.translate_addr(base)
                    .unwrap(),
               Some(old));
    assert!(space.translate_addr(next.start_addr())
                 .unwrap()
                 .is_some());
    assert!(space.demand_vma_contains(left));
    drop(space);
    cache::remove_test_mmap_page(&file.identity,
                                 PAGE_SIZE,
                                 2 * PAGE_SIZE,
                                 old.floor_page());
}

fn check_cow_replacement<P : PageTable>() {
    let mut parent = AddressSpace::<P>::new().unwrap();
    let mut allocator = GlobalPhysFrameAllocator;
    let base = VirtAddr(0x400000);
    let mut request = shared(base, PAGE_SIZE);
    request.flags = MapFlags::PRIVATE | MapFlags::ANONYMOUS | MapFlags::FIXED;
    parent.mmap(&mut allocator, request, None)
          .unwrap();
    assert!(parent.handle_page_fault(&mut allocator,
                                     base,
                                     PageFaultAccess::Write)
                  .unwrap());
    let old = parent.translate_addr(base)
                    .unwrap()
                    .unwrap();
    let mut child = parent.fork_cow()
                          .unwrap();
    let mut budget = Budget { remaining : 1,
                              outstanding : 0 };
    assert_eq!(child.mmap(&mut budget,
                          shared(base, 2 * PAGE_SIZE),
                          None),
               Err(MmError::OutOfMemory));
    assert_eq!(budget.outstanding, 0);
    assert_eq!(frame_ref_count(old.floor_page()), Ok(2));
    assert_eq!(child.translate_addr(base),
               Ok(Some(old)));
    // 恢复普通的只读权限还不够，失败后必须能完成一次真实 COW。
    assert!(child.handle_cow_fault(base)
                 .unwrap());
    assert_ne!(child.translate_addr(base)
                    .unwrap(),
               Some(old));
    assert_eq!(parent.translate_addr(base),
               Ok(Some(old)));
    assert_eq!(frame_ref_count(old.floor_page()), Ok(1));
}

fn check_device_replacement<P : PageTable>() {
    let mut space = AddressSpace::<P>::new().unwrap();
    let mut allocator = GlobalPhysFrameAllocator;
    let page = OwnedPhysPage::alloc_zeroed().unwrap();
    let lease = Arc::new(());
    let device = DeviceMapping { phys_start : page.frame_id(),
                                 len : PAGE_SIZE,
                                 lease : lease.clone() };
    // 跨过顶级目录边界。第二张表路径需要两个离线目录页。
    let next = VirtPageNum(P::TABLE_ENTRIES * P::TABLE_ENTRIES);
    let addr = VirtPageNum(next.0 - 1).start_addr();
    let request = MmapRequest { addr_hint : Some(addr),
                                len : PAGE_SIZE,
                                flags : MapFlags::FIXED | MapFlags::SHARED,
                                kind : MmapKind::Device { offset : 0 },
                                prot : PagePerm::R };
    space.mmap_device(&mut allocator, request, device)
         .unwrap();
    let replace = shared(addr, 2 * PAGE_SIZE);
    for remaining in 1..=2 {
        let mut budget = Budget { remaining,
                                  outstanding : 0 };
        assert_eq!(space.mmap(&mut budget, replace, None),
                   Err(MmError::OutOfMemory));
        assert_eq!((budget.remaining, budget.outstanding),
                   (0, 0));
        assert_eq!(space.table
                        .missing_table_levels(next),
                   Ok(2));
        assert_eq!(space.translate_addr(addr),
                   Ok(Some(page.frame_id()
                               .start_addr())));
        assert_eq!(Arc::strong_count(&lease), 2);
    }
    assert_eq!(space.mmap(&mut allocator, replace, None),
               Ok(addr));
    assert_eq!(Arc::strong_count(&lease), 1);
    assert_eq!(frame_ref_count(page.frame_id()), Ok(1));
}

struct Writeback(Arc<AtomicBool>);

impl DemandPageLoader for Writeback {
    fn duplicate_box(&self) -> MmResult<Box<dyn DemandPageLoader>> {
        Ok(Box::new(Self(self.0.clone())))
    }

    fn load_page(&mut self, _ : usize, page : &mut [u8]) -> MmResult<()> {
        page[0] = 0x61;
        Ok(())
    }

    fn write_page(&mut self, _ : usize, page : &[u8]) -> MmResult<()> {
        assert_eq!(page[0], 0x61);
        if self.0
               .swap(false, Ordering::Relaxed)
        {
            return Err(MmError::AccessViolation);
        }
        Ok(())
    }
}

fn check_writeback<P : PageTable>() {
    let mut space = AddressSpace::<P>::new().unwrap();
    let mut allocator = GlobalPhysFrameAllocator;
    let addr = VirtAddr(0x400000);
    let replace = shared(addr, PAGE_SIZE);
    let file = MmapRequest { kind : MmapKind::File { fd : 1, offset : 0 },
                             flags : MapFlags::FIXED | MapFlags::SHARED,
                             ..replace };
    let fail_once = Arc::new(AtomicBool::new(true));
    space.mmap_file_shared(&mut allocator,
                           file,
                           Box::new(Writeback(fail_once.clone())))
         .unwrap();
    let before = space.user_mapping_snapshot();
    let old = space.translate_addr(addr)
                   .unwrap()
                   .unwrap();
    let mut budget = Budget { remaining : 1,
                              outstanding : 0 };
    assert_eq!(space.mmap(&mut budget, replace, None),
               Err(MmError::AccessViolation));
    assert!(!fail_once.load(Ordering::Relaxed));
    assert_eq!((budget.remaining, budget.outstanding),
               (0, 0));
    assert_eq!(space.translate_addr(addr),
               Ok(Some(old)));
    assert_eq!(space.user_mapping_snapshot(), before);
    assert_eq!(frame_ref_count(old.floor_page()), Ok(1));
    assert_eq!(space.mmap(&mut allocator, replace, None),
               Ok(addr));
    assert_eq!(Arc::strong_count(&fail_once), 1);
}

/// 分配器初始化后运行。所有映射只属于局部测试地址空间。
pub fn test_mmap_transaction<P : PageTable>() {
    check_file_replacement::<P>();
    check_cow_replacement::<P>();
    check_device_replacement::<P>();
    check_writeback::<P>();
    log::info!("[mm] MAP_FIXED rollback passed (VMA, tables, data, loader, cache, COW)");
}
