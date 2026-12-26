//! 任务到描述符表的绑定。`CLONE_FILES` 共享同一个表 ID；fork/unshare 分配独立
//! ID 并共享只读槽位快照。表的寿命独立于创建者的 TaskId，可安全复用已退出的 TID。
//! 所有注册表操作由调用者串行化，摘下的句柄交给调用者在锁外关闭。

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;

use api_v0::{
    VfsError, VfsFdSession, VfsIoHandle, VfsResult, VFS_STDERR_FD, VFS_STDIN_FD, VFS_STDOUT_FD,
};

use crate::console_device::{default_stdin_handle, default_stdout_handle};
use crate::fd_table::{FdSlotSnapshot, FdTable};
pub use crate::fd_table::{FD_CLOEXEC, FD_PATH_ONLY};
use crate::open_description::SharedIoHandle;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TableId(usize);

struct Files {
    members : usize,
    table : Arc<FdTable>,
    // 创建描述符时预留的编号。fork/unshare 只复制已安装描述符。
    reserved : BTreeSet<usize>,
}

impl Files {
    fn available(&self, minfd : usize, limit : usize) -> VfsResult<usize> {
        self.table
            .available(minfd, limit, &self.reserved)
    }

    fn install(&mut self, fd : usize, slot : FdSlotSnapshot) -> Option<SharedIoHandle> {
        Arc::make_mut(&mut self.table).install(fd, slot)
    }
}

/// 同一张表的未发布槽位。调用方必须用 `finish_reservation` 发布或撤销。
#[must_use]
pub struct FdReservation<const N: usize> {
    table_id : TableId,
    fds : [usize; N],
}

impl<const N: usize> FdReservation<N> {
    pub fn fds(&self) -> [usize; N] { self.fds }
}

/// 内核 fd 注册表。普通描述符修改只更新一张表，任务的绑定只在继承、分离和退出时改变。
pub struct PerTaskFdRegistry {
    bindings : BTreeMap<task::TaskId, TableId>,
    tables : BTreeMap<TableId, Files>,
    next_id : usize,
}

impl PerTaskFdRegistry {
    pub const fn new() -> Self {
        Self { bindings : BTreeMap::new(),
               tables : BTreeMap::new(),
               next_id : 0 }
    }

    fn bind(&mut self, task : task::TaskId, table : Arc<FdTable>) -> TableId {
        let id = TableId(self.next_id);
        self.next_id = self.next_id
                           .checked_add(1)
                           .expect("fd table ID space exhausted");
        self.tables
            .insert(id, Files { members : 1,
                                table,
                                reserved : BTreeSet::new() });
        self.bindings
            .insert(task, id);
        id
    }

    fn ensure_task(&mut self, task : task::TaskId) -> TableId {
        if let Some(&id) = self.bindings
                               .get(&task)
        {
            return id;
        }
        let mut table = FdTable::default();
        for (fd, io) in [(VFS_STDIN_FD, default_stdin_handle()),
                         (VFS_STDOUT_FD, default_stdout_handle()),
                         (VFS_STDERR_FD, default_stdout_handle())]
        {
            table.install(fd,
                          FdSlotSnapshot::new(SharedIoHandle::new(io, false), false));
        }
        self.bind(task, Arc::new(table))
    }

    fn files(&mut self, task : task::TaskId) -> &mut Files {
        let id = self.ensure_task(task);
        self.tables
            .get_mut(&id)
            .expect("fd table binding")
    }

    fn table_mut(&mut self, task : task::TaskId) -> &mut FdTable {
        Arc::make_mut(&mut self.files(task)
                               .table)
    }

    /// 已绑定任务数、独立描述符表数、各表已发布的槽位总数。
    pub fn debug_counts(&self) -> (usize, usize, usize) {
        let open = self.tables
                       .values()
                       .map(|files| files.table.len())
                       .sum();
        (self.bindings.len(), self.tables.len(), open)
    }

    /// 只观察存在的表，查询退出任务不会重建 stdio。
    pub fn open_fds_for_task(&self, task : task::TaskId) -> Vec<usize> {
        self.bindings
            .get(&task)
            .map(|id| {
                self.tables[id].table
                               .numbers()
            })
            .unwrap_or_default()
    }

    /// 克隆已打开对象，供调用者在锁外进行写回。
    pub fn all_open_handles(&self) -> Vec<SharedIoHandle> {
        self.tables
            .values()
            .flat_map(|files| {
                files.table
                     .handles()
            })
            .collect()
    }

    /// 返回已绑定任务的句柄，供跨任务查询。查询不创建缺失的映射。
    pub fn existing_handle(&self, task : task::TaskId, fd : usize) -> VfsResult<SharedIoHandle> {
        let id = self.bindings
                     .get(&task)
                     .ok_or(VfsError::BadFd)?;
        Ok(self.tables[id].table
                          .get(fd)?
                          .handle
                          .clone())
    }

