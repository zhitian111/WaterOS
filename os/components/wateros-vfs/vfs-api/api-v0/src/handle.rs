//! 打开态文件句柄（fd 会话的上游抽象；完整实现见后续工作包）。

extern crate alloc;

use alloc::{boxed::Box, string::String, sync::Arc};
use core::any::Any;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

use crate::error::{VfsError, VfsResult};
use crate::meta::VfsMetadata;

/// 已打开普通文件的稳定身份与内容代数。
///
/// 后端在内容变化操作后推进共享版本令牌。消费者可将 [`Self::version`] 放入缓存键；
/// 令牌的 `Arc` 会在缓存消费者仍存在时保证关闭/重新打开之间的代数稳定。
#[derive(Clone)]
pub struct VfsFileContentIdentity {
    /// 挂载实例代数，卸载后不可复用。
    mount_generation : u64,
    /// 挂载实例标识。
    mount_id : u64,
    /// 后端节点标识。
    node_id : u64,
    /// 共享内容版本；写入后原子递增。
    version : Arc<AtomicU64>,
}

impl VfsFileContentIdentity {
    pub fn new(mount_generation : u64,
               mount_id : u64,
               node_id : u64,
               version : Arc<AtomicU64>)
               -> Self {
        Self { mount_generation,
               mount_id,
               node_id,
               version }
    }

    pub const fn mount_generation(&self) -> u64 { self.mount_generation }

    pub const fn mount_id(&self) -> u64 { self.mount_id }

    pub const fn node_id(&self) -> u64 { self.node_id }

    pub fn version(&self) -> u64 { self.version.load(Ordering::Acquire) }

    pub fn mark_changed(&self) -> u64 {
        // AcqRel 让缓存消费者看到写入前后的顺序，并以 wrapping 处理极端回绕。
        self.version.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    pub fn version_token(&self) -> Arc<AtomicU64> { self.version.clone() }
}

/// framebuffer 的 VFS 中立视图，避免 syscall 层依赖具体 VirtIO 驱动。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsFramebufferInfo {
    /// 像素宽度。
    pub width : u32,
    /// 像素高度。
    pub height : u32,
    /// 行跨度（字节）。
    pub stride : usize,
    /// 有效像素数据长度（字节）。
    pub byte_len : usize,
    /// DMA 物理起始地址。
    pub phys_base : usize,
    /// 映射长度（字节，可能含页尾填充）。
    pub mapped_len : usize,
}

/// framebuffer 中一次需要提交到显示设备的矩形区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsFramebufferRegion {
    pub x : u32,
    pub y : u32,
    pub width : u32,
    pub height : u32,
}

impl VfsFramebufferRegion {
    /// 判断非空矩形是否完全位于给定 framebuffer 内，并拒绝坐标加法溢出。
    pub fn fits(self, info : VfsFramebufferInfo) -> bool {
        self.width != 0 && self.height != 0 &&
        self.x.checked_add(self.width).is_some_and(|end| end <= info.width) &&
        self.y.checked_add(self.height).is_some_and(|end| end <= info.height)
    }
}

#[cfg(test)]
mod framebuffer_region_tests {
    use super::{VfsFramebufferInfo, VfsFramebufferRegion};

    const INFO : VfsFramebufferInfo = VfsFramebufferInfo { width : 1280,
                                                            height : 800,
                                                            stride : 5120,
                                                            byte_len : 4_096_000,
                                                            phys_base : 0,
                                                            mapped_len : 4_096_000 };

    #[test]
    fn accepts_bounded_region_and_rejects_invalid_regions() {
        assert!(VfsFramebufferRegion { x : 10, y : 20, width : 640, height : 400 }.fits(INFO));
        assert!(!VfsFramebufferRegion { x : 0, y : 0, width : 0, height : 1 }.fits(INFO));
        assert!(!VfsFramebufferRegion { x : 1200, y : 0, width : 100, height : 1 }.fits(INFO));
        assert!(!VfsFramebufferRegion { x : u32::MAX, y : 0, width : 2, height : 1 }.fits(INFO));
    }
}

