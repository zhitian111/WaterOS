//! 未接入真实终端的标准流，以及 null、zero、cpu_dma_latency。
//! 这些设备都没有可消费的队列，读租约只需验证提交长度。
use alloc::{boxed::Box, vec::Vec};
use api_v0::{
    VfsCopyProgress, VfsError, VfsIoHandle, VfsMetadata, VfsPreparedRead, VfsReadFinish,
    VfsReadLease, VfsResourceKind, VfsResult, VfsSeekWhence,
};

use super::{special_dev_meta, special_meta};
#[derive(Clone, Copy)]
enum GeneratedReadKind {
    Empty,
    Zero,
}

struct GeneratedPreparedRead {
    kind : GeneratedReadKind,
    max_len : usize,
}

impl VfsPreparedRead for GeneratedPreparedRead {
    fn acquire(self: Box<Self>) -> VfsResult<Box<dyn VfsReadLease>> {
        let mut data = Vec::new();
        if matches!(self.kind, GeneratedReadKind::Zero) {
            data.try_reserve_exact(self.max_len)
                .map_err(|_| VfsError::NoMemory)?;
            data.resize(self.max_len, 0);
        }
        Ok(Box::new(GeneratedReadLease { data }))
    }
}

struct GeneratedReadLease {
    data : Vec<u8>,
}

impl VfsReadLease for GeneratedReadLease {
    fn bytes(&self) -> &[u8] { self.data.as_slice() }

    fn finish(self: Box<Self>, progress : VfsCopyProgress) -> VfsResult<VfsReadFinish> {
        if progress.copied > self.data.len() {
            return Err(VfsError::Io);
        }
        if progress.copied == 0 && !progress.complete {
            Ok(VfsReadFinish::Fault)
        } else {
            Ok(VfsReadFinish::Bytes(progress.copied))
        }
    }
}

fn generated_read(kind : GeneratedReadKind, max_len : usize) -> Box<dyn VfsPreparedRead> {
    Box::new(GeneratedPreparedRead { kind, max_len })
}
/// 标准输入占位：bring-up 无真实输入源时 `read` 返回 EOF。
#[derive(Debug, Clone, Copy, Default)]
pub struct ConsoleInHandle;

impl VfsIoHandle for ConsoleInHandle {
    fn resource_kind(&self) -> VfsResourceKind { VfsResourceKind::Terminal }

    fn open_accmode(&self) -> u32 { 0 }

    fn prepare_read(&mut self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        Ok(generated_read(GeneratedReadKind::Empty, max_len))
    }

    fn read(&mut self, _buf : &mut [u8]) -> VfsResult<usize> { Ok(0) }

    fn seek(&mut self, _offset : i64, _whence : VfsSeekWhence) -> VfsResult<u64> {
        Err(VfsError::Unsupported)
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> { Ok(special_meta(0o20666, 1)) }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> { Ok(Box::new(*self)) }

    fn is_tty_char_device(&self) -> bool { true }
}

/// 标准输出/错误：写入走控制台驱动。
#[derive(Debug, Clone, Copy, Default)]
pub struct ConsoleOutHandle;

impl VfsIoHandle for ConsoleOutHandle {
    fn resource_kind(&self) -> VfsResourceKind { VfsResourceKind::Terminal }

    fn open_accmode(&self) -> u32 { 1 }

    fn write(&mut self, buf : &[u8]) -> VfsResult<usize> {
        console::write_raw_bytes(buf);
        Ok(buf.len())
    }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        const POLLOUT : i16 = 0x004;
        if events & POLLOUT != 0 {
            Ok(POLLOUT)
        } else {
            Ok(0)
        }
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> { Ok(special_meta(0o20666, 1)) }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> { Ok(Box::new(*self)) }

    fn is_tty_char_device(&self) -> bool { true }
}

/// `/dev/null`：读 EOF，写入丢弃。
#[derive(Debug, Clone, Copy)]
pub struct NullDeviceHandle {
    accmode : u32,
    inode : u64,
}

impl NullDeviceHandle {
    pub const fn new(accmode : u32, inode : u64) -> Self { Self { accmode, inode } }
}

impl Default for NullDeviceHandle {
    fn default() -> Self { Self::new(2, 0) }
}

impl VfsIoHandle for NullDeviceHandle {
    fn open_accmode(&self) -> u32 { self.accmode }

    fn prepare_read(&mut self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        Ok(generated_read(GeneratedReadKind::Empty, max_len))
    }

