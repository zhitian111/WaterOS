//! 匿名管道与所有基于 IPC pipe 端点的公共适配。
//! 预读只在持 OFD 锁时捕获端点，等待、复制与完成均由锁外的租约负责。
use alloc::boxed::Box;
use api_v0::{
    VfsCopyProgress, VfsError, VfsIoHandle, VfsMetadata, VfsPollSnapshot, VfsPreparedRead,
    VfsReadFinish, VfsReadLease, VfsResourceKind, VfsResult,
};
use core::sync::atomic::{AtomicU64, Ordering};
use ipc::pipe::{
    PipeEndpoint, PipeEndpointOps, PipeError, PipeReadFinish as IpcPipeReadFinish,
    PipeReadLease as IpcPipeReadLease,
};

use super::special_meta;

mod fifo;
mod stream;

pub use fifo::{open_named_pipe, NamedPipeHandle};
pub use stream::{stream_pair_handle_pair, UnixStreamPairEnd};
static NEXT_PIPE_INODE : AtomicU64 = AtomicU64::new(1);
const O_NONBLOCK : u32 = 0o0004000;
const O_DIRECT : u32 = 0o00040000;
/// pipe 读端。
pub struct PipeReadHandle {
    endpoint : PipeEndpoint,
    /// 合成 inode 号，供 `flock` / `stat` 区分 pipe 实例。
    inode : u64,
}

/// pipe 写端。
pub struct PipeWriteHandle {
    endpoint : PipeEndpoint,
    inode : u64,
}
pub fn pipe_handle_pair(nonblocking : bool) -> (PipeReadHandle, PipeWriteHandle) {
    pipe_handle_pair_with_flags(nonblocking, false)
}

pub fn pipe_handle_pair_with_flags(nonblocking : bool,
                                   direct : bool)
                                   -> (PipeReadHandle, PipeWriteHandle) {
    let (read, write) = PipeEndpoint::pair_with_flags(nonblocking, direct);
    let inode = NEXT_PIPE_INODE.fetch_add(1, Ordering::Relaxed);
    (PipeReadHandle { endpoint : read,
                      inode },
     PipeWriteHandle { endpoint : write,
                       inode })
}

/// 读写端独立取样。匿名 pipe、FIFO 和交叉管道都复用同一事件规则。
fn pipe_snapshot(read : Option<&PipeEndpoint>,
                 write : Option<&PipeEndpoint>,
                 events : i16)
                 -> VfsResult<VfsPollSnapshot> {
    let mut snapshot = VfsPollSnapshot::default();
    if let Some(endpoint) = read {
        let (ready, epoch) = endpoint.poll_snapshot(events)
                                     .map_err(map_pipe_err)?;
        snapshot.revents |= ready;
        snapshot.read_epoch = epoch;
    }
    if let Some(endpoint) = write {
        let (ready, epoch) = endpoint.poll_snapshot(events)
                                     .map_err(map_pipe_err)?;
        snapshot.revents |= ready;
        snapshot.write_epoch = epoch;
    }
    Ok(snapshot)
}
impl VfsIoHandle for PipeReadHandle {
    fn resource_kind(&self) -> VfsResourceKind { VfsResourceKind::Pipe }

    fn open_accmode(&self) -> u32 { 0 }

    fn prepare_read(&mut self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        Ok(Box::new(PipePreparedRead { endpoint : self.endpoint
                                                      .clone(),
                                       max_len }))
    }

    fn read(&mut self, buf : &mut [u8]) -> VfsResult<usize> {
        self.endpoint
            .read(buf)
            .map_err(map_pipe_err)
    }

    fn poll_rescan_ticks(&self, _events : i16) -> Option<u64> { None }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        self.poll_snapshot(events)
            .map(|snapshot| snapshot.revents)
    }

    fn poll_snapshot(&mut self, events : i16) -> VfsResult<VfsPollSnapshot> {
        pipe_snapshot(Some(&self.endpoint), None, events)
    }

    fn poll_wait_for_ticks(&mut self,
                           events : i16,
                           timeout_ticks : u64,
                           still_waiting : &mut dyn FnMut() -> bool)
                           -> VfsResult<()> {
        const POLLIN : i16 = 0x001;
        if events & POLLIN == 0 {
            return Err(VfsError::Unsupported);
        }
        self.endpoint
            .poll_wait_for_ticks(events, timeout_ticks, still_waiting)
            .map_err(map_pipe_err)
    }

    fn close(&mut self) -> VfsResult<()> {
        self.endpoint
            .close();
        Ok(())
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> { Ok(special_meta(0o10600, self.inode)) }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> {
        Ok(Box::new(Self { endpoint:
                               self.endpoint
                                   .clone(),
                           inode : self.inode }))
    }

    fn open_status_flags(&self) -> u32 {
        let mut flags = 0;
        if self.endpoint
               .nonblocking()
        {
            flags |= O_NONBLOCK;
        }
        if self.endpoint
               .direct()
        {
            flags |= O_DIRECT;
        }
        flags
    }

    fn set_open_status_flags(&mut self, flags : u32) -> VfsResult<()> {
        self.endpoint
            .set_nonblocking(flags & O_NONBLOCK != 0);
        self.endpoint
            .set_direct(flags & O_DIRECT != 0);
        Ok(())
    }

    fn pipe_capacity(&self) -> Option<usize> {
        Some(self.endpoint
                 .pipe_capacity())
    }

    fn pipe_buffer_len(&self) -> Option<usize> {
        Some(self.endpoint
                 .pipe_len())
    }

    fn pipe_set_capacity(&mut self, capacity : usize) -> VfsResult<usize> {
        self.endpoint
            .set_pipe_capacity(capacity)
            .map_err(map_pipe_err)
    }
}