/// evdev 节点的稳定能力摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VfsInputDeviceInfo {
    pub name : String,
    pub keyboard : bool,
    pub pointer : bool,
    pub absolute_x : Option<(i32, i32)>,
    pub absolute_y : Option<(i32, i32)>,
}

/// VFS 对终端端点的中立描述，避免 VFS API 依赖具体 TTY 实现 crate。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsTerminalInfo {
    pub id: u64,
    pub endpoint: VfsTerminalEndpoint,
    /// UNIX98 PTY 编号；console 没有对应的 `/dev/pts/N`。
    pub pty_number: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsTerminalEndpoint {
    Console,
    PtyMaster,
    PtySlave,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsSpecialDeviceInfo {
    Framebuffer(VfsFramebufferInfo),
    InputEvent(VfsInputDeviceInfo),
    Terminal(VfsTerminalInfo),
}

/// Linux namespace magic-link 句柄的类型。
///
/// VFS 只描述对象类型；`NS_GET_*` ioctl 的 Linux ABI 编号及返回方式由
/// syscall 层翻译。当前 WaterOS 只有一组初始 namespace，但保留该枚举可
/// 避免用户工具依赖伪造的普通文件名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsNamespaceKind {
    Cgroup,
    Ipc,
    Mount,
    Network,
    Pid,
    Time,
    User,
    Uts,
}

/// VFS 层的设备内存生命周期令牌。
pub trait VfsDeviceMappingLease: Send + Sync {}
impl<T : Send + Sync + ?Sized> VfsDeviceMappingLease for T {}

#[derive(Clone)]
pub struct VfsDeviceMapping {
    pub phys_start : usize,
    pub len : usize,
    pub lease : Arc<dyn VfsDeviceMappingLease>,
}

/// 一个 Linux 打开文件描述的共享偏移和状态标志。
///
/// 每次成功 `open` 创建新状态。描述符别名共享同一 OFD，临时 I/O 副本通过 `Arc` 共享状态。
/// `FD_CLOEXEC` 等描述符标志不属于此处。持有 OFD 自旋锁时不得执行慢速后端 I/O，
/// 因此标量字段使用原子操作；RIO-04 使用 `next_reservation_generation`
/// 为预备读保留排序。
pub struct VfsOpenDescriptionState {
    offset : AtomicU64,
    status_flags : AtomicU32,
    reservation_generation : AtomicU64,
    read_reservation : Mutex<Option<VfsReadReservation>>,
}

impl VfsOpenDescriptionState {
    pub const fn new(offset : u64, status_flags : u32) -> Self {
        Self { offset : AtomicU64::new(offset),
               status_flags : AtomicU32::new(status_flags),
               reservation_generation : AtomicU64::new(1),
               read_reservation : Mutex::new(None) }
    }

    #[inline]
    pub fn offset(&self) -> u64 { self.offset.load(Ordering::Acquire) }

    #[inline]
    pub fn set_offset(&self, offset : u64) { self.offset.store(offset, Ordering::Release); }

