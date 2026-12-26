//! SysV 共享内存 syscall 子集（`shmget` / `shmctl` / `shmat` / `shmdt`）。

use super::abi::Ipc64Perm;
use api_v0::ErrNo;
use api_v0::SyscallArgs;
use api_v0::UserRet;
use ipc::shm::{ShmAttachInfo, ShmAttachReservation, ShmError, ShmRegistry, ShmSegmentInfo, SHM_RDONLY};

use crate::mm_util::{current_user_aspace_handle, mm_err_to_errno};
use crate::user_copy::{copy_from_user_struct, copy_to_user_struct};

const IPC_RMID : usize = 0;
const IPC_SET : usize = 1;
const IPC_STAT : usize = 2;
const IPC_INFO : usize = 3;
const IPC_64 : usize = 0x100;
const SHM_STAT : usize = 13;
const SHM_INFO : usize = 14;
const SHM_STAT_ANY : usize = 15;
const SHM_RND : usize = 0o20000;
const SHM_REMAP : usize = 0o40000;
const SHM_EXEC : usize = 0o100000;
const SHM_NORESERVE : usize = 0o10000;
const SHM_DEST : u32 = 0o1000;
const SHMMNI : usize = 4096;


/// Linux asm-generic `struct shmid64_ds`。
#[repr(C)]
#[derive(Clone, Copy, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct Shmid64Ds {
    perm : Ipc64Perm,
    segsz : u64,
    atime : i64,
    dtime : i64,
    ctime : i64,
    cpid : i32,
    lpid : i32,
    nattch : u64,
    unused4 : u64,
    unused5 : u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct Shminfo64 {
    shmmax : u64,
    shmmin : u64,
    shmmni : u64,
    shmseg : u64,
    shmall : u64,
    unused1 : u64,
    unused2 : u64,
    unused3 : u64,
    unused4 : u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct ShmInfo {
    used_ids : i32,
    _padding : u32,
    shm_tot : u64,
    shm_rss : u64,
    shm_swp : u64,
    swap_attempts : u64,
    swap_successes : u64,
}

const _ : () = assert!(core::mem::size_of::<Shmid64Ds>() == 112);
const _ : () = assert!(core::mem::size_of::<Shminfo64>() == 72);
const _ : () = assert!(core::mem::size_of::<ShmInfo>() == 48);

pub(crate) fn sys_shmget(args : SyscallArgs) -> UserRet {
    let key = args.arg(0);
    let size = args.arg(1);
    let flags = args.arg(2);
    let allowed_flags = 0o777 | ipc::shm::IPC_CREAT | ipc::shm::IPC_EXCL | SHM_NORESERVE;
    if flags & !allowed_flags != 0 {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let credentials = cred::current_credentials();
    let pid = process_id();
    let created = now_seconds();
    match ipc::shm::registry().lock()
                              .create_or_get_with_metadata(key,
                                                          size,
                                                          flags,
                                                          credentials.effective_uid.0,
                                                          credentials.effective_gid.0,
                                                          pid,
                                                          created)
    {
        Ok(shmid) => UserRet::from_success(shmid),
        Err(error) => UserRet::from_error(shm_error_to_errno(error)),
    }
}

pub(crate) fn sys_shmctl(args : SyscallArgs) -> UserRet {
    let shmid = args.arg(0);
    let cmd = args.arg(1) & !IPC_64;
    let pointer = args.arg(2);
    let credentials = cred::current_credentials();

    let result = match cmd {
        IPC_INFO => {
            if pointer == 0 {
                Err(ErrNo::EFAULT)
            } else {
                let stats = ipc::shm::registry().lock().stats();
                let page_size = mm::api::addr::PAGE_SIZE;
                let info = Shminfo64 {
                    shmmax : ipc::shm::MAX_SHM_SEGMENT_SIZE as u64,
                    shmmin : 1,
                    shmmni : SHMMNI as u64,
                    shmseg : SHMMNI as u64,
                    shmall : (ipc::shm::MAX_SHM_SEGMENT_SIZE / page_size * SHMMNI) as u64,
                    ..Shminfo64::default()
                };
                copy_to_user_struct(pointer, &info).map(|_| stats.max_id)
            }
        }
        SHM_INFO => {
            if pointer == 0 {
                Err(ErrNo::EFAULT)
            } else {
                let stats = ipc::shm::registry().lock().stats();
                let info = ShmInfo {
                    used_ids : stats.segment_count.min(i32::MAX as usize) as i32,
                    shm_tot : stats.total_pages as u64,
                    shm_rss : stats.total_pages as u64,
                    ..ShmInfo::default()
                };
                copy_to_user_struct(pointer, &info).map(|_| stats.max_id)
            }
        }
        IPC_STAT | SHM_STAT | SHM_STAT_ANY => {
            if pointer == 0 {
                Err(ErrNo::EFAULT)
            } else {
                let segment = ipc::shm::registry().lock()
                                                    .segment_info(shmid)
                                                    .map_err(shm_error_to_errno);
                segment.and_then(|segment| {
                    if cmd != SHM_STAT_ANY && !permissions(&segment).allows(&credentials, 4) {
                        return Err(ErrNo::EACCES);
                    }
                    let snapshot = segment_snapshot(&segment);
                    copy_to_user_struct(pointer, &snapshot).map(|_| {
                        if cmd == IPC_STAT { 0 } else { segment.shmid }
                    })
                })
            }
        }
        IPC_SET => {
            if pointer == 0 {
                Err(ErrNo::EFAULT)
            } else {
                let update = copy_from_user_struct::<Shmid64Ds>(pointer);
                update.and_then(|update| {
                    let changed = now_seconds();
                    let mut registry = ipc::shm::registry().lock();
                    let segment = registry.segment_info(shmid).map_err(shm_error_to_errno)?;
                    if !permissions(&segment).administer(&credentials) {
                        return Err(ErrNo::EPERM);
                    }
                    registry.update_permissions(shmid,
                                                update.perm.uid,
                                                update.perm.gid,
                                                update.perm.mode as usize,
                                                changed)
                            .map_err(shm_error_to_errno)?;
                    Ok(0)
                })
            }
        }
        IPC_RMID => {
            let mut registry = ipc::shm::registry().lock();
            let segment = registry.segment_info(shmid).map_err(shm_error_to_errno);
            segment.and_then(|segment| {
                if !permissions(&segment).administer(&credentials) {
                    return Err(ErrNo::EPERM);
                }
                registry.mark_removed(shmid).map_err(shm_error_to_errno)?;
                Ok(0)
            })
        }
        _ => Err(ErrNo::EINVAL),
    };
    match result {
        Ok(value) => UserRet::from_success(value),
        Err(error) => UserRet::from_error(error),
    }
}

fn now_seconds() -> i64 {
    platform::wall_clock::realtime_ns()
        .map(|ns| (ns / 1_000_000_000).min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn process_id() -> i32 {
    task::current_process_snapshot()
        .map(|process| process.pid.raw().min(i32::MAX as usize) as i32)
        .unwrap_or(0)
}

fn permissions(segment : &ipc::shm::ShmSegmentInfo) -> super::permission::IpcPermission {
    super::permission::IpcPermission {
        uid : segment.owner_uid, gid : segment.owner_gid, cuid : segment.creator_uid,
        cgid : segment.creator_gid, mode : segment.mode,
    }
}

fn segment_snapshot(segment : &ipc::shm::ShmSegmentInfo) -> Shmid64Ds {
    Shmid64Ds {
        perm : Ipc64Perm {
            key : segment.key as i32,
            uid : segment.owner_uid,
            gid : segment.owner_gid,
            cuid : segment.creator_uid,
            cgid : segment.creator_gid,
            mode : segment.mode as u32 |
                   if segment.marked_removed { SHM_DEST } else { 0 },
            ..Ipc64Perm::default()
        },
        segsz : segment.size as u64,
        atime : segment.attach_time,
        dtime : segment.detach_time,
        ctime : segment.change_time,
        cpid : segment.creator_pid,
        lpid : segment.last_pid,
        nattch : segment.nattch as u64,
        ..Shmid64Ds::default()
    }
}

pub(crate) fn sys_shmat(args : SyscallArgs) -> UserRet {
    task::register_address_space_cleanup(release_attachments);
    let Some(handle) = current_user_aspace_handle() else {
        return UserRet::from_error(ErrNo::EFAULT);
    };
    let Some(_mapping) = ipc::shm::MappingGuard::change(handle) else {
        return UserRet::from_error(ErrNo::EAGAIN);
    };
    let shmid = args.arg(0);
    let shmaddr = args.arg(1);
    let shmflg = args.arg(2);
    let allowed_flags = SHM_RDONLY | SHM_RND | SHM_REMAP | SHM_EXEC;
    if shmflg & !allowed_flags != 0 || (shmflg & SHM_REMAP != 0 && shmaddr == 0) {
        return UserRet::from_error(ErrNo::EINVAL);
    }
    let readonly = shmflg & SHM_RDONLY != 0;
    let executable = shmflg & SHM_EXEC != 0;
    let credentials = cred::current_credentials();

    let (reservation, segment) = {
        let mut reg = ipc::shm::registry().lock();
        let segment = match reg.segment_info(shmid) {
            Ok(segment) => segment,
            Err(error) => return UserRet::from_error(shm_error_to_errno(error)),
        };
        if !may_attach_segment(&segment, &credentials, readonly, executable) {
            return UserRet::from_error(ErrNo::EACCES);
        }
        match reg.begin_attach(shmid) {
            Ok(reservation) => reservation,
            Err(error) => return UserRet::from_error(shm_error_to_errno(error)),
        }
    };
    let pid = process_id();
    let attached = now_seconds();
    match install_reserved(ipc::shm::registry(), &reservation, handle, shmaddr, shmflg, &segment,
                           |registry, base| {
        registry.finish_attach_with_metadata(&reservation, handle, base, readonly, pid, attached)
    }) {
        Ok(base) => UserRet::from_success(base),
        Err(error) => UserRet::from_error(error),
    }
}

fn may_attach_segment(segment : &ipc::shm::ShmSegmentInfo,
                      credentials : &cred::api::ProcessCredentials,
                      readonly : bool,
                      executable : bool)
                      -> bool {
    let mut required = if readonly { 0o4 } else { 0o6 };
    if executable {
        required |= 0o1;
    }
    permissions(segment).allows(credentials, required)
}

pub(crate) fn sys_shmdt(args : SyscallArgs) -> UserRet {
    let Some(handle) = current_user_aspace_handle() else {
        return UserRet::from_error(ErrNo::EFAULT);
    };
    let Some(_mapping) = ipc::shm::MappingGuard::change(handle) else {
        return UserRet::from_error(ErrNo::EAGAIN);
    };
    let base = args.arg(0);
    // 先在锁内复制 attachment，再释放锁解除页表映射。attachment 仍保留在 registry 中，
    // 因而并发 IPC_RMID 不会在 unmap 前回收共享帧。
    let info = match ipc::shm::registry().lock()
                                         .attachment_info(handle, base)
    {
        Ok(info) => info,
        Err(error) => return UserRet::from_error(shm_error_to_errno(error)),
    };
    if let Err(error) = unmap_shared_range(handle, &info) {
        return UserRet::from_error(error);
    }
    let pid = process_id();
    let detached = now_seconds();
    match ipc::shm::registry().lock().detach_with_metadata(handle, base, pid, detached) {
        Ok(_) => UserRet::from_success(0),
        Err(error) => UserRet::from_error(shm_error_to_errno(error)),
    }
}

/// 仅在最后一个持有该地址空间的进程释放映像时注销共享映射。
fn release_attachments(handle : usize) {
    ipc::shm::registry().lock().drop_address_space(handle);
}

pub(crate) fn fork_attachments(parent : usize, child : usize) -> Result<(), ErrNo> {
    ipc::shm::registry().lock().fork_address_space(parent, child).map_err(shm_error_to_errno)
}

/// MappingGuard 排斥同一地址空间的 fork 快照与其它挂接操作。只在预留、
/// 最终登记和取消时短暂取得 registry 锁，绝不带着该锁进入 MM 或刷新 TLB。
fn install_reserved(registry : &spin::Mutex<ShmRegistry>,
                    reservation : &ShmAttachReservation,
                    handle : usize,
                    shmaddr : usize,
                    flags : usize,
                    segment : &ShmSegmentInfo,
                    finish : impl FnOnce(&mut ShmRegistry, usize) -> Result<ShmAttachInfo, ShmError>)
                    -> Result<usize, ErrNo> {
    let result = map_attach_pages(handle, shmaddr, flags, segment, |base| {
        finish(&mut registry.lock(), base)
    });
    if result.is_err() {
        // 准备对象及地址空间锁均已释放，IPC_RMID 可在此回收最后一个预留持有的帧。
        registry.lock().cancel_attach_reservation(reservation).map_err(shm_error_to_errno)?;
    }
    result
}

fn map_attach_pages(handle : usize,
                    shmaddr : usize,
                    flags : usize,
                    segment : &ShmSegmentInfo,
                    finish : impl FnOnce(usize) -> Result<ShmAttachInfo, ShmError>)
                    -> Result<usize, ErrNo> {
    use mm::api::addr::{VirtAddr, PAGE_SIZE};
    use mm::api::flags::MapFlags;
    use mm::api::mmap::{MmapKind, MmapRequest};
    use mm::api::perm::PagePerm;
    use mm::frame_alloctor::GlobalPhysFrameAllocator;

    let addr = if shmaddr == 0 {
        None
    } else if shmaddr % PAGE_SIZE == 0 {
        Some(shmaddr)
    } else if flags & SHM_RND != 0 {
        Some(shmaddr & !(PAGE_SIZE - 1))
    } else {
        return Err(ErrNo::EINVAL);
    };
    let mut map_flags = MapFlags::ANONYMOUS | MapFlags::SHARED;
    if addr.is_some() {
        map_flags |= if flags & SHM_REMAP != 0 {
            MapFlags::FIXED
        } else {
            MapFlags::FIXED_NOREPLACE
        };
    }
    let mut prot = PagePerm::U | PagePerm::R;
    if flags & SHM_RDONLY == 0 {
        prot |= PagePerm::W;
    }
    if flags & SHM_EXEC != 0 {
        prot |= PagePerm::X;
    }
    let req = MmapRequest { addr_hint : addr.map(VirtAddr),
                            len : segment.size,
                            prot,
                            flags : map_flags,
                            kind : MmapKind::Anonymous };
    mm::user_aspace::with_user_aspace_mut_and_flush(handle, |aspace| {
        let mut alloc = GlobalPhysFrameAllocator;
        let prepared = aspace.prepare_external(&mut alloc, req, &segment.pages)?;
        // 若登记失败，丢弃准备对象就能完整保留 SHM_REMAP 原先覆盖的页。
        // finish 返回时已释放 registry，commit 不再有可恢复的错误出口。
        match finish(prepared.base().0) {
            Ok(_) => Ok(Ok(prepared.commit().0)),
            Err(error) => Ok(Err(shm_error_to_errno(error))),
        }
    }).map_err(mm_err_to_errno)?
}

fn unmap_shared_range(handle : usize, info : &ShmAttachInfo) -> Result<(), ErrNo> {
    use mm::api::addr::VirtAddr;
    use mm::api::mmap::MmapOps;

    mm::user_aspace::with_user_aspace_mut_and_flush_if_changed(handle, |aspace| {
        let changed = MmapOps::munmap_external(aspace, VirtAddr(info.base), info.size)?;
        Ok(((), changed.changed()))
    }).map_err(mm_err_to_errno)
}

fn shm_error_to_errno(error : ShmError) -> ErrNo {
    match error {
        ShmError::Invalid => ErrNo::EINVAL,
        ShmError::Exists => ErrNo::EEXIST,
        ShmError::NoEntry => ErrNo::ENOENT,
        ShmError::NoMem => ErrNo::ENOMEM,
        ShmError::NoSys => ErrNo::ENOSYS,
    }
}

/// 用已失效的预留令牌让真实 registry 拒绝最后一步。测试私有段和临时地址空间
/// 不改变系统 SHM 编号，重试成功后仍按正常 shmdt 顺序先解映射再释放页。
#[cfg(feature = "self_test")]
pub(crate) fn self_test() {
    use mm::api::addr::{VirtAddr, PAGE_SIZE};
    use mm::api::address_space::AddressSpaceOps;
    use mm::api::flags::MapFlags;
    use mm::api::mmap::{MmapKind, MmapOps, MmapRequest};
    use mm::api::perm::PagePerm;
    use mm::frame_alloctor::{frame_ref_count, GlobalPhysFrameAllocator};

    mm::user_aspace::with_test_aspace(|handle| {
        let _mapping = ipc::shm::MappingGuard::change(handle).expect("exclusive test aspace");
        let base = 0x400000 - PAGE_SIZE;
        let addr = VirtAddr(base);
        let old = mm::user_aspace::with_user_aspace_mut(handle, |space| {
            space.mmap(&mut GlobalPhysFrameAllocator, MmapRequest {
                addr_hint : Some(addr), len : PAGE_SIZE, prot : PagePerm::R,
                flags : MapFlags::FIXED | MapFlags::SHARED | MapFlags::ANONYMOUS,
                kind : MmapKind::Anonymous,
            }, None)?;
            Ok(space.translate_addr(addr)?.expect("test page").floor_page())
        }).expect("map initial anonymous page");
        let registry = spin::Mutex::new(ShmRegistry::new());
        let id = registry.lock().create_or_get(ipc::shm::IPC_PRIVATE, 2 * PAGE_SIZE,
                                                ipc::shm::IPC_CREAT | 0o600, 0, 0).unwrap();
        let (expired, _) = registry.lock().begin_attach(id).unwrap();
        registry.lock().cancel_attach_reservation(&expired).unwrap();
        let (token, segment) = registry.lock().begin_attach(id).unwrap();
        let mut entered = false;
        let result = install_reserved(&registry, &token, handle, base, SHM_REMAP, &segment,
                                      |reg, selected| {
            entered = true;
            reg.finish_attach(&expired, handle, selected, false)
        });
        assert!(entered, "registration failure must occur after MM preparation");
        assert_eq!(result, Err(ErrNo::EINVAL));
        assert_eq!(registry.lock().segment_info(id).unwrap(), segment);
        assert!(registry.lock().attachments_for_space(handle).is_empty());
        assert_eq!(frame_ref_count(old), Ok(1));
        for &page in &segment.pages {
            assert_eq!(frame_ref_count(page), Ok(1));
        }
        mm::user_aspace::with_user_aspace_mut(handle, |space| {
            assert_eq!(space.translate_addr(addr)?, Some(old.start_addr()));
            assert_eq!(space.leaf_page_perm(addr.floor_page())?, Some(PagePerm::R | PagePerm::U));
            assert_eq!(space.translate_addr(VirtAddr(base + PAGE_SIZE))?, None);
            Ok(())
        }).expect("old mapping survives registration failure");

        let (token, segment) = registry.lock().begin_attach(id).unwrap();
        let result = install_reserved(&registry, &token, handle, base, SHM_REMAP, &segment,
                                      |reg, selected| reg.finish_attach(&token, handle, selected, false));
        assert_eq!(result, Ok(base));
        assert_eq!(registry.lock().segment_info(id).unwrap().nattch, 1);
        let info = registry.lock().attachment_info(handle, base).unwrap();
        unmap_shared_range(handle, &info).unwrap();
        registry.lock().detach(handle, base).unwrap();
        assert_eq!(registry.lock().segment_info(id).unwrap().nattch, 0);
        registry.lock().mark_removed(id).unwrap();
    });
    log::info!("[syscall/shm] SHM_REMAP registration rollback passed");
}
