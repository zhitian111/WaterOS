//! 标准输入输出的设备选择与控制台输入轮询。

use alloc::boxed::Box;

use api_v0::VfsIoHandle;
use driver_character_api_v0::{
    character_device_at, character_device_count, character_device_kind_at, CharacterDeviceKind,
    SharedCharacterDevice,
};
use tty::TtyControlEvent;

use crate::char_dev_handle::CharDevHandle;
use crate::handles::{ConsoleInHandle, ConsoleOutHandle};

pub(crate) fn default_stdin_handle() -> Box<dyn VfsIoHandle> {
    if let Some(dev) = default_serial_device() {
        Box::new(CharDevHandle::new_stdin(dev))
    } else {
        Box::new(ConsoleInHandle)
    }
}

pub(crate) fn default_stdout_handle() -> Box<dyn VfsIoHandle> {
    if let Some(dev) = default_serial_device() {
        Box::new(CharDevHandle::new_stdout(dev))
    } else {
        Box::new(ConsoleOutHandle)
    }
}

fn default_serial_device() -> Option<SharedCharacterDevice> {
    (0..character_device_count()).find(|&idx| {
                                     character_device_kind_at(idx) ==
                                     Some(CharacterDeviceKind::Serial)
                                 })
                                 .and_then(character_device_at)
}

/// 为 `/dev/tty` 创建一个指向系统控制台的双向字符设备句柄。
pub(crate) fn open_console_tty(accmode : u32) -> Option<Box<dyn VfsIoHandle>> {
    default_serial_device().map(|device| {
                               Box::new(CharDevHandle::from_devfs_path(device, "/dev/tty", accmode))
                               as Box<dyn VfsIoHandle>
                           })
}

/// 最多从物理控制台读取一个字节并送入共享 TTY。
///
/// 在执行行规程处理和投递终端信号前释放设备锁。本函数只应由唯一的低优先级控制台
/// 输入任务调用。返回值第一项明确表示是否消费了字节；普通输入不会产生控制事件。
/// 调用者须在访问设备和 TTY 自旋锁期间禁止本核抢占。
pub fn poll_console_input_once() -> (bool, Option<TtyControlEvent>) {
    let Some(device) = default_serial_device() else {
        return (false, None);
    };
    let mut byte = [0u8; 1];
    let consumed = {
        let mut device = device.lock();
        const POLLIN : i16 = 0x001;
        if device.poll_revents(POLLIN)
                 .is_ok_and(|events| events & POLLIN != 0)
        {
            device.read(&mut byte)
                  .is_ok_and(|count| count == 1)
        } else {
            false
        }
    };
    if !consumed {
        return (false, None);
    }
    let (event, echo, echo_len) = tty::feed_input(byte[0]);
    if echo_len != 0 {
        console::write_raw_bytes(&echo[..echo_len]);
    }
    (true, event)
}