    /// 将已完成的顺序 I/O 长度原子地累加到共享偏移。
    pub fn advance_offset(&self, amount : u64) -> VfsResult<u64> {
        self.offset
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |offset| {
                offset.checked_add(amount)
            })
            .map(|old| old + amount)
            .map_err(|_| VfsError::Io)
    }

    /// 原子地应用 `SEEK_CUR` 风格的有符号位移。
    pub fn add_signed_offset(&self, displacement : i64) -> VfsResult<u64> {
        self.offset
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |offset| {
                if displacement < 0 {
                    offset.checked_sub(displacement.unsigned_abs())
                } else {
                    offset.checked_add(displacement as u64)
                }
            })
            .map(|old| {
                if displacement < 0 {
                    old - displacement.unsigned_abs()
                } else {
                    old + displacement as u64
                }
            })
            .map_err(|_| VfsError::InvalidPath)
    }

    #[inline]
    pub fn status_flags(&self) -> u32 { self.status_flags.load(Ordering::Acquire) }

    #[inline]
    pub fn set_status_flags(&self, flags : u32) {
        self.status_flags.store(flags, Ordering::Release);
    }

    /// 为后续预备读分配单调递增的 ID。
    #[inline]
    pub fn next_reservation_generation(&self) -> u64 {
        self.reservation_generation.fetch_add(1, Ordering::AcqRel)
    }

    /// 为预备读保留当前顺序偏移。
    pub fn begin_read(&self) -> VfsResult<VfsReadReservation> {
        let mut active = self.read_reservation.lock();
        if active.is_some() {
            return Err(VfsError::Busy);
        }
        let reservation =
            VfsReadReservation { id : self.next_reservation_generation(),
                                 offset : self.offset() };
        *active = Some(reservation);
        Ok(reservation)
    }

    /// 在保留同一活动保留的同时修改捕获位置。
    pub fn retarget_read(&self,
                         reservation : VfsReadReservation,
                         offset : u64)
                         -> VfsResult<VfsReadReservation> {
        let mut active = self.read_reservation.lock();
        if active.as_ref().map(|entry| entry.id) != Some(reservation.id) {
            return Err(VfsError::Io);
        }
        let updated = VfsReadReservation { id : reservation.id,
                                           offset };
        *active = Some(updated);
        Ok(updated)
    }

    /// 只提交已到达用户空间的字节，然后释放保留。
    pub fn finish_read(&self,
                       reservation : VfsReadReservation,
                       copied : usize,
                       staged : usize)
                       -> VfsResult<u64> {
        let mut active = self.read_reservation.lock();
        if active.as_ref().map(|entry| entry.id) != Some(reservation.id) {
            return Err(VfsError::Io);
        }
        let new_offset = if copied <= staged {
            reservation.offset.checked_add(copied as u64)
        } else {
            None
        };
        *active = None;
        let new_offset = new_offset.ok_or(VfsError::Io)?;
        self.offset.store(new_offset, Ordering::Release);
        Ok(new_offset)
    }

    /// 在显式指定的偏移完成保留的顺序操作。
    pub fn finish_read_at(&self,
                          reservation : VfsReadReservation,
                          new_offset : u64)
                          -> VfsResult<u64> {
        let mut active = self.read_reservation.lock();
        if active.as_ref().map(|entry| entry.id) != Some(reservation.id) {
            return Err(VfsError::Io);
        }
        *active = None;
        self.offset.store(new_offset, Ordering::Release);
        Ok(new_offset)
    }

    /// 取消预备读，不改变共享偏移。
    pub fn cancel_read(&self, reservation : VfsReadReservation) -> VfsResult<()> {
        let mut active = self.read_reservation.lock();
        if active.as_ref().map(|entry| entry.id) != Some(reservation.id) {
            return Err(VfsError::Io);
        }
        *active = None;
        Ok(())
    }

    #[inline]
    pub fn read_reservation_active(&self) -> bool { self.read_reservation.lock().is_some() }

    pub fn set_offset_if_idle(&self, offset : u64) -> VfsResult<u64> {
        let active = self.read_reservation.lock();
        if active.is_some() {
            return Err(VfsError::Busy);
        }
        self.offset.store(offset, Ordering::Release);
        Ok(offset)
    }

    pub fn add_signed_offset_if_idle(&self, displacement : i64) -> VfsResult<u64> {
        let active = self.read_reservation.lock();
        if active.is_some() {
            return Err(VfsError::Busy);
        }
        self.add_signed_offset(displacement)
    }

    pub fn clamp_offset_if_idle(&self, maximum : u64) -> VfsResult<u64> {
        let active = self.read_reservation.lock();
        if active.is_some() {
            return Err(VfsError::Busy);
        }
        let offset = self.offset().min(maximum);
        self.offset.store(offset, Ordering::Release);
        Ok(offset)
    }
}

