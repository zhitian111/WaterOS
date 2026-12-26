//! 单张描述符表的编号分配、替换与区间操作。这里不调用具体句柄，也不处理任务关系。

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use api_v0::{VfsError, VfsResult};

use crate::open_description::SharedIoHandle;

/// Linux `FD_CLOEXEC` 描述符标志。
pub const FD_CLOEXEC : u8 = 1;
/// 对外提供的 `O_PATH` 分类位，实际状态由打开文件描述持有。
pub const FD_PATH_ONLY : u8 = 2;

/// 槽位快照保留对原 OFD 的强引用。后续关闭、换号或复用都不会改变这份快照。
#[derive(Clone)]
pub struct FdSlotSnapshot {
    pub handle : SharedIoHandle,
    pub cloexec : bool,
}

impl FdSlotSnapshot {
    pub(crate) fn new(handle : SharedIoHandle, cloexec : bool) -> Self { Self { handle, cloexec } }

    pub fn flags(&self) -> u8 {
        let flags = if self.cloexec { FD_CLOEXEC } else { 0 };
        if self.handle
               .is_path_only()
        {
            flags | FD_PATH_ONLY
        } else {
            flags
        }
    }
}

/// 只存储已打开的编号，避免稀疏 dup3 使每个空洞都消耗内存。
#[derive(Clone, Default)]
pub(crate) struct FdTable {
    slots : BTreeMap<usize, FdSlotSnapshot>,
    // 小于此值的 fd 全部已占用。对最低可用编号的连续分配不必从 0 重新扫描。
    next_free : usize,
}

impl FdTable {
    pub(crate) fn len(&self) -> usize { self.slots.len() }

    pub(crate) fn numbers(&self) -> Vec<usize> {
        self.slots
            .keys()
            .copied()
            .collect()
    }

    pub(crate) fn handles(&self) -> impl Iterator<Item = SharedIoHandle> + '_ {
        self.slots
            .values()
            .map(|slot| slot.handle.clone())
    }

    pub(crate) fn into_handles(self) -> Vec<SharedIoHandle> {
        self.slots
            .into_values()
            .map(|slot| slot.handle)
            .collect()
    }

    pub(crate) fn get(&self, fd : usize) -> VfsResult<&FdSlotSnapshot> {
        self.slots
            .get(&fd)
            .ok_or(VfsError::BadFd)
    }

    pub(crate) fn get_mut(&mut self, fd : usize) -> VfsResult<&mut FdSlotSnapshot> {
        self.slots
            .get_mut(&fd)
            .ok_or(VfsError::BadFd)
    }

    /// RLIMIT_NOFILE 限制新描述符的编号。缩小上限后，原有的高编号仍可继续使用。
    pub(crate) fn available(&self,
                            minfd : usize,
                            limit : usize,
                            reserved : &BTreeSet<usize>)
                            -> VfsResult<usize> {
        let mut fd = minfd.max(self.next_free);
        while fd < limit {
            if !self.slots
                    .contains_key(&fd) &&
               !reserved.contains(&fd)
            {
                return Ok(fd);
            }
            fd += 1;
        }
        Err(VfsError::TooManyOpenFiles)
    }

    pub(crate) fn install(&mut self, fd : usize, slot : FdSlotSnapshot) -> Option<SharedIoHandle> {
        if fd == self.next_free {
            self.next_free += 1;
        }
        self.slots
            .insert(fd, slot)
            .map(|old| old.handle)
    }

    pub(crate) fn remove(&mut self, fd : usize) -> VfsResult<SharedIoHandle> {
        let slot = self.slots
                       .remove(&fd)
                       .ok_or(VfsError::BadFd)?;
        self.next_free = self.next_free
                             .min(fd);
        Ok(slot.handle)
    }

    pub(crate) fn take_matching(&mut self,
                                first : usize,
                                last : usize,
                                cloexec_only : bool)
                                -> Vec<SharedIoHandle> {
        if first > last {
            return Vec::new();
        }
        let removed = self.slots
                          .extract_if(first..=last, |_, slot| {
                              !cloexec_only || slot.cloexec
                          });
        removed.map(|(fd, slot)| {
                   self.next_free = self.next_free
                                        .min(fd);
                   slot.handle
               })
               .collect()
    }

    pub(crate) fn set_cloexec(&mut self, first : usize, last : usize, cloexec : bool) {
        if first <= last {
            for (_, slot) in self.slots
                                 .range_mut(first..=last)
            {
                slot.cloexec = cloexec;
            }
        }
    }
}
