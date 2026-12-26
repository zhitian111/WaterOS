//! 一个打开文件描述只有一个具体句柄。描述符别名和正在执行的 I/O 都持有强引用。
//! 等待集合只持有弱引用，既不延长文件寿命，也不会在 fd 复用时指向新对象。

use alloc::boxed::Box;
use alloc::sync::{Arc, Weak};

use api_v0::{VfsError, VfsIoHandle, VfsPreparedRead, VfsResourceKind, VfsResult};
use spin::Mutex;

use crate::file_lock::{inode_key_from_metadata, release_flock_owner};

struct OpenFileDescription {
    handle : Mutex<Box<dyn VfsIoHandle>>,
    closed : bool,
    terminal_id : Option<tty::TerminalId>,
    resource_kind : VfsResourceKind,
    path_only : bool,
}

impl OpenFileDescription {
    // 只有最后一个强引用可以到达这里，无需持有 registry 或 OFD 锁。
    fn close_once(&mut self) -> VfsResult<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let handle = self.handle
                         .get_mut();
        if let Some(owner) = handle.flock_owner_id() {
            if let Ok(meta) = handle.metadata() {
                if let Some(key) = inode_key_from_metadata(&meta) {
                    release_flock_owner(&key, owner);
                }
            }
        }
        handle.close()
    }
}

impl Drop for OpenFileDescription {
    fn drop(&mut self) {
        // 无同步 close 调用者时只能析构资源。
        let _ = self.close_once();
    }
}

/// 共享打开文件描述。克隆只增加引用计数，适用于 dup、fork 和短期 I/O 租约。
#[derive(Clone)]
pub struct SharedIoHandle(Arc<OpenFileDescription>);

/// 仅用于观察已打开对象的身份与寿命。
#[derive(Clone)]
pub struct WeakIoHandle(Weak<OpenFileDescription>);

impl WeakIoHandle {
    /// 不获取强引用，因此在等待集合锁内检查时不会触发最后一份租约的清理。
    pub fn is_expired(&self) -> bool {
        self.0
            .strong_count() ==
        0
    }

    /// 对象尚有强引用时才取得新租约。
    pub fn upgrade(&self) -> Option<SharedIoHandle> {
        self.0
            .upgrade()
            .map(SharedIoHandle)
    }

    /// 仅供内核内部比较。弱引用存在期间分配地址不会被重用，不可解引用或暴露给用户。
    pub fn identity(&self) -> usize { self.0.as_ptr() as usize }
}

impl SharedIoHandle {
    /// 安装前缓存不变属性。此处只查询具体句柄，不复制句柄或执行 I/O。
    pub fn new(handle : Box<dyn VfsIoHandle>, path_only : bool) -> Self {
        let terminal_id = crate::pty_endpoint_for_handle(handle.as_ref()).map(|ep| ep.id());
        let resource_kind = handle.resource_kind();
        Self(Arc::new(OpenFileDescription { handle : Mutex::new(handle),
                                            closed : false,
                                            terminal_id,
                                            resource_kind,
                                            path_only }))
    }

    pub fn downgrade(&self) -> WeakIoHandle { WeakIoHandle(Arc::downgrade(&self.0)) }

    pub fn terminal_id(&self) -> Option<tty::TerminalId> { self.0.terminal_id }

    pub fn resource_kind(&self) -> VfsResourceKind { self.0.resource_kind }

    pub fn is_path_only(&self) -> bool { self.0.path_only }

    pub(crate) fn get_mut(&mut self) -> VfsResult<&mut (dyn VfsIoHandle + '_)> {
        let inner = Arc::get_mut(&mut self.0).ok_or(VfsError::Busy)?;
        Ok(inner.handle
                .get_mut()
                .as_mut())
    }

    /// 回调仅可短暂访问句柄，不得在其中等待设备、调度或访问用户内存。
    pub fn with_io<R>(&self,
                      f : impl FnOnce(&mut (dyn VfsIoHandle + '_)) -> VfsResult<R>)
                      -> VfsResult<R> {
        f(self.0
              .handle
              .lock()
              .as_mut())
    }

    /// 从当前状态取得临时 I/O 句柄，释放 OFD 锁后执行可能阻塞的操作。
    /// 具体句柄不支持临时副本时将错误返回给调用方，描述符本身保持有效。
    pub fn with_io_detached<R>(&self,
                               f : impl FnOnce(&mut (dyn VfsIoHandle + '_)) -> VfsResult<R>)
                               -> VfsResult<R> {
        let mut io = self.with_io(|io| io.duplicate())?;
        let result = f(io.as_mut());
        // 临时句柄也可能占有端点引用；其清理不能覆盖已经完成的 I/O 结果。
        let _ = io.close();
        result
    }

    /// 只在捕获读取状态时持有 OFD 锁，调用方在锁外等待和访问用户内存。
    pub fn prepare_read(&self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        self.with_io(|io| io.prepare_read(max_len))
    }

    /// 摘除槽位后在注册表锁外调用。若有其它描述符或租约，延迟至最后一次释放。
    pub fn close(self) -> VfsResult<()> {
        // 槽位已经在注册表锁外摘除。即使别名仍持有 OFD，poll 也须重新解析原 fd。
        let result = Arc::into_inner(self.0).map_or(Ok(()), |mut inner| inner.close_once());
        waitqueue::IO_CHANGES.notify();
        result
    }
}