/// 一个活动顺序读的身份和捕获偏移。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsReadReservation {
    id : u64,
    offset : u64,
}

impl VfsReadReservation {
    #[inline]
    pub const fn offset(self) -> u64 { self.offset }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsCopyProgress {
    pub copied : usize,
    pub complete : bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsReadFinish {
    Bytes(usize),
    Fault,
}

/// 稳定的暂存数据；源位置仅在 `finish` 时提交。
pub trait VfsReadLease: Send {
    fn bytes(&self) -> &[u8];

    fn finish(self : Box<Self>, progress : VfsCopyProgress) -> VfsResult<VfsReadFinish>;
}

/// 在短暂持有 fd 槽锁期间产生的自有读操作。
pub trait VfsPreparedRead: Send {
    fn acquire(self : Box<Self>) -> VfsResult<Box<dyn VfsReadLease>>;
}

/// `open` 标志位（占位；与 ABI `O_*` 对齐将随 syscall 工作包演进）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VfsOpenFlags(pub u32);

impl VfsOpenFlags {
    /// 语义层读（与 Linux `O_RDONLY` 对应，Linux 值为 0）。
    pub const READ: u32 = 1;
    /// 语义层写（对应 `O_WRONLY` / `O_RDWR` 的写侧）。
    pub const WRITE: u32 = 2;
    /// 不存在则创建（`O_CREAT`）。
    pub const CREATE: u32 = 4;
    /// 打开时截断（`O_TRUNC`）。
    pub const TRUNC: u32 = 8;
    /// 追加写（`O_APPEND`）。
    pub const APPEND: u32 = 16;
    /// 仅打开目录（`O_DIRECTORY`）。
    pub const DIRECTORY: u32 = 32;
    /// 打开本身以及后续 I/O 均不得阻塞（`O_NONBLOCK`）。
    pub const NONBLOCK: u32 = 64;

    /// 只读打开标志组合。
    pub const fn read() -> Self {
        Self(Self::READ)
    }

    /// 是否包含指定标志位。
    pub fn contains(&self, flag: u32) -> bool {
        self.0 & flag != 0
    }
}

/// 一次就绪采样。支持事件通知的对象在自身状态锁内取得就绪位及对应方向序号。
/// 缺少序号的实现保留默认值 0，观察者只能比较两次采样的就绪位。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VfsPollSnapshot {
    /// 就绪位图，包含不要求显式订阅的错误及挂断位。
    pub revents: i16,
    /// 新可读通知的序号。允许回绕，消费者只能比较是否发生变化。
    pub read_epoch: u64,
    /// 新可写通知的序号，与读方向独立。
    pub write_epoch: u64,
}

impl VfsPollSnapshot {
    /// 是否出现新就绪位或当前就绪方向的新通知。只比较同一监听项、同一事件掩码的快照。
    /// 这能区分持续就绪与两次扫描之间曾经消失又恢复的就绪状态。
    /// 读写就绪位值由调用方传入，VFS 不假定具体 ABI。
    pub fn has_new_events(self, previous: Self, readable: i16, writable: i16) -> bool {
        self.revents & !previous.revents != 0
            || (self.revents & readable != 0 && self.read_epoch != previous.read_epoch)
            || (self.revents & writable != 0 && self.write_epoch != previous.write_epoch)
    }
}

#[cfg(test)]
mod poll_snapshot_tests {
    use super::VfsPollSnapshot;

