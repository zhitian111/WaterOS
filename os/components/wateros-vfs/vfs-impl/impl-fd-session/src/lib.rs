//! per-task fd 表与控制台/pipe [`VfsIoHandle`] 实现。

#![no_std]

extern crate alloc;

mod char_dev_handle;
mod console_device;
mod cwd;
mod fd_table;
pub mod file_lock;
mod handles;
mod interrupt_guard;
mod open_description;
mod pty;
mod registry;
#[cfg(feature = "user-graphics")]
mod user_graphics;

pub use char_dev_handle::{is_rtc_dev_path, metadata_for_devfs_path, CharDevHandle};

pub use console_device::poll_console_input_once;
pub use cwd::{PerTaskCwdRegistry, PATH_MAX};
pub use fd_table::FdSlotSnapshot;
pub use file_lock::{Flock, InodeKey, LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN};
pub use handles::{
    open_named_pipe, pipe_handle_pair, pipe_handle_pair_with_flags, stream_pair_handle_pair,
    ConsoleInHandle, ConsoleOutHandle, CpuDmaLatencyDeviceHandle, NamedPipeHandle,
    NullDeviceHandle, PipeReadHandle, PipeWriteHandle, UnixStreamPairEnd, UrandomDeviceHandle,
    ZeroDeviceHandle,
};
pub use interrupt_guard::with_interrupt_disabled;
pub use open_description::{SharedIoHandle, WeakIoHandle};
pub use registry::PerTaskFdRegistry;

#[cfg(feature = "user-graphics")]
pub use user_graphics::{initialize_user_graphics_devices, user_graphics_input_worker};

pub fn special_device_exists(path : &str) -> bool {
    // 先查询 PTY，再按 feature 查询图形设备，保持特殊节点命名空间统一。
    if pty::pty_special_device_exists(path) {
        return true;
    }
    #[cfg(feature = "user-graphics")]
    {
        user_graphics::special_device_exists(path)
    }
    #[cfg(not(feature = "user-graphics"))]
    {
        false
    }
}

pub fn special_device_metadata(path : &str) -> Option<api_v0::VfsMetadata> {
    if let Some(metadata) = pty::pty_special_device_metadata(path) {
        return Some(metadata);
    }
    #[cfg(feature = "user-graphics")]
    {
        user_graphics::special_device_metadata(path)
    }
    #[cfg(not(feature = "user-graphics"))]
    {
        None
    }
}

pub fn special_device_paths() -> alloc::vec::Vec<alloc::string::String> {
    let paths = pty::pty_special_device_paths();
    #[cfg(feature = "user-graphics")]
    let paths = paths.into_iter()
                     .chain(user_graphics::special_device_paths())
                     .collect();
    paths
}

pub fn open_special_device(
    path : &str,
    accmode : u32,
    nonblocking : bool)
    -> Option<api_v0::VfsResult<alloc::boxed::Box<dyn api_v0::VfsIoHandle>>> {
    let sid = task::current_process_snapshot().map(|process| process.sid.raw());
    if let Some(opened) = pty::open_pty_special_device(path, accmode, nonblocking, sid) {
        return Some(opened);
    }
    #[cfg(feature = "user-graphics")]
    {
        user_graphics::open_special_device(path, accmode, nonblocking)
    }
    #[cfg(not(feature = "user-graphics"))]
    {
        None
    }
}

pub fn pty_endpoint_for_handle(handle : &(dyn api_v0::VfsIoHandle + '_))
                               -> Option<tty::PtyEndpointHandle> {
    handle.as_any()
          .downcast_ref::<pty::PtyVfsHandle>()
          .map(|handle| {
              handle.endpoint()
                    .clone()
          })
}

/// 特殊设备节点的合成 inode（与 devfs `stat` 路径一致），供打开句柄的
/// `fstat` 与之对齐，避免 coreutils 等把 stat/fstat 的 inode 不一致误判为
/// “源文件被替换”。
pub fn devfs_node_inode(path : &str) -> u64 { char_dev_handle::path_inode(path) }

#[cfg(feature = "self_test")]
pub fn self_test() {
    ipc::pipe::test();
    driver_character_api_v0::test();
    char_dev_handle::read_lease_self_test();
    handles::self_test();
    file_lock::self_test();
}