/// pipe 写端。
impl VfsIoHandle for PipeWriteHandle {
    fn resource_kind(&self) -> VfsResourceKind { VfsResourceKind::Pipe }

    fn open_accmode(&self) -> u32 { 1 }

    fn write(&mut self, buf : &[u8]) -> VfsResult<usize> {
        self.endpoint
            .write(buf)
            .map_err(map_pipe_err)
    }

    fn poll_rescan_ticks(&self, _events : i16) -> Option<u64> { None }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        self.poll_snapshot(events)
            .map(|snapshot| snapshot.revents)
    }

    fn poll_snapshot(&mut self, events : i16) -> VfsResult<VfsPollSnapshot> {
        pipe_snapshot(None, Some(&self.endpoint), events)
    }

    fn poll_wait_for_ticks(&mut self,
                           events : i16,
                           timeout_ticks : u64,
                           still_waiting : &mut dyn FnMut() -> bool)
                           -> VfsResult<()> {
        const POLLOUT : i16 = 0x004;
        if events & POLLOUT == 0 {
            return Err(VfsError::Unsupported);
        }
        self.endpoint
            .poll_wait_for_ticks(events, timeout_ticks, still_waiting)
            .map_err(map_pipe_err)
    }

    fn close(&mut self) -> VfsResult<()> {
        self.endpoint
            .close();
        Ok(())
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> { Ok(special_meta(0o10600, self.inode)) }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> {
        Ok(Box::new(Self { endpoint:
                               self.endpoint
                                   .clone(),
                           inode : self.inode }))
    }

    fn open_status_flags(&self) -> u32 {
        let mut flags = 0;
        if self.endpoint
               .nonblocking()
        {
            flags |= O_NONBLOCK;
        }
        if self.endpoint
               .direct()
        {
            flags |= O_DIRECT;
        }
        flags
    }

    fn set_open_status_flags(&mut self, flags : u32) -> VfsResult<()> {
        self.endpoint
            .set_nonblocking(flags & O_NONBLOCK != 0);
        self.endpoint
            .set_direct(flags & O_DIRECT != 0);
        Ok(())
    }

    fn pipe_capacity(&self) -> Option<usize> {
        Some(self.endpoint
                 .pipe_capacity())
    }

    fn pipe_buffer_len(&self) -> Option<usize> {
        Some(self.endpoint
                 .pipe_len())
    }

    fn pipe_set_capacity(&mut self, capacity : usize) -> VfsResult<usize> {
        self.endpoint
            .set_pipe_capacity(capacity)
            .map_err(map_pipe_err)
    }
}

struct PipePreparedRead {
    endpoint : PipeEndpoint,
    max_len : usize,
}

impl VfsPreparedRead for PipePreparedRead {
    fn acquire(self: Box<Self>) -> VfsResult<Box<dyn VfsReadLease>> {
        let lease = self.endpoint
                        .acquire_read_lease(self.max_len)
                        .map_err(map_pipe_err)?;
        Ok(Box::new(PipeVfsReadLease { lease }))
    }
}

struct PipeVfsReadLease {
    lease : Box<dyn IpcPipeReadLease>,
}

impl VfsReadLease for PipeVfsReadLease {
    fn bytes(&self) -> &[u8] { self.lease.bytes() }

    fn finish(self: Box<Self>, progress : VfsCopyProgress) -> VfsResult<VfsReadFinish> {
        let Self { lease } = *self;
        match lease.finish(progress.copied, progress.complete)
                   .map_err(map_pipe_err)?
        {
            IpcPipeReadFinish::Bytes(copied) => Ok(VfsReadFinish::Bytes(copied)),
            IpcPipeReadFinish::Fault => Ok(VfsReadFinish::Fault),
        }
    }
}
fn map_pipe_err(err : PipeError) -> VfsError {
    match err {
        PipeError::WouldBlock => VfsError::WouldBlock,
        PipeError::Interrupted => VfsError::Interrupted,
        PipeError::BrokenPipe => VfsError::BrokenPipe,
        PipeError::Closed => VfsError::BadFd,
        PipeError::InvalidCapacity => VfsError::Unsupported,
        PipeError::NoMemory => VfsError::NoMemory,
    }
}

#[cfg(feature = "self_test")]
pub(super) fn self_test() {
    const POLLIN : i16 = 0x001;
    let (mut read, mut write) = pipe_handle_pair(false);
    assert_eq!(read.poll_revents(POLLIN), Ok(0));
    assert_eq!(write.write(b"x"), Ok(1));
    assert_eq!(read.poll_revents(POLLIN), Ok(POLLIN));
    stream::self_test();
}
