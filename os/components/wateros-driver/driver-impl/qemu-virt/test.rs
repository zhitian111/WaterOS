//! 只读自检使用现有注册表。重建 transport 会重置已交给块层的 virtqueue。

use api_v0::{DriverError, DriverResult};
use block::{first_block_device, Lba, BLOCK_SIZE};

/// 读取已注册首盘的块 0。无盘时返回 NotFound，不构造临时 transport。
pub fn virtio_blk_probe_test() -> DriverResult<()> {
    let device = first_block_device().ok_or(DriverError::NotFound)?;
    let mut sector = [0u8; BLOCK_SIZE];
    device.lock()
          .read_blocks(Lba(0), &mut sector)?;
    log::info!("[driver] virtio-blk read block0 ok, first16={:02x?}",
               &sector[..16]);
    Ok(())
}

/// 探测尚未成功时不触碰设备。无盘属于正常配置，已注册设备的读错误必须报告。
pub fn test() {
    if !super::BOOT.ready() {
        log::warn!("[driver] device self-test skipped: registration not complete");
        return;
    }
    let counts = || {
        (block::block_device_count(),
         network::network_device_count(),
         character::character_device_count())
    };
    let before = counts();
    for (index, node) in super::devfs::list_nodes().iter()
                                                   .enumerate()
    {
        log::info!("[driver][test] devfs-node#{index} path={} type={:?}",
                   node.path,
                   node.node_type);
    }
    if before.0 != 0 {
        if let Err(error) = virtio_blk_probe_test() {
            log::error!("[driver] registered block device read self-test failed: {error:?}");
        }
    }
    assert_eq!(before,
               counts(),
               "driver self-test must not change device registration");
}

#[cfg(feature = "self_test")]
pub use test as self_test;
