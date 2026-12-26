//! epoll 实例由 VFS 打开文件描述持有。关注项以注册时的 fd 与 OFD 身份共同索引。

use alloc::{
    boxed::Box,
    collections::BTreeMap,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicU64, Ordering};

use api_v0::ErrNo;
use spin::Mutex;
use vfs::api::{
    VfsIoHandle, VfsMetadata, VfsNodeType, VfsPollSnapshot, VfsResourceKind, VfsResult,
};
use vfs::fd::{FdIoLease, WeakFdIoLease};

use crate::poll_engine::{poll_snapshot_lease, POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT};
use crate::vfs_util::vfs_error_to_errno;

static NEXT_EPOLL_INODE : AtomicU64 = AtomicU64::new(1);
// 限制嵌套图的写操作。仅新增 epoll -> epoll 边需要串行化检查与插入。
static NESTED_ADD : Mutex<()> = Mutex::new(());

type Key = (usize, usize);
pub(crate) type Instance = Arc<Mutex<EpollInstance>>;

#[derive(Clone)]
pub(crate) struct EpollInterest {
    pub target : WeakFdIoLease,
    nested : Option<Weak<Mutex<EpollInstance>>>,
    pub events : u32,
    pub data : u64,
    pub edge_state : VfsPollSnapshot,
    delivering : bool,
    pub oneshot_armed : bool,
    revision : u64,
}

impl EpollInterest {
    /// 查询和消费必须分离。嵌套 epoll 的 poll 只能观察，不得领取子事件。
    pub(crate) fn observe(&self, target : &FdIoLease) -> Option<(VfsPollSnapshot, u32)> {
        let requested = epoll_to_poll_events(self.events);
        let mut snapshot = poll_snapshot_lease(target, requested);
        if snapshot.revents & POLLNVAL != 0 {
            return None;
        }
        snapshot.revents &= requested | POLLERR | POLLHUP;
        let triggered =
            self.events & EPOLLET == 0 || snapshot.has_new_events(self.edge_state, POLLIN, POLLOUT);
        let events = if triggered {
            poll_to_epoll_events(snapshot.revents)
        } else {
            0
        };
        Some((snapshot, events))
    }
}

pub(crate) struct EpollInstance {
    interests : BTreeMap<Key, EpollInterest>,
    inode : u64,
    revision : u64,
}

impl EpollInstance {
    /// 获取独立快照。弱引用在最后一个描述符及在途 I/O 释放后失效。
    pub(crate) fn snapshot(&mut self) -> Vec<(Key, EpollInterest)> {
        self.prune();
        self.interests
            .iter()
            .filter(|(_, interest)| interest.oneshot_armed && !interest.delivering)
            .map(|(&key, interest)| (key, interest.clone()))
            .collect()
    }

    fn prune(&mut self) {
        self.interests
            .retain(|_, interest| {
                !interest.target
                         .is_expired()
            });
    }

    /// 多个 waiter 可能同时在无锁状态下扫描。先领取，再在实例锁外复制到用户。
    pub(crate) fn claim(&mut self, key : Key, interest : &EpollInterest) -> bool {
        let Some(slot) = self.interests
                             .get_mut(&key)
        else {
            return false;
        };
        if slot.revision != interest.revision || slot.delivering || !slot.oneshot_armed {
            return false;
        }
        slot.delivering = true;
        true
    }

    /// 仅回滚自己领取的旧注册。MOD、DEL 或重新 ADD 都会使旧领取失效。
    pub(crate) fn cancel(&mut self, key : Key, interest : &EpollInterest) {
        if let Some(slot) = self.interests
                                .get_mut(&key)
        {
            if slot.revision == interest.revision {
                slot.delivering = false;
            }
        }
    }

    /// 未交付的下降沿也要记录，但不能覆盖另一个 waiter 已领取的事件。
    pub(crate) fn commit(&mut self,
                         key : Key,
                         interest : &EpollInterest,
                         snapshot : VfsPollSnapshot,
                         delivered : bool) {
        let Some(slot) = self.interests
                             .get_mut(&key)
        else {
            return;
        };
        if slot.revision != interest.revision || slot.delivering != delivered {
            return;
        }
        self.revision = self.revision
                            .wrapping_add(1);
        slot.revision = self.revision;
        slot.delivering = false;
        slot.edge_state = snapshot;
        if delivered && slot.events & EPOLLONESHOT != 0 {
            slot.oneshot_armed = false;
        }
    }
}

