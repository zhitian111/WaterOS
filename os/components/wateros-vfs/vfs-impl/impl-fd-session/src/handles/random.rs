//! 随机设备共享一个字节流。预留期间不持自旋锁，并发写入先记入 pending_mix。
//! 提交只推进已交付的字节数，取消保留原位置，两条路径均应用待合入的写入。
use super::special_dev_meta;
use alloc::{boxed::Box, vec::Vec};
use api_v0::{
    VfsCopyProgress, VfsError, VfsIoHandle, VfsMetadata, VfsPreparedRead, VfsReadFinish,
    VfsReadLease, VfsResult,
};
use spin::Mutex;
struct UrandomState {
    value : u64,
    active_read : Option<u64>,
    next_read_id : u64,
    pending_mix : u64,
}

static URANDOM_STATE : Mutex<UrandomState> = Mutex::new(UrandomState { value:
                                                                           0x6A09_E667_F3BC_C909,
                                                                       active_read : None,
                                                                       next_read_id : 1,
                                                                       pending_mix : 0 });
fn urandom_next(state : &mut u64) -> u8 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 24) as u8
}

fn urandom_advance(mut state : u64, len : usize) -> u64 {
    for _ in 0..len {
        let _ = urandom_next(&mut state);
    }
    state
}

fn urandom_mix(buf : &[u8]) -> u64 {
    let mut mix = buf.len() as u64;
    for byte in buf.iter().take(32) {
        mix = mix.rotate_left(5) ^ (*byte as u64);
    }
    mix
}

struct UrandomPreparedRead {
    max_len : usize,
}

impl VfsPreparedRead for UrandomPreparedRead {
    fn acquire(self: Box<Self>) -> VfsResult<Box<dyn VfsReadLease>> {
        let (id, start) = {
            let mut state = URANDOM_STATE.lock();
            if state.active_read
                    .is_some()
            {
                return Err(VfsError::Busy);
            }
            let id = state.next_read_id;
            state.next_read_id = state.next_read_id
                                      .wrapping_add(1);
            state.active_read = Some(id);
            state.pending_mix = 0;
            (id, state.value)
        };
        let mut data = Vec::new();
        if data.try_reserve_exact(self.max_len)
               .is_err()
        {
            cancel_urandom_read(id, start);
            return Err(VfsError::NoMemory);
        }
        let mut generated_state = start;
        for _ in 0..self.max_len {
            data.push(urandom_next(&mut generated_state));
        }
        Ok(Box::new(UrandomReadLease { id,
                                       start,
                                       data,
                                       active : true }))
    }
}

fn cancel_urandom_read(id : u64, start : u64) {
    let mut state = URANDOM_STATE.lock();
    if state.active_read == Some(id) {
        state.value = start ^ state.pending_mix;
        state.pending_mix = 0;
        state.active_read = None;
    }
}

struct UrandomReadLease {
    id : u64,
    start : u64,
    data : Vec<u8>,
    active : bool,
}

impl VfsReadLease for UrandomReadLease {
    fn bytes(&self) -> &[u8] { self.data.as_slice() }

    fn finish(mut self: Box<Self>, progress : VfsCopyProgress) -> VfsResult<VfsReadFinish> {
        if progress.copied > self.data.len() {
            return Err(VfsError::Io);
        }
        let committed_state = urandom_advance(self.start, progress.copied);
        {
            let mut state = URANDOM_STATE.lock();
            if state.active_read != Some(self.id) {
                return Err(VfsError::Io);
            }
            state.value = committed_state ^ state.pending_mix;
            state.pending_mix = 0;
            state.active_read = None;
        }
        self.active = false;
        if progress.copied == 0 && !progress.complete {
            Ok(VfsReadFinish::Fault)
        } else {
            Ok(VfsReadFinish::Bytes(progress.copied))
        }
    }
}

impl Drop for UrandomReadLease {
    fn drop(&mut self) {
        if self.active {
            cancel_urandom_read(self.id, self.start);
        }
    }
}
/// `/dev/urandom`：早期兼容伪随机字节流，满足 libc/benchmark 对随机设备的读取需求。
#[derive(Debug, Clone, Copy)]
pub struct UrandomDeviceHandle {
    accmode : u32,
    inode : u64,
}

