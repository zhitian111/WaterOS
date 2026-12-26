//! QEMU LoongArch64 `virt` UART16550（MMIO）：经 `impl-uart-16550` 的统一端口实现。
//!
//! 基址与 QEMU `virt` 设备树中的 UART16550 `reg` 保持一致。早期控制台仍由
//! `wateros-platform` 的 board 层提供；本模块负责 driver 层可共享的串口对象与
//! 平台默认 UART 单例。

use character::{register_initialized_uart, Ns16550Port, RegisterLayout};
use spin::Once;

/// QEMU LoongArch64 `virt` UART16550 默认 MMIO 物理基址。
pub const QEMU_LOONGARCH64_UART16550_BASE : usize = 0x1FE0_01E0;

/// QEMU LoongArch64 `virt` UART 寄存器布局：标准 16550 字节访问。
pub const QEMU_LOONGARCH64_UART_LAYOUT : RegisterLayout = RegisterLayout::Byte16550;

/// 以默认基址构造 QEMU LoongArch64 `virt` UART 端口。
#[inline]
pub const fn qemu_virt_default_port() -> Ns16550Port {
    Ns16550Port::new(QEMU_LOONGARCH64_UART16550_BASE,
                     QEMU_LOONGARCH64_UART_LAYOUT)
}

static DEFAULT_UART : Once<Ns16550Port> = Once::new();

fn default_uart() -> Ns16550Port {
    *DEFAULT_UART.call_once(|| {
                     let mut port = qemu_virt_default_port();
                     port.init_minimal();
                     port
                 })
}

/// 发布初始化好的默认串口。共享早期初始化结果，不重新写 IER。
pub fn register_uart_character_device() -> usize { register_initialized_uart(default_uart()) }

/// 早期启动可提前初始化 UART，后续字符设备注册复用同一份端口配置。
pub fn init_default_virt_uart() { default_uart(); }

pub use init_default_virt_uart as init_early_default_uart;

/// 已初始化时把端口配置的副本交给回调，回调不持有初始化锁。
pub fn with_default_uart<F, R>(f : F) -> Option<R>
    where F : FnOnce(&mut Ns16550Port) -> R {
    let mut port = *DEFAULT_UART.get()?;
    Some(f(&mut port))
}