    #[test]
    fn direction_and_readiness_gate_new_notifications() {
        let read = VfsPollSnapshot { revents: 1, read_epoch: u64::MAX, write_epoch: 8 };
        assert!(read.has_new_events(VfsPollSnapshot::default(), 1, 4));
        assert!(!read.has_new_events(read, 1, 4));
        assert!(!VfsPollSnapshot { write_epoch: 9, ..read }.has_new_events(read, 1, 4));
        assert!(VfsPollSnapshot { read_epoch: 0, ..read }.has_new_events(read, 1, 4));
        assert!(!VfsPollSnapshot::default().has_new_events(read, 1, 4));
        let both = VfsPollSnapshot { revents: 5, ..read };
        assert!(both.has_new_events(read, 1, 4));
        assert!(VfsPollSnapshot { write_epoch: 9, ..both }.has_new_events(both, 1, 4));
        assert!(VfsPollSnapshot { revents: 0x11, ..read }.has_new_events(read, 1, 4));
    }
}

/// 为 fd 句柄提供对象安全的类型识别，供 syscall 层从统一 VFS fd 表中
/// 识别 socket、epoll 等特殊句柄。
pub trait VfsHandleAny {
    fn as_any(&self) -> &dyn Any;
}

impl<T: Any> VfsHandleAny for T {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// FD 安装时缓存的稳定资源分类；不暴露具体实现类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VfsResourceKind {
    Regular,
    Directory,
    Pipe,
    Socket,
    Terminal,
    Unix,
    Epoll,
    Other,
}

/// 流式读写的已打开对象（pipe、控制台、文件会话等）。
pub trait VfsIoHandle: Send + VfsHandleAny {
    /// 返回打开对象的稳定资源分类。FD slot 在安装时缓存该值。
    fn resource_kind(&self) -> VfsResourceKind {
        if self.is_tty_char_device() {
            VfsResourceKind::Terminal
        } else if self.pipe_capacity().is_some() {
            VfsResourceKind::Pipe
        } else if self.directory_path().is_some() {
            VfsResourceKind::Directory
        } else {
            VfsResourceKind::Other
        }
    }

    /// 捕获顺序读所需的自有状态，不等待也不执行 I/O。
    fn prepare_read(&mut self, _max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        Err(VfsError::Unsupported)
    }

    fn read(&mut self, buf: &mut [u8]) -> VfsResult<usize> {
        let _ = buf;
        Err(VfsError::Unsupported)
    }

    fn write(&mut self, buf: &[u8]) -> VfsResult<usize> {
        let _ = buf;
        Err(VfsError::Unsupported)
    }

    fn close(&mut self) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> {
        Err(VfsError::Unsupported)
    }

    /// 为 ELF 只读物理页缓存等按内容寻址的消费者提供稳定文件身份。
    /// 非普通文件或身份不稳定的句柄返回 `None`。
    fn file_content_identity(&self) -> Option<VfsFileContentIdentity> { None }

    fn seek(&mut self, _offset: i64, _whence: VfsSeekWhence) -> VfsResult<u64> {
        Err(VfsError::Unsupported)
    }

    /// 在绝对文件偏移处读（`pread` 族）；默认不支持（pipe/socket 等）。
    /// 不得修改顺序 `read` 使用的当前偏移。
    fn read_at(&mut self, _offset: u64, _buf: &mut [u8]) -> VfsResult<usize> {
        Err(VfsError::Unsupported)
    }

    /// 在绝对文件偏移处写（`pwrite` 族）；默认不支持。
    fn write_at(&mut self, _offset: u64, _buf: &[u8]) -> VfsResult<usize> {
        Err(VfsError::Unsupported)
    }

    /// 将脏文件数据写回文件系统缓存，但不强制整个后端文件系统落到稳定存储。
    ///
    /// `munmap(2)`/address-space teardown need this weaker operation: Linux
    /// 保证共享映射在 unmap 后保持一致，但 unmap 不隐式执行 `fsync(2)`。
    /// 没有独立页缓存的句柄可以使用其常规刷新实现。
    fn writeback(&mut self) -> VfsResult<()> { self.flush() }