impl UrandomDeviceHandle {
    pub const fn new(accmode : u32, inode : u64) -> Self { Self { accmode, inode } }
}

impl Default for UrandomDeviceHandle {
    fn default() -> Self { Self::new(2, 0) }
}

impl VfsIoHandle for UrandomDeviceHandle {
    fn open_accmode(&self) -> u32 { self.accmode }

    fn prepare_read(&mut self, max_len : usize) -> VfsResult<Box<dyn VfsPreparedRead>> {
        Ok(Box::new(UrandomPreparedRead { max_len }))
    }

    fn read(&mut self, buf : &mut [u8]) -> VfsResult<usize> {
        let prepared = self.prepare_read(buf.len())?;
        let lease = prepared.acquire()?;
        let len = lease.bytes().len();
        buf[..len].copy_from_slice(lease.bytes());
        match lease.finish(VfsCopyProgress { copied : len,
                                             complete : true })?
        {
            VfsReadFinish::Bytes(copied) => Ok(copied),
            VfsReadFinish::Fault => Err(VfsError::Io),
        }
    }

    fn write(&mut self, buf : &[u8]) -> VfsResult<usize> {
        let mix = urandom_mix(buf);
        let mut state = URANDOM_STATE.lock();
        if state.active_read
                .is_some()
        {
            state.pending_mix ^= mix;
        } else {
            state.value ^= mix;
        }
        Ok(buf.len())
    }

    fn poll_revents(&mut self, events : i16) -> VfsResult<i16> {
        const POLLIN : i16 = 0x001;
        const POLLOUT : i16 = 0x004;
        Ok(events & (POLLIN | POLLOUT))
    }

    fn metadata(&self) -> VfsResult<VfsMetadata> { Ok(special_dev_meta(0o20666, self.inode, 1, 9)) }

    fn duplicate(&self) -> VfsResult<Box<dyn VfsIoHandle>> { Ok(Box::new(*self)) }
}
#[cfg(feature = "self_test")]
pub(super) fn read_lease_self_test() {
    let meta = UrandomDeviceHandle::default().metadata()
                                             .expect("stat /dev/urandom");
    assert_eq!((meta.device_major, meta.device_minor),
               (1, 9));
    const START : u64 = 0x6A09_E667_F3BC_C909;
    let saved = {
        let mut state = URANDOM_STATE.lock();
        assert!(state.active_read
                     .is_none());
        core::mem::replace(&mut *state,
                           UrandomState { value : START,
                                          active_read : None,
                                          next_read_id : 1,
                                          pending_mix : 0 })
    };
    let mut random = UrandomDeviceHandle::default();
    let cancelled = random.prepare_read(4)
                          .expect("prepare random read")
                          .acquire()
                          .expect("acquire random read");
    let first = cancelled.bytes()
                         .to_vec();
    assert_eq!(cancelled.finish(VfsCopyProgress { copied : 0,
                                                  complete : false }),
               Ok(VfsReadFinish::Fault));
    let partial = random.prepare_read(4)
                        .expect("prepare random retry")
                        .acquire()
                        .expect("acquire random retry");
    assert_eq!(partial.bytes(), first.as_slice());
    assert_eq!(partial.finish(VfsCopyProgress { copied : 2,
                                                complete : false }),
               Ok(VfsReadFinish::Bytes(2)));
    assert_eq!(URANDOM_STATE.lock()
                            .value,
               urandom_advance(START, 2));

    let concurrent = random.prepare_read(2)
                           .expect("prepare random concurrent write")
                           .acquire()
                           .expect("acquire random concurrent write");
    let before_write = URANDOM_STATE.lock()
                                    .value;
    let entropy = b"mix";
    assert_eq!(random.write(entropy), Ok(entropy.len()));
    assert_eq!(concurrent.finish(VfsCopyProgress { copied : 2,
                                                   complete : true }),
               Ok(VfsReadFinish::Bytes(2)));
    assert_eq!(URANDOM_STATE.lock()
                            .value,
               urandom_advance(before_write, 2) ^ urandom_mix(entropy));
    *URANDOM_STATE.lock() = saved;
}
