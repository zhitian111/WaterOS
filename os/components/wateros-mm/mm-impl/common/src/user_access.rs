//! 通过软件页表翻译访问用户内存。每个操作在地址空间锁内完成补页、权限校验和实际拷贝。

use crate::{phys_access_addr, AddressSpace, PageTable, UserAddressSpaceCell};
use api_v0::addr::{PhysAddr, VirtAddr, PAGE_SIZE};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::{MmError, MmResult};
use api_v0::mmap::{MmapOps, PageFaultAccess};
use api_v0::perm::PagePerm;
use api_v0::user_access::{FutexMappingIdentity, UserCopyProgress, UserMemoryOps};
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU32, Ordering};
use frame_alloctor::GlobalPhysFrameAllocator;


/// 绑定到指定用户地址空间句柄的拷贝实现。
pub struct UserMemory<P : PageTable> {
    backend : PhantomData<P>,
    /// `LoadedElf::user_aspace_ptr` 对应的不透明地址空间句柄。
    handle : usize,
}

impl<P : PageTable> UserMemory<P> {
    /// 创建绑定指定用户地址空间的访问器；零句柄会在实际操作时返回非法地址。
    pub const fn new(handle : usize) -> Self {
        Self { handle,
               backend : PhantomData }
    }
}

impl<P : PageTable> UserMemoryOps for UserMemory<P> {
    fn copy_from_user(&self, dst : &mut [u8], src : VirtAddr) -> MmResult<usize> {
        user_copy::<P>(self.handle, dst, src)
    }

    fn copy_to_user_progress(&self, dst : VirtAddr, src : &[u8]) -> UserCopyProgress {
        user_copy_to_progress::<P>(self.handle, src, dst)
    }

    fn atomic_load_u32(&self, src : VirtAddr) -> MmResult<u32> {
        atomic_load_user_u32::<P>(self.handle, src)
    }

    fn atomic_compare_exchange_u32(&self,
                                   dst : VirtAddr,
                                   expected : u32,
                                   desired : u32)
                                   -> MmResult<u32> {
        atomic_compare_exchange_user_u32::<P>(self.handle, dst, expected, desired)
    }

    fn futex_mapping_identity_u32(&self, src : VirtAddr) -> MmResult<FutexMappingIdentity> {
        futex_mapping_identity_user_u32::<P>(self.handle, src)
    }
}

/// 软件 walk 只提取页表索引。逐页检查上界，跨界写入仍能报告已完成的前缀。
fn validate_user_address<P : PageTable>(addr : VirtAddr) -> MmResult<()> {
    if addr.0 >= P::USER_VA_LIMIT {
        return Err(MmError::AccessViolation);
    }
    Ok(())
}

/// 诊断时也检查用户 VA 上界，避免高位被软件 walk 截断后报告错误的物理页。
pub fn debug_probe_user_virt<P : PageTable>(handle : usize,
                                            va : VirtAddr)
                                            -> MmResult<UserVirtProbe> {
    UserAddressSpaceCell::<P>::with_user_aspace_mut(handle, |aspace| {
        validate_user_address::<P>(va)?;
        let pa = aspace.translate_addr(va)?;
        let perm = aspace.leaf_page_perm(va.floor_page())?;
        let page = va.floor_page()
                     .start_addr();
        let lazy_perm = aspace.vmas
                              .lookup(page)
                              .and_then(|index| {
                                  aspace.vmas
                                        .get(index)
                              })
                              .filter(|vma| vma.demand_paged)
                              .map(|vma| vma.perm);
        Ok(UserVirtProbe { pa,
                           perm,
                           lazy_perm,
                           in_brk : va.0 >=
                                    aspace.user_brk_start
                                          .0 &&
                                    va.0 <
                                    aspace.user_brk_current_end
                                          .0,
                           in_stack : va.0 >=
                                      aspace.user_stack_bottom
                                            .0 &&
                                      va.0 <
                                      aspace.user_stack_top
                                            .0,
                           aspace_satp : aspace.satp_value() })
    })
}

/// [`debug_probe_user_virt`] 结果。
#[derive(Clone, Copy, Debug)]
pub struct UserVirtProbe {
    pub pa : Option<PhysAddr>,
    pub perm : Option<PagePerm>,
    pub lazy_perm : Option<PagePerm>,
    pub in_brk : bool,
    pub in_stack : bool,
    pub aspace_satp : usize,
}

fn user_copy<P : PageTable>(handle : usize,
                            kernel_buf : &mut [u8],
                            user_addr : VirtAddr)
                            -> MmResult<usize> {
    if kernel_buf.is_empty() {
        return Ok(0);
    }
    UserAddressSpaceCell::<P>::with_user_aspace_mut(handle, |aspace| {
        copy_from_user_in_aspace(aspace, kernel_buf, user_addr)
    })
}

