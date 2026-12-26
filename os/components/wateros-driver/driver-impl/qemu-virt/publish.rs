//! 发布已经完成 transport 协商与 IRQ 接线的设备。各子系统注册表是已绑定设备的唯一来源。

use alloc::{boxed::Box, sync::Arc};
use core::fmt::Display;
use spin::Mutex;

pub(crate) fn block(device : impl block::BlockDevice + 'static, location : impl Display) {
    #[cfg(feature = "block-cache")]
    let shared = block::BlockCacheManager::wrap(Box::new(device),
                                                block::BlockCacheManager::default_config());
    #[cfg(not(feature = "block-cache"))]
    let shared : block::SharedBlockDevice = Arc::new(Mutex::new(Box::new(device)));
    let index = block::register_block_device(shared);
    log::info!("[driver] registered virtio-blk #{index} {location}");
}

pub(crate) fn network(device : impl network::NetworkDevice + 'static, location : impl Display) {
    let mac = device.mac_address();
    let index = network::register_network_device(Arc::new(Mutex::new(Box::new(device))));
    log::info!("[driver] registered virtio-net #{index} {location} mac={mac:02x?}");
}

#[cfg(feature = "display")]
pub(crate) fn display(device : impl display::DisplayDevice + 'static, location : impl Display) {
    let info = device.info();
    let index = display::register_display_device(Arc::new(Mutex::new(Box::new(device))));
    log::info!("[driver] registered virtio-gpu #{index} {location} resolution={}x{} stride={}",
               info.width,
               info.height,
               info.stride);
}

#[cfg(feature = "input")]
pub(crate) fn input(device : impl input::InputDevice + 'static, location : impl Display) {
    let info = device.info()
                     .clone();
    let index = input::register_input_device(Arc::new(Mutex::new(Box::new(device))));
    log::info!("[driver] registered virtio-input #{index} {location} kind={:?} name={}",
               info.kind,
               info.name);
}