    fn read(&mut self, _buf : &mut [u8]) -> VfsResult<usize> { Ok(0) }

    fn write(&mut self, buf : &[u8]) -> VfsResult<usize> { Ok(buf.len()) }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        const POLLIN : i16 = 0x001;
        const POLLOUT : i16 = 0x004;
        Ok(events & (POLLIN | POLLOUT))
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> { Ok(special_dev_meta(0o20666, self.inode, 1, 3)) }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> { Ok(Box::new(*self)) }
}

/// `/dev/zero`：读出零字节，写入丢弃。
#[derive(Debug, Clone, Copy)]
pub struct ZeroDeviceHandle {
    accmode : u32,
    inode : u64,
}

impl ZeroDeviceHandle {
    pub const fn new(accmode : u32, inode : u64) -> Self { Self { accmode, inode } }
}

impl Default for ZeroDeviceHandle {
    fn default() -> Self { Self::new(2, 0) }
}

impl VfsIoHandle for ZeroDeviceHandle {
    fn open_accmode(&self) -> u32 { self.accmode }

    fn prepare_read(&mut self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        Ok(generated_read(GeneratedReadKind::Zero, max_len))
    }

    fn read(&mut self, buf : &mut [u8]) -> VfsResult<usize> {
        buf.fill(0);
        Ok(buf.len())
    }

    fn write(&mut self, buf : &[u8]) -> VfsResult<usize> { Ok(buf.len()) }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        const POLLIN : i16 = 0x001;
        const POLLOUT : i16 = 0x004;
        Ok(events & (POLLIN | POLLOUT))
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> { Ok(special_dev_meta(0o20666, self.inode, 1, 5)) }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> { Ok(Box::new(*self)) }
}

/// `/dev/cpu_dma_latency`：cyclictest 写入 latency 值；stub 吞掉写入即可。
#[derive(Debug, Clone, Copy)]
pub struct CpuDmaLatencyDeviceHandle {
    accmode : u32,
    inode : u64,
}

impl CpuDmaLatencyDeviceHandle {
    pub const fn new(accmode : u32, inode : u64) -> Self { Self { accmode, inode } }
}

impl Default for CpuDmaLatencyDeviceHandle {
    fn default() -> Self { Self::new(2, 0) }
}

impl VfsIoHandle for CpuDmaLatencyDeviceHandle {
    fn open_accmode(&self) -> u32 { self.accmode }

    fn prepare_read(&mut self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        Ok(generated_read(GeneratedReadKind::Empty, max_len))
    }

    fn read(&mut self, _buf : &mut [u8]) -> VfsResult<usize> { Ok(0) }

    fn write(&mut self, buf : &[u8]) -> VfsResult<usize> { Ok(buf.len()) }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        const POLLIN : i16 = 0x001;
        const POLLOUT : i16 = 0x004;
        Ok(events & (POLLIN | POLLOUT))
    }

    fn ioctl(&mut self, _request : usize, _arg : usize) -> VfsResult<isize> {
        Err(VfsError::Unsupported)
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> {
        Ok(special_dev_meta(0o20600, self.inode, 10, 233))
    }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> { Ok(Box::new(*self)) }
}
#[cfg(feature = "self_test")]
pub(super) fn read_lease_self_test() {
    let null_meta = NullDeviceHandle::default().metadata()
                                               .expect("stat /dev/null");
    assert_eq!((null_meta.device_major, null_meta.device_minor),
               (1, 3));
    let zero_meta = ZeroDeviceHandle::default().metadata()
                                               .expect("stat /dev/zero");
    assert_eq!((zero_meta.device_major, zero_meta.device_minor),
               (1, 5));
    let cpu_dma_latency_meta =
        CpuDmaLatencyDeviceHandle::default().metadata()
                                            .expect("stat /dev/cpu_dma_latency");
    assert_eq!((cpu_dma_latency_meta.device_major, cpu_dma_latency_meta.device_minor),
               (10, 233));

    let mut zero = ZeroDeviceHandle::default();
    let lease = zero.prepare_read(3)
                    .expect("prepare zero read")
                    .acquire()
                    .expect("acquire zero read");
    assert_eq!(lease.bytes(), &[0, 0, 0]);
    assert_eq!(lease.finish(VfsCopyProgress { copied : 1,
                                              complete : false }),
               Ok(VfsReadFinish::Bytes(1)));
}
