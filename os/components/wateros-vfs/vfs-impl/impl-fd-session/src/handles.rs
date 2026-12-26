//! 特殊文件共享元数据构造规则。真实字符设备和 PTY 各有独立的驱动适配。
//! 管道、FIFO 和 socketpair 共用 IPC 端点的读租约与 poll 取样。

use api_v0::{VfsMetadata, VfsNodeType};

mod devices;
mod pipe;
mod random;

pub use devices::{
    ConsoleInHandle, ConsoleOutHandle, CpuDmaLatencyDeviceHandle, NullDeviceHandle,
    ZeroDeviceHandle,
};
pub use pipe::{
    open_named_pipe, pipe_handle_pair, pipe_handle_pair_with_flags, stream_pair_handle_pair,
    NamedPipeHandle, PipeReadHandle, PipeWriteHandle, UnixStreamPairEnd,
};
pub use random::UrandomDeviceHandle;

#[cfg(feature = "self_test")]
pub(super) fn self_test() {
    devices::read_lease_self_test();
    random::read_lease_self_test();
    pipe::self_test();
}

fn special_meta(mode : u16, inode : u64) -> VfsMetadata {
    special_dev_meta(mode, inode, 0, 0x7FFF_0001)
}

fn special_dev_meta(mode : u16,
                    inode : u64,
                    device_major : u32,
                    device_minor : u32)
                    -> VfsMetadata {
    VfsMetadata { node_type : VfsNodeType::Special,
                  size : 0,
                  mode,
                  device_major,
                  device_minor,
                  inode,
                  mount_id : 0,
                  nlink : 1,
                  uid : 0,
                  gid : 0 }
}
