//! 进程持有 POSIX 区间锁，打开文件描述持有 flock。两类锁按 inode 共用一个等待队列。
//! 访问者从全局表取得 Arc 并立即释放表锁。阻塞等待和唤醒期间不能持有 data 锁。
//! 进程退出扫描需要两把锁时，顺序固定为全局表 → inode 的 data。

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

use api_v0::{VfsError, VfsMetadata, VfsNodeType, VfsResult};
use spin::Mutex;
use task::ProcessId;
use waitqueue::{TaskWaitResult, WaitQueue};

mod records;
#[cfg(feature = "self_test")]
mod tests;
use records::{find_getlk_conflict, PosixLock};
#[cfg(feature = "self_test")]
pub(crate) use tests::self_test;

/// Linux `F_RDLCK`。
pub const F_RDLCK : i16 = 0;
/// Linux `F_WRLCK`。
pub const F_WRLCK : i16 = 1;
/// Linux `F_UNLCK`。
pub const F_UNLCK : i16 = 2;

/// Linux `struct flock`（64 位 ABI）。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Flock {
    pub l_type : i16,
    pub l_whence : i16,
    pub l_start : i64,
    pub l_len : i64,
    pub l_pid : i32,
}

pub const LOCK_SH : usize = 1;
pub const LOCK_EX : usize = 2;
pub const LOCK_UN : usize = 8;
pub const LOCK_NB : usize = 4;

/// 文件系统内 inode 键（`mount_id` + `inode`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct InodeKey {
    pub mount_id : u64,
    pub inode : u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LockType {
    Read,
    Write,
}

struct FlockState {
    shared_holders : Vec<u64>,
    exclusive : Option<u64>,
}

impl FlockState {
    fn new() -> Self {
        Self { shared_holders : Vec::new(),
               exclusive : None }
    }

    fn clear_owner(&mut self, owner : u64) {
        if self.exclusive == Some(owner) {
            self.exclusive = None;
        }
        self.shared_holders
            .retain(|p| *p != owner);
    }
}

struct InodeLockData {
    posix : Vec<PosixLock>,
    flock : FlockState,
}

impl InodeLockData {
    fn is_empty(&self) -> bool {
        self.posix
            .is_empty() &&
        self.flock
            .exclusive
            .is_none() &&
        self.flock
            .shared_holders
            .is_empty()
    }

    fn flock_blocked(&self, pid : ProcessId, owner : u64, op : usize) -> bool {
        if op == LOCK_UN {
            return false;
        }
        // 同一 OFD 可自行升降级。其它 OFD 的共享锁只阻塞独占请求。
        self.flock
            .exclusive
            .is_some_and(|held| held != owner) ||
        (op == LOCK_EX &&
         self.flock
             .shared_holders
             .iter()
             .any(|held| *held != owner)) ||
        posix_blocks_flock(&self.posix, pid, op)
    }
}

struct InodeLocks {
    data : Mutex<InodeLockData>,
    wait : WaitQueue,
}

impl InodeLocks {
    fn new() -> Arc<Self> {
        Arc::new(Self { data : Mutex::new(InodeLockData { posix : Vec::new(),
                                                          flock : FlockState::new() }),
                        wait : WaitQueue::new_named("file-lock") })
    }

    /// 用同一谓词在获取和入队时检查冲突。持锁时只判断和提交状态。
    fn update(&self,
              blocking : bool,
              blocked : impl Fn(&InodeLockData) -> bool,
              apply : impl FnOnce(&mut InodeLockData))
              -> VfsResult<()> {
        loop {
            {
                let mut data = self.data.lock();
                if !blocked(&data) {
                    apply(&mut data);
                    drop(data);
                    self.wait.wake_all();
                    return Ok(());
                }
            }
            if !blocking {
                return Err(VfsError::WouldBlock);
            }
            let result = self.wait
                             .wait_current_while(|| blocked(&self.data.lock()));
            if result == TaskWaitResult::Interrupted {
                return Err(VfsError::Interrupted);
            }
        }
    }
}

static LOCK_TABLE : Mutex<BTreeMap<InodeKey, Arc<InodeLocks>>> = Mutex::new(BTreeMap::new());