fn check_link(parent : &Instance, child : &Instance, remaining : usize) -> Result<(), ErrNo> {
    if Arc::ptr_eq(parent, child) || remaining == 0 {
        return Err(ErrNo::ELOOP);
    }
    // 每次只持一个实例锁。不要在图遍历期间递归持锁或获取 OFD 锁。
    let next : Vec<_> = child.lock()
                             .interests
                             .values()
                             .filter_map(|i| {
                                 i.nested
                                  .as_ref()?
                                  .upgrade()
                             })
                             .collect();
    for node in next {
        check_link(parent, &node, remaining - 1)?;
    }
    Ok(())
}

/// 更新和删除必须同时匹配描述符编号与原打开文件对象。
pub(crate) fn control(instance : &Instance,
                      op : usize,
                      fd : usize,
                      target : &FdIoLease,
                      event : EpollEvent)
                      -> Result<(), ErrNo> {
    let nested = if target.resource_kind() == VfsResourceKind::Epoll {
        let inner = target.handle_state::<EpollHandle, _>(|h| h.inner.clone())
                          .map_err(vfs_error_to_errno)?
                          .ok_or(ErrNo::EINVAL)?;
        if Arc::ptr_eq(instance, &inner) {
            return Err(ErrNo::EINVAL);
        }
        Some(inner)
    } else {
        None
    };
    let _guard = if let (EPOLL_CTL_ADD, Some(child)) = (op, nested.as_ref()) {
        let guard = NESTED_ADD.lock();
        check_link(instance, child, 5)?;
        Some(guard)
    } else {
        None
    };
    let target = target.downgrade();
    let key = (fd, target.identity());
    let mut state = instance.lock();
    state.prune();
    match op {
        EPOLL_CTL_DEL => {
            return state.interests
                        .remove(&key)
                        .map(|_| ())
                        .ok_or(ErrNo::ENOENT)
        }
        EPOLL_CTL_ADD
            if state.interests
                    .contains_key(&key) =>
        {
            return Err(ErrNo::EEXIST)
        }
        EPOLL_CTL_MOD
            if !state.interests
                     .contains_key(&key) =>
        {
            return Err(ErrNo::ENOENT)
        }
        EPOLL_CTL_ADD | EPOLL_CTL_MOD => {}
        _ => return Err(ErrNo::EINVAL),
    }
    state.revision = state.revision
                          .wrapping_add(1);
    let revision = state.revision;
    state.interests
         .insert(key, EpollInterest { target,
                                      nested:
                                          nested.as_ref()
                                                .map(Arc::downgrade),
                                      events:
                                          event.events,
                                      data:
                                          event.data,
                                      edge_state:
                                          VfsPollSnapshot::default(),
                                      delivering:
                                          false,
                                      oneshot_armed:
                                          true,
                                      revision });
    Ok(())
}

#[derive(Clone)]
pub(crate) struct EpollHandle {
    inner : Instance,
}

impl EpollHandle {
    pub(crate) fn new() -> Self {
        let state = EpollInstance { interests : BTreeMap::new(),
                                    inode : NEXT_EPOLL_INODE.fetch_add(1, Ordering::Relaxed),
                                    revision : 0 };
        Self { inner : Arc::new(Mutex::new(state)) }
    }
}

pub(crate) fn lookup(fd : usize) -> Result<Instance, ErrNo> {
    vfs::fd::current_handle_state::<EpollHandle, _>(fd, |h| h.inner.clone())
        .map_err(vfs_error_to_errno)?.ok_or(ErrNo::EINVAL)
}

impl VfsIoHandle for EpollHandle {
    fn resource_kind(&self) -> VfsResourceKind { VfsResourceKind::Epoll }

    fn open_accmode(&self) -> u32 { 2 }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        if events & POLLIN == 0 {
            return Ok(0);
        }
        let interests = self.inner
                            .lock()
                            .snapshot();
        for (_, interest) in interests {
            let Some(lease) = interest.target
                                      .upgrade()
            else {
                continue;
            };
            if interest.observe(&lease)
                       .is_some_and(|(_, events)| events != 0)
            {
                return Ok(POLLIN);
            }
        }
        Ok(0)
    }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> { Ok(Box::new(self.clone())) }

    fn metadata(&self) -> VfsResult<VfsMetadata> {
        let inode = self.inner
                        .lock()
                        .inode;
        Ok(VfsMetadata { node_type : VfsNodeType::Special,
                         size : 0,
                         mode : 0o0600,
                         device_major : 0,
                         device_minor : 0,
                         inode,
                         mount_id : 0,
                         nlink : 1,
                         uid : 0,
                         gid : 0 })
    }
}

pub(crate) const EPOLLIN : u32 = 0x001;
pub(crate) const EPOLLOUT : u32 = 0x004;
pub(crate) const EPOLLPRI : u32 = 0x002;
pub(crate) const EPOLLERR : u32 = 0x008;
pub(crate) const EPOLLHUP : u32 = 0x010;
pub(crate) const EPOLLRDHUP : u32 = 0x2000;
pub(crate) const EPOLLET : u32 = 0x8000_0000;
pub(crate) const EPOLLONESHOT : u32 = 0x4000_0000;
pub(crate) const EPOLL_CLOEXEC : usize = 0o2000000;

