//! 全双工 Unix 流式 socketpair 的两端使用两条交叉管道。
//! shutdown 作用于共享方向，临时 I/O 句柄的关闭只放弃自己的引用。
use super::{map_pipe_err, pipe_snapshot, special_meta, PipePreparedRead, O_NONBLOCK};
use alloc::boxed::Box;
use api_v0::{
    VfsError, VfsIoHandle, VfsMetadata, VfsPollSnapshot, VfsPreparedRead, VfsResourceKind,
    VfsResult,
};
use core::sync::atomic::{AtomicU64, Ordering};
use ipc::pipe::{PipeEndpoint, PipeEndpointOps};
static NEXT_STREAM_PAIR_INODE : AtomicU64 = AtomicU64::new(1);
/// Unix domain stream socket pair 的一端：读/写分别连到交叉 pipe。
#[derive(Clone)]
pub struct UnixStreamPairEnd {
    read_end : PipeEndpoint,
    write_end : PipeEndpoint,
    inode : u64,
}

pub fn stream_pair_handle_pair(nonblocking : bool) -> (UnixStreamPairEnd, UnixStreamPairEnd) {
    let (read_ab, write_ab) = PipeEndpoint::pair(nonblocking);
    let (read_ba, write_ba) = PipeEndpoint::pair(nonblocking);
    let inode = NEXT_STREAM_PAIR_INODE.fetch_add(1, Ordering::Relaxed);
    (UnixStreamPairEnd { read_end : read_ba,
                         write_end : write_ab,
                         inode },
     UnixStreamPairEnd { read_end : read_ab,
                         write_end : write_ba,
                         inode })
}

impl VfsIoHandle for UnixStreamPairEnd {
    fn resource_kind(&self) -> VfsResourceKind { VfsResourceKind::Unix }

    fn prepare_read(&mut self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        Ok(Box::new(PipePreparedRead { endpoint : self.read_end
                                                      .clone(),
                                       max_len }))
    }

    fn read(&mut self, buf : &mut [u8]) -> VfsResult<usize> {
        self.read_end
            .read(buf)
            .map_err(map_pipe_err)
    }

    fn write(&mut self, buf : &[u8]) -> VfsResult<usize> {
        self.write_end
            .write(buf)
            .map_err(map_pipe_err)
    }

    fn poll_rescan_ticks(&self, _events : i16) -> Option<u64> { None }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        self.poll_snapshot(events)
            .map(|snapshot| snapshot.revents)
    }

    fn poll_snapshot(&mut self, events : i16) -> VfsResult<VfsPollSnapshot> {
        pipe_snapshot(Some(&self.read_end),
                      Some(&self.write_end),
                      events)
    }

    fn poll_wait_for_ticks(&mut self,
                           events : i16,
                           timeout_ticks : u64,
                           still_waiting : &mut dyn FnMut() -> bool)
                           -> VfsResult<()> {
        const POLLIN : i16 = 0x001;
        const POLLOUT : i16 = 0x004;
        if events & POLLIN != 0 {
            return self.read_end
                       .poll_wait_for_ticks(POLLIN, timeout_ticks, still_waiting)
                       .map_err(map_pipe_err);
        }
        if events & POLLOUT != 0 {
            return self.write_end
                       .poll_wait_for_ticks(POLLOUT, timeout_ticks, still_waiting)
                       .map_err(map_pipe_err);
        }
        Err(VfsError::Unsupported)
    }

    fn close(&mut self) -> VfsResult<()> {
        self.read_end
            .close();
        self.write_end
            .close();
        Ok(())
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> { Ok(special_meta(0o140600, self.inode)) }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> {
        Ok(Box::new(Self { read_end:
                               self.read_end
                                   .clone(),
                           write_end:
                               self.write_end
                                   .clone(),
                           inode : self.inode }))
    }

    /// `socketpair` 的两端都可读写。glibc `fdopen(fd, "r+")` 会通过
    /// `fcntl(F_GETFL)` 校验这里返回的访问模式。
    fn open_accmode(&self) -> u32 { 2 }

    fn open_status_flags(&self) -> u32 {
        if self.read_end
               .nonblocking()
        {
            O_NONBLOCK
        } else {
            0
        }
    }

    fn set_open_status_flags(&mut self, flags : u32) -> VfsResult<()> {
        let nonblocking = flags & O_NONBLOCK != 0;
        self.read_end
            .set_nonblocking(nonblocking);
        self.write_end
            .set_nonblocking(nonblocking);
        Ok(())
    }
}

impl UnixStreamPairEnd {
    /// 对该全双工流端点执行 `shutdown(2)` 的方向关闭语义。
    ///
    /// `dup` 或 `fork` 得到的描述符共享同一个 AF_UNIX 对象，因此关闭底层管道的
    /// 对应方向后，该套接字的所有描述符都能观察到变化，与套接字 shutdown 的语义一致。
    pub fn shutdown(&self, how : usize) {
        if how == 0 || how == 2 {
            self.read_end
                .close();
        }
        if how == 1 || how == 2 {
            self.write_end
                .close();
        }
    }
}

#[cfg(feature = "self_test")]
pub(super) fn self_test() {
    const POLLIN : i16 = 0x001;
    let (mut a, mut b) = stream_pair_handle_pair(false);
    let mut buf = [0; 2];
    assert_eq!(a.write(b"ab"), Ok(2));
    assert_eq!(b.read(&mut buf), Ok(2));
    assert_eq!(&buf, b"ab");
    assert_eq!(b.write(b"xy"), Ok(2));
    assert_eq!(a.read(&mut buf), Ok(2));
    assert_eq!(&buf, b"xy");
    assert_eq!(a.poll_revents(POLLIN), Ok(0));
}
