//! WaterOS 设备驱动聚合层：统一导出子系统 API、可选平台实现与引导期入口。
//!
//! `api`、`block`、`character`、`display`、`input`、`network`
//! 模块不做按子系统裁剪，便于上层一次性依赖；具体硬件绑定由 feature 选中的
//! [`machine`] 完成。

#![no_std]

// `supported_device_entries` 等路径需要 `Vec`；子 crate 各自声明 `extern crate
// alloc`。
extern crate alloc;

pub mod api {
    pub use ::api_v0::*;
}
pub mod block {
    pub use ::block::*;
}
pub mod character {
    pub use ::character::*;
}
pub mod display {
    pub use ::display::*;
}
pub mod input {
    pub use ::input::*;
}
pub mod network {
    pub use ::network::*;
}

// 四种机器 profile 共用相同的驱动契约。
// 行为契约统一由 [`MachineDriver`] 表达，经 [`machine`] 选择当前 profile。
#[cfg(feature = "impl-jh7110-visionfive2")]
pub use impl_jh7110_visionfive2::uart;
#[cfg(feature = "impl-qemu-loongarch64-virt")]
pub use impl_qemu_loongarch64_virt::uart;
#[cfg(feature = "impl-qemu-riscv64-virt")]
pub use impl_qemu_riscv64_virt::uart;

use alloc::vec::Vec;
use api_v0::{MachineDriver, SupportedDeviceEntry};

/// 当前 feature 选中的机器驱动契约实现。
pub fn machine() -> &'static dyn MachineDriver {
    #[cfg(feature = "impl-qemu-loongarch64-virt")]
    {
        return impl_qemu_loongarch64_virt::machine();
    }
    #[cfg(feature = "impl-qemu-riscv64-virt")]
    {
        return impl_qemu_riscv64_virt::machine();
    }
    #[cfg(feature = "impl-jh7110-visionfive2")]
    {
        return impl_jh7110_visionfive2::machine();
    }
    #[cfg(feature = "impl-loongson2k1000la")]
    {
        return impl_loongson2k1000la::machine();
    }
    #[cfg(not(any(feature = "impl-qemu-loongarch64-virt",
                  feature = "impl-qemu-riscv64-virt",
                  feature = "impl-jh7110-visionfive2",
                  feature = "impl-loongson2k1000la")))]
    {
        // 未选择任何平台是配置错误；此分支只作为编译期显式失败的兜底。
        core::unreachable!("no machine driver feature selected")
    }
}

/// 合并各子系统 [`supported_devices()`]
/// 的静态条目，便于诊断「内核声明了哪些可绑定设备」。
pub fn supported_device_entries() -> Vec<&'static SupportedDeviceEntry> {
    block::supported_devices().iter()
                              .chain(character::supported_devices())
                              .chain(display::supported_devices())
                              .chain(input::supported_devices())
                              .chain(network::supported_devices())
                              .collect()
}

/// 启动前驱动阶段入口；仅准备聚合层，不访问尚未探测的设备。
pub fn init_when_boot() {
    log::info!("[driver] init_when_boot: driver facade ready");
}

/// 验证静态声明与通用 API。新增设备只需要补全声明，不依赖固定条目数量。
fn test_catalog() {
    api_v0::test();
    character::api_v0::test();
    for entry in supported_device_entries() {
        assert!(!entry.name
                      .is_empty());
        assert!(!entry.subsystem
                      .is_empty());
        assert!(!entry.compatible
                      .is_empty());
    }
}

pub fn test() {
    test_catalog();
    block::test();
    network::test();
    hardware_test();
}

/// 通过 MachineDriver 单次调用所选板级的只读检查，不重复探测或注册。
pub fn hardware_test() {
    let entries = supported_device_entries();
    log::info!("[driver][hardware-test] begin: {} declared devices",
               entries.len());
    for entry in entries {
        log::info!("[driver][hardware-test] device subsystem={} name={} compatible={}",
                   entry.subsystem,
                   entry.name,
                   entry.compatible);
    }
    machine().test();
    log::info!("[driver][hardware-test] complete");
}

/// 子系统 self_test 已包含本层 test，用统一板级接口避免重复读取首盘。
#[cfg(feature = "self_test")]
pub fn self_test() {
    log::info!("[driver] self_test begin");
    test_catalog();
    block::self_test();
    network::self_test();
    hardware_test();
    log::info!("[driver] self_test complete");
}

/// Transport IRQ acknowledgement and deferred event notification.
pub mod irq {
    pub use common::irq::*;
}