    /// 一次查询同时快照描述符标志与打开文件描述。
    pub fn fd_slot_for_task(&mut self,
                            task : task::TaskId,
                            fd : usize)
                            -> VfsResult<FdSlotSnapshot> {
        self.files(task)
            .table
            .get(fd)
            .cloned()
    }

    pub fn io_handle_for_task(&mut self,
                              task : task::TaskId,
                              fd : usize)
                              -> VfsResult<SharedIoHandle> {
        Ok(self.fd_slot_for_task(task, fd)?
               .handle)
    }

    /// 按最低可用编号安装。调用方保留传入句柄，失败时在注册表锁外释放。
    pub fn install_fd(&mut self,
                      task : task::TaskId,
                      handle : &SharedIoHandle,
                      minfd : usize,
                      cloexec : bool)
                      -> VfsResult<usize> {
        let limit = task::nofile_rlimit_for_task(task) as usize;
        let files = self.files(task);
        let fd = files.available(minfd, limit)?;
        files.install(fd,
                      FdSlotSnapshot::new(handle.clone(), cloexec));
        Ok(fd)
    }

    /// 按升序选择最低可用编号。全部可用才预留，失败时不留下部分占用。
    pub fn reserve_fds<const N: usize>(&mut self,
                                       task : task::TaskId)
                                       -> VfsResult<FdReservation<N>> {
        let limit = task::nofile_rlimit_for_task(task) as usize;
        let table_id = self.ensure_task(task);
        let files = self.tables
                        .get_mut(&table_id)
                        .expect("fd table binding");
        let mut fds = [0; N];
        let mut minfd = 0;
        for fd in &mut fds {
            *fd = files.available(minfd, limit)?;
            minfd = *fd + 1;
        }
        files.reserved
             .extend(fds);
        Ok(FdReservation { table_id, fds })
    }

    /// 在原表上一并发布槽位，或撤销预留。即使任务 ID 复用也不能操作另一张表。
    pub fn finish_reservation<const N: usize>(&mut self,
                                              reservation : FdReservation<N>,
                                              commit : Option<([&SharedIoHandle; N], bool)>)
                                              -> VfsResult<()> {
        let files = self.tables
                        .get_mut(&reservation.table_id)
                        .ok_or(VfsError::BadFd)?;
        for fd in reservation.fds {
            files.reserved
                 .remove(&fd);
        }
        if let Some((handles, cloexec)) = commit {
            for (fd, handle) in reservation.fds
                                           .into_iter()
                                           .zip(handles)
            {
                files.install(fd,
                              FdSlotSnapshot::new(handle.clone(), cloexec));
            }
        }
        Ok(())
    }

    /// 在同一临界区取源并安装别名，保留 OFD（包括 O_PATH），独立设置 CLOEXEC。
    pub fn dup_fd_for_task(&mut self,
                           task : task::TaskId,
                           oldfd : usize,
                           minfd : usize,
                           cloexec : bool)
                           -> VfsResult<usize> {
        let handle = self.io_handle_for_task(task, oldfd)?;
        self.install_fd(task, &handle, minfd, cloexec)
    }

    /// 按指定编号原子替换。返回被覆盖的打开文件描述，交给调用者锁外关闭。
    pub fn dup3_fd_for_task(&mut self,
                            task : task::TaskId,
                            oldfd : usize,
                            newfd : usize,
                            cloexec : bool)
                            -> VfsResult<Option<SharedIoHandle>> {
        if newfd >= task::nofile_rlimit_for_task(task) as usize {
            return Err(VfsError::BadFd);
        }
        let files = self.files(task);
        let handle = files.table
                          .get(oldfd)?
                          .handle
                          .clone();
        if files.reserved
                .contains(&newfd)
        {
            return Err(VfsError::Busy);
        }
        Ok(files.install(newfd,
                         FdSlotSnapshot::new(handle, cloexec)))
    }

    pub fn get_fd_flags(&mut self, task : task::TaskId, fd : usize) -> VfsResult<usize> {
        Ok(usize::from(self.files(task)
                           .table
                           .get(fd)?
                           .cloexec))
    }

    pub fn set_fd_flags(&mut self,
                        task : task::TaskId,
                        fd : usize,
                        flags : usize)
                        -> VfsResult<()> {
        self.table_mut(task)
            .get_mut(fd)?
            .cloexec = flags & usize::from(FD_CLOEXEC) != 0;
        Ok(())
    }