fn user_copy_to_progress<P : PageTable>(handle : usize,
                                        kernel_src : &[u8],
                                        user_addr : VirtAddr)
                                        -> UserCopyProgress {
    if kernel_src.is_empty() {
        return UserCopyProgress::complete(0);
    }
    // 部分写入也可能改动前几页的 PTE。锁外一次刷新所有曾运行该地址空间的 CPU。
    let result = UserAddressSpaceCell::<P>::with_user_aspace_mut_and_flush_if_changed(
        handle, |aspace| {
            let mut changed = false;
            let progress = copy_to_user_in_aspace(aspace, user_addr, kernel_src, &mut changed);
            Ok((progress, changed))
        });
    match result {
        Ok(progress) => progress,
        Err(error) => UserCopyProgress::failed(0, error),
    }
}

fn validate_atomic_u32_addr(user_addr : VirtAddr) -> MmResult<()> {
    if user_addr.0 % core::mem::align_of::<u32>() != 0 ||
       user_addr.page_offset() > PAGE_SIZE - core::mem::size_of::<u32>()
    {
        return Err(MmError::InvalidAddress);
    }
    Ok(())
}

/// 先查 PTE，必要时补页。无论是否命中惰性映射，都要检查用户和读权限。
fn readable_user_addr<P : PageTable>(aspace : &mut AddressSpace<P>,
                                     addr : VirtAddr)
                                     -> MmResult<PhysAddr> {
    validate_user_address::<P>(addr)?;
    let entry = match aspace.table
                            .translate_addr_with_perm(addr)?
    {
        Some(entry) => entry,
        None => {
            if !aspace.handle_vma_page_fault(&mut GlobalPhysFrameAllocator,
                                             addr,
                                             PageFaultAccess::Read)?
            {
                return Err(MmError::AccessViolation);
            }
            aspace.table
                  .translate_addr_with_perm(addr)?
                  .ok_or(MmError::AccessViolation)?
        }
    };
    let (pa, perm) = entry;
    if !perm.user() || !perm.readable() {
        return Err(MmError::AccessViolation);
    }
    Ok(pa)
}

/// 普通写与原子写必须共享补页和 COW 判断，复制后重新翻译物理地址。
fn writable_user_addr<P : PageTable>(aspace : &mut AddressSpace<P>,
                                     user_addr : VirtAddr,
                                     changed : &mut bool)
                                     -> MmResult<PhysAddr> {
    validate_user_address::<P>(user_addr)?;
    let vpn = user_addr.floor_page();
    let before = aspace.table.translate_addr_with_perm(user_addr)?;
    let perm = match before {
        Some((_, perm)) => perm,
        None => {
            if !MmapOps::handle_page_fault(aspace,
                                           &mut GlobalPhysFrameAllocator,
                                           user_addr,
                                           PageFaultAccess::Write)?
            {
                return Err(MmError::AccessViolation);
            }
            *changed = true;
            aspace.leaf_page_perm(vpn)?.ok_or(MmError::AccessViolation)?
        }
    };
    if !perm.user() {
        return Err(MmError::AccessViolation);
    }
    if perm.writable() {
        if !aspace.ensure_private_for_write(vpn)? {
            return Err(MmError::AccessViolation);
        }
    } else if aspace.table.handle_cow_page(vpn)? {
        *changed = true;
    } else {
        return Err(MmError::AccessViolation);
    }
    // 即使旧 PTE 可写，私有映射也可能因共享物理帧而被换页。
    let (pa, perm) = aspace.table.translate_addr_with_perm(user_addr)?
                           .ok_or(MmError::AccessViolation)?;
    *changed |= before != Some((pa, perm));
    if !perm.user() || !perm.writable() {
        return Err(MmError::AccessViolation);
    }
    Ok(pa)
}

fn atomic_load_user_u32<P : PageTable>(handle : usize, user_addr : VirtAddr) -> MmResult<u32> {
    validate_atomic_u32_addr(user_addr)?;
    UserAddressSpaceCell::<P>::with_user_aspace_mut(handle, |aspace| {
        let pa = readable_user_addr(aspace, user_addr)?;
        // SAFETY: 已验证 4 字节对齐且不跨页，锁内持有可读映射。
        let value =
            unsafe { &*(phys_access_addr(pa.0) as *const AtomicU32) }.load(Ordering::SeqCst);
        Ok(value)
    })
}