fn get_inode_locks(key : &InodeKey) -> Arc<InodeLocks> {
    let mut table = LOCK_TABLE.lock();
    table.entry(*key)
         .or_insert_with(InodeLocks::new)
         .clone()
}

/// 表锁同时保护查找和回收。先在锁内交还自己的引用，确认只有表持有该对象后
/// 才能摘除空条目。即使最后两位访问者同时退出，也不会拆散等待队列或遗留空条目。
fn finish_access(key : &InodeKey, locks : Arc<InodeLocks>) {
    let mut table = LOCK_TABLE.lock();
    let entry = table.get_mut(key)
                     .expect("inode lock entry pinned by active access");
    debug_assert!(Arc::ptr_eq(entry, &locks));
    drop(locks);
    if Arc::get_mut(entry).is_some_and(|locks| {
                              locks.data
                                   .get_mut()
                                   .is_empty()
                          })
    {
        let retired = table.remove(key);
        drop(table);
        drop(retired);
    }
}

fn with_inode_locks<R>(key : &InodeKey, f : impl FnOnce(&InodeLocks) -> R) -> R {
    let locks = get_inode_locks(key);
    let result = f(&locks);
    finish_access(key, locks);
    result
}

/// 从句柄元数据构造 inode 键；仅普通文件可上锁。
pub fn inode_key_from_metadata(meta : &VfsMetadata) -> Option<InodeKey> {
    if meta.node_type != VfsNodeType::File {
        return None;
    }
    Some(InodeKey { mount_id : meta.mount_id,
                    inode : meta.inode })
}

fn flock_type_from_i16(raw : i16) -> VfsResult<LockType> {
    match raw {
        F_RDLCK => Ok(LockType::Read),
        F_WRLCK => Ok(LockType::Write),
        _ => Err(VfsError::Unsupported),
    }
}

fn flock_blocks_posix(flock : &FlockState, typ : LockType) -> bool {
    match typ {
        LockType::Read => flock.exclusive
                               .is_some(),
        LockType::Write => {
            flock.exclusive
                 .is_some() ||
            !flock.shared_holders
                  .is_empty()
        }
    }
}

fn posix_blocks_flock(locks : &[PosixLock], pid : ProcessId, op : usize) -> bool {
    if (op & LOCK_EX) != 0 {
        return locks.iter()
                    .any(|l| l.pid != pid);
    }
    if (op & LOCK_SH) != 0 {
        return locks.iter()
                    .any(|l| l.pid != pid && l.typ == LockType::Write);
    }
    false
}

/// `fcntl(F_GETLK)`：无冲突时写回 `F_UNLCK`；有冲突时写回阻塞方信息。
pub fn posix_getlk(key : &InodeKey, pid : ProcessId, flock : &mut Flock) -> VfsResult<()> {
    let typ = flock_type_from_i16(flock.l_type)?;
    let start = flock.l_start as u64;
    let len = flock.l_len as u64;
    with_inode_locks(key, |locks| {
        let data = locks.data.lock();

        if flock_blocks_posix(&data.flock, typ) {
            flock.l_type = if data.flock
                                  .exclusive
                                  .is_some()
            {
                F_WRLCK
            } else {
                F_RDLCK
            };
            flock.l_whence = 0;
            flock.l_start = 0;
            flock.l_len = 0;
            flock.l_pid = data.flock
                              .exclusive
                              .or_else(|| {
                                  data.flock
                                      .shared_holders
                                      .first()
                                      .copied()
                              })
                              .map(|p| p as i32)
                              .unwrap_or(0);
            return Ok(());
        }

        if let Some((conflict, isect_start, isect_len)) =
            find_getlk_conflict(&data.posix, pid, typ, start, len)
        {
            flock.l_type = match conflict.typ {
                LockType::Read => F_RDLCK,
                LockType::Write => F_WRLCK,
            };
            flock.l_start = isect_start as i64;
            flock.l_len = isect_len as i64;
            flock.l_pid = conflict.pid.0 as i32;
            return Ok(());
        }

        // Linux：无冲突时仅清除 l_type，其余字段（含 l_pid）保持不变（fcntl05）。
        flock.l_type = F_UNLCK;
        Ok(())
    })
}

