//! 只读自检：不重复 probe / 注册。

use core::sync::atomic::Ordering;

use api_v0::{DriverError, DriverResult};
use block::{first_block_device, BlockDevice, Lba, BLOCK_SIZE};

use crate::{devfs, INIT_AFTER_BOOT_DONE};

/// 对已注册的首个 virtio-blk 执行块 0 读取自检；无设备时 [`DriverError::NotFound`]。
pub fn virtio_blk_probe_test() -> DriverResult<()> {
    // 二次构造 MMIO transport 会重置已注册设备的队列，使 PID 1 挂载时丢失完成事件。
    let dev = first_block_device().ok_or(DriverError::NotFound)?;
    let mut buf = [0u8; BLOCK_SIZE];
    dev.lock().read_blocks(Lba(0), &mut buf)?;
    log::info!("[driver] virtio-blk read block0 ok, first16={:02x?}", &buf[..16]);
    Ok(())
}

/// 驱动自检：只读检查已注册设备与 devfs；不重复 probe / 注册。
pub fn test() {
    log::trace!("[driver-impl-qemu] test begin");
    if !INIT_AFTER_BOOT_DONE.load(Ordering::Acquire) {
        log::warn!(
            "[driver-impl-qemu] test skipped: init_after_boot not completed"
        );
        return;
    }
    devfs::dump_device_and_devfs_info();
    match virtio_blk_probe_test() {
        Ok(()) | Err(DriverError::NotFound) => {}
        Err(err) => log::error!("[driver] block read self-test failed: {err:?}"),
    }
    log::trace!("[driver-impl-qemu] test end");
}

#[cfg(feature = "self_test")]
pub fn self_test() {
    log::info!("[driver/impl-qemu-riscv64] self_test begin");
    test();
    log::info!("[driver/impl-qemu-riscv64] self_test complete");
}