    pub fn set_fd_range_cloexec(&mut self,
                                task : task::TaskId,
                                first : usize,
                                last : usize,
                                cloexec : bool)
                                -> VfsResult<()> {
        self.table_mut(task)
            .set_cloexec(first, last, cloexec);
        Ok(())
    }

    pub fn is_fd_path_only(&mut self, task : task::TaskId, fd : usize) -> VfsResult<bool> {
        Ok(self.files(task)
               .table
               .get(fd)?
               .handle
               .is_path_only())
    }

    /// 立即移除槽位。其它别名和在途 I/O 继续持有原 OFD。
    pub fn take_fd_for_close(&mut self,
                             task : task::TaskId,
                             fd : usize)
                             -> VfsResult<SharedIoHandle> {
        self.table_mut(task)
            .remove(fd)
    }

    pub fn take_fd_range_for_close(&mut self,
                                   task : task::TaskId,
                                   first : usize,
                                   last : usize)
                                   -> Vec<SharedIoHandle> {
        self.table_mut(task)
            .take_matching(first, last, false)
    }

    /// exec 成功后即使没有 CLOEXEC 槽位也要退出 CLONE_FILES 共享关系。
    pub fn take_cloexec_fds_for_task(&mut self, task : task::TaskId) -> Vec<SharedIoHandle> {
        self.unshare_fd_table(task);
        self.table_mut(task)
            .take_matching(0, usize::MAX, true)
    }

    /// 仅用于没有父进程的任务；已有表不会被重置。
    pub fn init_child_fd_table(&mut self, child : task::TaskId) { self.ensure_task(child); }

    /// fork 创建独立表，发布的槽位通过 Arc 写时复制。返回子任务之前的遗留句柄。
    pub fn copy_fd_table_from_parent(&mut self,
                                     child : task::TaskId,
                                     parent : task::TaskId)
                                     -> Vec<SharedIoHandle> {
        let snapshot = self.files(parent)
                           .table
                           .clone();
        let retired = self.drain_task_fd_table(child);
        self.bind(child, snapshot);
        retired
    }

    /// CLONE_FILES 共享所有描述符修改，独立于 CLONE_FS。
    pub fn share_fd_table_from_parent(&mut self,
                                      child : task::TaskId,
                                      parent : task::TaskId)
                                      -> Vec<SharedIoHandle> {
        if child == parent {
            return Vec::new();
        }
        let id = self.ensure_task(parent);
        let retired = self.drain_task_fd_table(child);
        self.bindings
            .insert(child, id);
        self.tables
            .get_mut(&id)
            .expect("parent fd table")
            .members += 1;
        retired
    }

    pub fn is_fd_table_shared(&self, task : task::TaskId) -> bool {
        self.bindings
            .get(&task)
            .is_some_and(|id| self.tables[id].members > 1)
    }

    /// 只分离描述符表。即使具体句柄不支持临时 duplicate，所有描述符也完整保留。
    pub fn unshare_fd_table(&mut self, task : task::TaskId) {
        let files = self.files(task);
        if files.members > 1 {
            files.members -= 1;
            let snapshot = files.table.clone();
            self.bind(task, snapshot);
        }
    }

    /// 解绑任务。只有最后一位成员并且没有其它 fork 快照时才需要逐槽关闭。
    pub fn drain_task_fd_table(&mut self, task : task::TaskId) -> Vec<SharedIoHandle> {
        let Some(id) = self.bindings
                           .remove(&task)
        else {
            return Vec::new();
        };
        let files = self.tables
                        .get_mut(&id)
                        .expect("fd table binding");
        files.members -= 1;
        if files.members != 0 {
            return Vec::new();
        }
        let files = self.tables
                        .remove(&id)
                        .expect("last fd table member");
        Arc::into_inner(files.table).map(FdTable::into_handles)
                                    .unwrap_or_default()
    }
}

/// 兼容会话接口仅用于独占的本地 registry。全局 fd 表经 facade 分离摘槽与清理。
impl VfsFdSession for PerTaskFdRegistry {
    fn get_io(&mut self, fd : usize) -> VfsResult<&mut (dyn VfsIoHandle + '_)> {
        let task = task::current_task_id().ok_or(VfsError::NoTask)?;
        self.table_mut(task)
            .get_mut(fd)?
            .handle
            .get_mut()
    }

    fn alloc_fd(&mut self, handle : Box<dyn VfsIoHandle>) -> VfsResult<usize> {
        let task = task::current_task_id().ok_or(VfsError::NoTask)?;
        self.install_fd(task,
                        &SharedIoHandle::new(handle, false),
                        0,
                        false)
    }

    fn close_fd(&mut self, fd : usize) -> VfsResult<()> {
        let task = task::current_task_id().ok_or(VfsError::NoTask)?;
        self.take_fd_for_close(task, fd)?
            .close()
    }
}