/// `fcntl(F_SETLK)` / `F_SETLKW`。
pub fn posix_setlk(key : &InodeKey,
                   pid : ProcessId,
                   flock : &Flock,
                   blocking : bool)
                   -> VfsResult<()> {
    let start = flock.l_start as u64;
    let len = flock.l_len as u64;
    with_inode_locks(key, |locks| {
        if flock.l_type == F_UNLCK {
            return locks.update(false,
                                |_| false,
                                |data| records::unlock(&mut data.posix, pid, start, len));
        }
        let typ = flock_type_from_i16(flock.l_type)?;
        locks.update(blocking,
                     |data| {
                         flock_blocks_posix(&data.flock, typ) ||
                         find_getlk_conflict(&data.posix, pid, typ, start, len).is_some()
                     },
                     |data| records::lock(&mut data.posix, pid, typ, start, len))
    })
}

/// `flock(2)`。owner 由首次打开的句柄分配，在 dup/fork 和短期租约之间保持不变。
pub fn flock_op(key : &InodeKey, pid : ProcessId, owner : u64, operation : usize) -> VfsResult<()> {
    let blocking = operation & LOCK_NB == 0;
    let op = operation & !LOCK_NB;
    if !matches!(op, LOCK_SH | LOCK_EX | LOCK_UN) {
        return Err(VfsError::Unsupported);
    }
    with_inode_locks(key, |locks| {
        locks.update(blocking,
                     |data| data.flock_blocked(pid, owner, op),
                     |data| match op {
                         LOCK_SH => {
                             data.flock.exclusive = None;
                             if !data.flock
                                     .shared_holders
                                     .contains(&owner)
                             {
                                 data.flock
                                     .shared_holders
                                     .push(owner);
                             }
                         }
                         LOCK_EX => {
                             data.flock
                                 .shared_holders
                                 .clear();
                             data.flock.exclusive = Some(owner);
                         }
                         _ => data.flock
                                  .clear_owner(owner),
                     })
    })
}

/// 释放本进程在该 inode 上的 POSIX 记录锁。flock 由最后一个 OFD 引用释放。
pub fn release_process_inode_locks(pid : ProcessId, key : &InodeKey) {
    let Some(locks) = LOCK_TABLE.lock()
                                .get(key)
                                .cloned()
    else {
        return;
    };
    {
        let mut data = locks.data.lock();
        data.posix
            .retain(|lock| lock.pid != pid);
    }
    locks.wait
         .wake_all();
    finish_access(key, locks);
}

/// 进程最后一个线程退出时，释放其在**全部** inode 上持有的 POSIX 记录锁。
///
/// Linux 语义：POSIX 记录锁属于进程（pid），进程结束即全部自动释放。WaterOS
/// 的锁表是全局静态表，若只依赖 `close` 路径释放，孤儿进程（父进程不 reap）会
/// 永久残留锁，导致后续同文件加锁被 `pid` 挡住（如 dpkg frontend lock）。
pub fn release_process_all_locks(pid : ProcessId) {
    let mut drained = Vec::new();
    {
        let table = LOCK_TABLE.lock();
        for (key, locks) in table.iter() {
            let mut data = locks.data.lock();
            let before = data.posix.len();
            data.posix
                .retain(|lock| lock.pid != pid);
            if data.posix.len() != before {
                drained.push((*key, locks.clone()));
            }
        }
    }
    for (key, locks) in drained {
        locks.wait
             .wake_all();
        finish_access(&key, locks);
    }
}

/// 关闭一个打开文件描述时释放其 `flock(2)` 锁。
pub(crate) fn release_flock_owner(key : &InodeKey, owner : u64) {
    let Some(locks) = LOCK_TABLE.lock()
                                .get(key)
                                .cloned()
    else {
        return;
    };
    {
        let mut data = locks.data.lock();
        data.flock
            .clear_owner(owner);
    }
    locks.wait
         .wake_all();
    finish_access(key, locks);
}