fn futex_mapping_identity_user_u32<P : PageTable>(handle : usize,
                                                  user_addr : VirtAddr)
                                                  -> MmResult<FutexMappingIdentity> {
    validate_atomic_u32_addr(user_addr)?;
    UserAddressSpaceCell::<P>::with_user_aspace_mut(handle, |aspace| {
        let pa = readable_user_addr(aspace, user_addr)?;
        if aspace.shared_vma_contains(user_addr.floor_page()
                                               .start_addr())
        {
            Ok(FutexMappingIdentity::Shared(pa.0))
        } else {
            Ok(FutexMappingIdentity::Private)
        }
    })
}

fn atomic_compare_exchange_user_u32<P : PageTable>(handle : usize,
                                                   user_addr : VirtAddr,
                                                   expected : u32,
                                                   desired : u32)
                                                   -> MmResult<u32> {
    validate_atomic_u32_addr(user_addr)?;
    UserAddressSpaceCell::<P>::with_user_aspace_mut_and_flush_if_changed(handle, |aspace| {
        let mut changed = false;
        let pa = writable_user_addr(aspace, user_addr, &mut changed)?;
        // SAFETY: 已验证 4 字节对齐且不跨页，锁内持有可写映射。
        let atomic = unsafe { &*(phys_access_addr(pa.0) as *const AtomicU32) };
        let old = match atomic.compare_exchange(expected, desired, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(old) | Err(old) => old,
        };
        // 比较失败也可能已经完成 COW。
        Ok((old, changed))
    })
}

fn copy_from_user_in_aspace<P : PageTable>(aspace : &mut AddressSpace<P>,
                                           kernel_buf : &mut [u8],
                                           mut user_addr : VirtAddr)
                                           -> MmResult<usize> {
    let mut done = 0usize;
    while done < kernel_buf.len() {
        let pa = readable_user_addr(aspace, user_addr)?;
        let page_room = PAGE_SIZE - user_addr.page_offset();
        let chunk = page_room.min(kernel_buf.len() - done);
        // SAFETY: 锁内已验证读取权限，chunk 限于当前物理页内。
        let src = unsafe {
            core::slice::from_raw_parts(phys_access_addr(pa.0) as *const u8,
                                        chunk)
        };
        kernel_buf[done..done + chunk].copy_from_slice(src);
        done += chunk;
        user_addr = VirtAddr(user_addr.0
                                      .checked_add(chunk)
                                      .ok_or(MmError::AccessViolation)?);
    }
    Ok(done)
}

fn copy_to_user_in_aspace<P : PageTable>(aspace : &mut AddressSpace<P>,
                                         mut user_addr : VirtAddr,
                                         kernel_src : &[u8],
                                         changed : &mut bool)
                                         -> UserCopyProgress {
    if kernel_src.is_empty() {
        return UserCopyProgress::complete(0);
    }
    if user_addr.0
                .checked_add(kernel_src.len() - 1)
                .is_none()
    {
        return UserCopyProgress::failed(0, MmError::InvalidAddress);
    }

    let mut done = 0usize;
    while done < kernel_src.len() {
        let step = (|| -> MmResult<usize> {
            let pa = writable_user_addr(aspace, user_addr, changed)?;
            let page_room = PAGE_SIZE - user_addr.page_offset();
            let chunk = page_room.min(kernel_src.len() - done);
            // SAFETY: 锁内已验证写入权限并处理 COW，chunk 限于当前物理页内。
            let dst = unsafe {
                core::slice::from_raw_parts_mut(phys_access_addr(pa.0) as *mut u8, chunk)
            };
            dst.copy_from_slice(&kernel_src[done..done + chunk]);
            Ok(chunk)
        })();
        match step {
            Ok(chunk) => {
                done += chunk;
                if done < kernel_src.len() {
                    let Some(next) = user_addr.0
                                              .checked_add(chunk)
                    else {
                        return UserCopyProgress::failed(done, MmError::InvalidAddress);
                    };
                    user_addr = VirtAddr(next);
                }
            }
            Err(error) => return UserCopyProgress::failed(done, error),
        }
    }
    UserCopyProgress::complete(done)
}

