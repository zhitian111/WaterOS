//! 板级驱动共享初始化状态、DTB 解析、VirtIO transport、DMA 与 IRQ 机制。
//! 板级 profile 选择设备、分配可用地址窗口并决定如何连接中断。

#![no_std]
extern crate alloc;

pub mod bringup;
pub mod dtb;
pub mod virtio_hal;
pub mod virtio_pci;

pub mod block_io;
pub mod irq;
pub mod pci_irq;