    fn flush(&mut self) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    fn truncate(&mut self, _len: u64) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    /// 若本句柄表示已打开目录，返回其绝对路径（供 `openat(dirfd, …)` 解析相对路径）。
    fn directory_path(&self) -> Option<&str> {
        None
    }

    /// 若本句柄对应路径型文件/目录，返回其绝对路径（供 `f*xattr` 等使用）。
    fn backing_path(&self) -> Option<&str> {
        None
    }

    /// 若本句柄是已通过 `linkat(AT_EMPTY_PATH)` 发布目录项的 tmpfile，返回其真实路径。
    /// 供 `/proc/self/fd/N` readlink 返回绝对路径；systemd 等依赖该链接做目录 fsync。
    fn linked_tmpfile_path(&self) -> Option<String> { None }

    /// 按打开的稳定 inode 为 `linkat(AT_EMPTY_PATH)` 创建新目录项。
    /// 以 `O_TMPFILE | O_EXCL` 创建的匿名文件不得发布。
    fn link_at_empty_path(&self, new_path: &str) -> VfsResult<()> {
        let _ = new_path;
        Err(VfsError::Unsupported)
    }

    /// `flock(2)` 的打开文件描述 owner；`dup`/`fork` 复制时应保持不变。
    fn flock_owner_id(&self) -> Option<u64> {
        None
    }

    /// 将目录项写入 `buf`（`getdents64` 布局）；非目录句柄默认 [`VfsError::Unsupported`]。
    fn fill_getdents64(&mut self, buf: &mut [u8]) -> VfsResult<usize> {
        let _ = buf;
        Err(VfsError::Unsupported)
    }

    /// 获取可独立加锁的临时 I/O 句柄，供阻塞操作、映射等使用。
    /// 副本应保留底层资源及需要共享的偏移和状态。dup 和 fork 直接共享原 OFD。
    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> {
        Err(VfsError::Unsupported)
    }

    fn ioctl(&mut self, _request: usize, _arg: usize) -> VfsResult<isize> {
        Err(VfsError::Unsupported)
    }

    /// 查询 framebuffer/evdev 等需由 syscall 层翻译 Linux ABI 的设备。
    fn special_device_info(&self) -> Option<VfsSpecialDeviceInfo> { None }

    /// 若句柄来自 `/proc/<pid>/ns/*`，返回其 namespace 类型。
    fn namespace_kind(&self) -> Option<VfsNamespaceKind> { None }

    /// 查询可 mmap 的设备物理内存。
    fn device_mapping(&self) -> VfsResult<VfsDeviceMapping> { Err(VfsError::Unsupported) }

    /// 将 framebuffer 变更提交给宿主显示设备。
    fn flush_device(&mut self) -> VfsResult<()> { Err(VfsError::Unsupported) }

    /// 只提交 framebuffer 中指定的非空矩形区域。
    fn flush_device_region(&mut self,
                           _region : VfsFramebufferRegion)
                           -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    /// 是否为软件 RTC 字符设备（syscall 层对 rtc fd 分发专用 ioctl）。
    fn is_rtc_device(&self) -> bool {
        false
    }

    /// 是否为 TTY 类字符设备（UART/console 等；syscall 层分发 TTY ioctl）。
    fn is_tty_char_device(&self) -> bool {
        false
    }

    /// `poll`/`ppoll` 就绪位查询；默认不支持（`POLLNVAL` 由 syscall 层处理）。
    fn poll_revents(&mut self, events: i16) -> VfsResult<i16> {
        let _ = events;
        Err(VfsError::Unsupported)
    }

    /// 监视该对象时，在没有变化通知的情况下，多少个调度 tick 后必须重扫。
    /// None 仅适用于状态变化会主动通知 I/O 观察者的对象；旧后端默认保守复查。
    /// 在 OFD 锁内调用，只能读取已有状态，不能阻塞或进入调度器。
    fn poll_rescan_ticks(&self, _events: i16) -> Option<u64> {
        Some(1)
    }