/// 依赖已初始化帧池，验证跨页部分写入和 COW 分离。
pub fn test_copy_to_user_progress<P : PageTable>() {
    use api_v0::addr::VirtPageNum;
    use frame_alloctor::{frame_alloc_result, frame_dealloc_result};

    let mut aspace = AddressSpace::<P>::new().expect("create user-copy test address space");
    let first = frame_alloc_result().expect("allocate first user-copy test page");
    let second = frame_alloc_result().expect("allocate second user-copy test page");
    let first_vpn = VirtPageNum(0x400);
    let second_vpn = VirtPageNum(first_vpn.0 + 1);
    let writable = PagePerm::R | PagePerm::W | PagePerm::U;
    aspace.map_page_to_ppn(first_vpn, first, writable)
          .expect("map first user-copy test page");
    aspace.map_page_to_ppn(second_vpn, second, writable)
          .expect("map second user-copy test page");

    assert!(validate_user_address::<P>(VirtAddr(P::USER_VA_LIMIT - 1)).is_ok());
    let end = VirtAddr(P::USER_VA_LIMIT);
    assert_eq!(readable_user_addr(&mut aspace, end),
               Err(MmError::AccessViolation));
    let mut changed = false;
    assert_eq!(writable_user_addr(&mut aspace, end, &mut changed),
               Err(MmError::AccessViolation));
    let single = [0x31u8; 16];
    let single_va = VirtAddr(first_vpn.start_addr()
                                      .0 +
                             64);
    assert_eq!(copy_to_user_in_aspace(&mut aspace, single_va, &single, &mut changed),
               UserCopyProgress::complete(single.len()));
    let single_dst = unsafe {
        core::slice::from_raw_parts(phys_access_addr(first.0 * PAGE_SIZE + 64) as *const u8,
                                    single.len())
    };
    assert_eq!(single_dst, &single);

    let cross = [0x42u8; 16];
    let cross_va = VirtAddr(second_vpn.start_addr()
                                      .0 -
                            8);
    assert_eq!(copy_to_user_in_aspace(&mut aspace, cross_va, &cross, &mut changed),
               UserCopyProgress::complete(cross.len()));
    let first_tail = unsafe {
        core::slice::from_raw_parts(phys_access_addr(first.0 * PAGE_SIZE + PAGE_SIZE - 8)
                                    as *const u8,
                                    8)
    };
    let second_head = unsafe {
        core::slice::from_raw_parts(phys_access_addr(second.0 * PAGE_SIZE) as *const u8,
                                    8)
    };
    assert_eq!(first_tail, &cross[..8]);
    assert_eq!(second_head, &cross[8..]);

    assert_eq!(aspace.unmap_page_to_ppn(second_vpn)
                     .expect("unmap second user-copy test page"),
               Some(second));
    frame_dealloc_result(second).expect("release second user-copy test page");
    let partial = copy_to_user_in_aspace(&mut aspace, cross_va, &cross, &mut changed);
    assert_eq!(partial,
               UserCopyProgress::failed(8, MmError::AccessViolation));

    aspace.protect_page(first_vpn, PagePerm::R | PagePerm::U)
          .expect("make user-copy test page read-only");
    assert_eq!(copy_to_user_in_aspace(&mut aspace, single_va, &single, &mut changed),
               UserCopyProgress::failed(0, MmError::AccessViolation));
    assert_eq!(copy_to_user_in_aspace(&mut aspace,
                                      VirtAddr(usize::MAX - 1),
                                      &[1; 4], &mut changed),
               UserCopyProgress::failed(0, MmError::InvalidAddress));
    assert_eq!(copy_to_user_in_aspace(&mut aspace, VirtAddr(usize::MAX), &[], &mut changed),
               UserCopyProgress::complete(0));
    assert!(!changed, "ordinary writes must not cause shootdowns");
    drop(aspace);

    let mut parent = AddressSpace::<P>::new().expect("create COW parent address space");
    let cow_page = frame_alloc_result().expect("allocate COW user-copy test page");
    let cow_vpn = VirtPageNum(0x500);
    parent.map_page_to_ppn(cow_vpn, cow_page, writable)
          .expect("map COW user-copy test page");
    unsafe {
        *(phys_access_addr(cow_page.start_addr()
                                   .0) as *mut u8) = 0x55;
    }
    let mut child = parent.fork_cow()
                          .expect("fork COW user-copy test address space");
    assert_eq!(copy_to_user_in_aspace(&mut child,
                                      cow_vpn.start_addr(),
                                      &[0xAA], &mut changed),
               UserCopyProgress::complete(1));
    assert!(changed, "kernel COW requires remote invalidation");
    let parent_pa = parent.translate_addr(cow_vpn.start_addr())
                          .expect("translate COW parent")
                          .expect("COW parent mapping");
    let child_pa = child.translate_addr(cow_vpn.start_addr())
                        .expect("translate COW child")
                        .expect("COW child mapping");
    assert_ne!(parent_pa.floor_page(),
               child_pa.floor_page());
    assert_eq!(unsafe { *(phys_access_addr(parent_pa.0) as *const u8) },
               0x55);
    assert_eq!(unsafe { *(phys_access_addr(child_pa.0) as *const u8) },
               0xAA);
}