pub(crate) const EPOLL_CTL_ADD : usize = 1;
pub(crate) const EPOLL_CTL_DEL : usize = 2;
pub(crate) const EPOLL_CTL_MOD : usize = 3;

pub(crate) const EPOLL_VALID_EVENTS : u32 =
    EPOLLIN | EPOLLOUT | EPOLLPRI | EPOLLERR | EPOLLHUP | EPOLLRDHUP | EPOLLET | EPOLLONESHOT;

#[derive(Clone, Copy, Default)]
pub(crate) struct EpollEvent {
    pub events : u32,
    pub data : u64,
}

impl EpollEvent {
    /// 两个目标 ABI 都在偏移 8 处保存 data。
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) const EVENT_DATA_OFFSET : usize = 8;
    #[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64")))]
    pub(crate) const EVENT_DATA_OFFSET : usize = 4;
    /// 当前镜像的 64 位 glibc 把 `data` 对齐到 8 字节，事件结构为 16 字节。
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) const ABI_SIZE : usize = 16;
    #[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64")))]
    pub(crate) const ABI_SIZE : usize = 12;

    pub(crate) fn from_abi_bytes(bytes : &[u8; Self::ABI_SIZE]) -> Self {
        Self { events : u32::from_ne_bytes(bytes[..4].try_into()
                                                     .expect("epoll events width")),
               data : u64::from_ne_bytes(bytes[Self::EVENT_DATA_OFFSET..].try_into()
                                                                         .expect("epoll data \
                                                                                  width")) }
    }

    pub(crate) fn to_abi_bytes(self) -> [u8; Self::ABI_SIZE] {
        let mut bytes = [0; Self::ABI_SIZE];
        bytes[..4].copy_from_slice(&self.events
                                        .to_ne_bytes());
        bytes[Self::EVENT_DATA_OFFSET..].copy_from_slice(&self.data
                                                              .to_ne_bytes());
        bytes
    }
}

pub(crate) fn epoll_to_poll_events(events : u32) -> i16 {
    let mut poll = 0i16;
    if events & EPOLLIN != 0 {
        poll |= POLLIN;
    }
    if events & EPOLLOUT != 0 {
        poll |= crate::poll_engine::POLLOUT;
    }
    if events & EPOLLRDHUP != 0 {
        poll |= crate::poll_engine::POLLRDHUP;
    }
    if events & EPOLLPRI != 0 {
        poll |= crate::poll_engine::POLLPRI;
    }
    if events & EPOLLERR != 0 {
        poll |= crate::poll_engine::POLLERR;
    }
    if events & EPOLLHUP != 0 {
        poll |= crate::poll_engine::POLLHUP;
    }
    poll
}

pub(crate) fn poll_to_epoll_events(revents : i16) -> u32 {
    let mut events = 0u32;
    if revents & POLLIN != 0 {
        events |= EPOLLIN;
    }
    if revents & crate::poll_engine::POLLOUT != 0 {
        events |= EPOLLOUT;
    }
    if revents & crate::poll_engine::POLLRDHUP != 0 {
        events |= EPOLLRDHUP;
    }
    if revents & crate::poll_engine::POLLPRI != 0 {
        events |= EPOLLPRI;
    }
    if revents & crate::poll_engine::POLLERR != 0 {
        events |= EPOLLERR;
    }
    if revents & crate::poll_engine::POLLHUP != 0 {
        events |= EPOLLHUP;
    }
    events
}

#[cfg(test)]
mod tests {
    use super::EpollEvent;

    #[test]
    fn epoll_event_uses_linux_packed_abi() {
        let event = EpollEvent { events : 0x8123_4567,
                                 data : 0x0123_4567_89AB_CDEF };
        let bytes = event.to_abi_bytes();

        assert_eq!(bytes.len(), EpollEvent::ABI_SIZE);
        assert_eq!(&bytes[..4],
                   &event.events
                         .to_ne_bytes());
        assert_eq!(&bytes[EpollEvent::EVENT_DATA_OFFSET..],
                   &event.data
                         .to_ne_bytes());

        let decoded = EpollEvent::from_abi_bytes(&bytes);
        assert_eq!(decoded.events, event.events);
        assert_eq!(decoded.data, event.data);
    }

    #[test]
    fn epoll_instance_lifetime_follows_handles() {
        let first = super::EpollHandle::new();
        let weak = super::Arc::downgrade(&first.inner);
        let second = first.clone();
        drop(first);
        assert!(weak.upgrade()
                    .is_some());
        drop(second);
        assert!(weak.upgrade()
                    .is_none());
    }
}