    /// 非阻塞读取事件状态，不消费事件。默认沿用现有 poll 就绪位。
    fn poll_snapshot(&mut self, events: i16) -> VfsResult<VfsPollSnapshot> {
        self.poll_revents(events).map(|revents| VfsPollSnapshot {
            revents,
            ..VfsPollSnapshot::default()
        })
    }

    /// Linux `fcntl(F_GETFL)` 状态位（不含 `O_ACCMODE`）；默认无 `O_NONBLOCK`。
    fn open_status_flags(&self) -> u32 {
        0
    }

    /// 在不执行 I/O 的情况下验证句柄是否允许 `read(2)`。
    fn validate_read_access(&self) -> VfsResult<()> {
        const O_ACCMODE: u32 = 3;
        const O_WRONLY: u32 = 1;
        if self.open_accmode() & O_ACCMODE == O_WRONLY {
            Err(VfsError::BadFd)
        } else {
            Ok(())
        }
    }

    /// Linux `fcntl(F_GETFL)` 访问模式（`O_ACCMODE`：0/1/2）。
    ///
    /// 访问模式没有安全的默认值；每类句柄必须明确声明。
    fn open_accmode(&self) -> u32;

    /// Linux `fcntl(F_SETFL)`；默认忽略（pipe/socket 等由具体实现覆盖）。
    fn set_open_status_flags(&mut self, flags: u32) -> VfsResult<()> {
        let _ = flags;
        Ok(())
    }

    /// 在句柄对应 waitqueue 上阻塞；`still_waiting` 为假时返回（多 fd poll 重扫）。
    fn poll_wait_for_ticks(
        &mut self,
        events: i16,
        timeout_ticks: u64,
        still_waiting: &mut dyn FnMut() -> bool,
    ) -> VfsResult<()> {
        let _ = (events, timeout_ticks, still_waiting);
        Err(VfsError::Unsupported)
    }

    /// pipe fd：`F_GETPIPE_SZ` 返回容量；非 pipe 返回 `None`。
    fn pipe_capacity(&self) -> Option<usize> {
        None
    }

    /// pipe fd：返回当前已缓冲字节数；非 pipe 返回 `None`。
    fn pipe_buffer_len(&self) -> Option<usize> {
        None
    }

    /// pipe fd：`F_SETPIPE_SZ` 调整容量；非 pipe 返回 [`VfsError::Unsupported`]。
    fn pipe_set_capacity(&mut self, _capacity: usize) -> VfsResult<usize> {
        Err(VfsError::Unsupported)
    }
}

/// 已打开文件的偏移读写（由 [`VfsOpenOps`] 创建）；`read_at`/`write_at` 见 [`VfsIoHandle`]。
pub trait VfsFileHandle: VfsIoHandle {
    fn seek(&mut self, offset: i64, whence: VfsSeekWhence) -> VfsResult<u64> {
        let _ = (offset, whence);
        Err(VfsError::Unsupported)
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> {
        Err(VfsError::Unsupported)
    }
}

/// `lseek` / `seek` 基准：绝对偏移、相对当前、相对 EOF。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfsSeekWhence {
    /// `SEEK_SET`：相对文件开头。
    Set,
    /// `SEEK_CUR`：相对当前偏移。
    Cur,
    /// `SEEK_END`：相对文件末尾。
    End,
}

/// 路径级打开为句柄。
pub trait VfsOpenOps {
    /// 按绝对路径与标志打开；返回的对象经 fd 会话分配编号后供 syscall 使用。
    fn open(&self, path: &str, flags: VfsOpenFlags) -> VfsResult<Box<dyn VfsIoHandle>> {
        let _ = (path, flags);
        Err(VfsError::Unsupported)
    }
}
