//! QEMU riscv64 virt 板级枚举、IRQ 接线与 UART。两种传输复用同一设备发布与自检流程。

#![no_std]
extern crate alloc;

pub mod enumerate;
#[path = "../../qemu-virt/mod.rs"]
pub mod machine;
mod register;
pub mod uart;

use enumerate::goldfish_rtc_realtime_ns as realtime_ns;
pub use machine::{init_after_boot, machine, test};
#[cfg(feature = "self_test")]
pub use test::self_test;
