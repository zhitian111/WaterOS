//! VirtIO 块设备（MMIO 传输）实现，供平台驱动在枚举到 `virtio,mmio` + block 设备后实例化。
//!
//! **DMA / HAL**：统一 HAL 从 linker 保留的固定 DMA pool 申请物理连续、页对齐、已清零的
//! 队列内存；普通 I/O buffer 通过 HAL 的 staging `share/unshare` 进行方向相关复制。
//! 当前内核恒等映射下 DMA 物理地址和 CPU 地址数值一致，但普通 frame allocator 不会返回
//! DMA pool 中的页。

#![no_std]
extern crate alloc;

use core::ptr::NonNull;

use api_v0::{BlockDevice, DriverError, DriverResult, Lba};
use common::virtio_hal::VirtioHal;
use driver_api::MmioRegion;
use virtio_drivers::device::blk::VirtIOBlk;
use virtio_drivers::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers::PAGE_SIZE;

const _ : () = assert!(PAGE_SIZE == mm_api::addr::PAGE_SIZE);

/// VirtIO-MMIO 上的块设备（`virtio-blk`）。
pub struct VirtioBlkDevice {
    irq_wait : bool,
    /// `virtio-drivers` 侧已握手的传输与队列状态。
    inner : VirtIOBlk<VirtioHal, MmioTransport<'static>>,
}

impl VirtioBlkDevice {
    /// Enable completion interrupts after the platform has registered this device's IRQ route.
    pub fn enable_irq_wait(&mut self) {
        self.inner
            .enable_interrupts();
        self.irq_wait = true;
    }

    /// 在给定 MMIO 窗口内探测并初始化 `virtio-blk`；头指针或传输握手失败时映射为 [`DriverError`]。
    ///
    /// 调用前须完成内核页表、MMIO 和 DMA 池映射。
    pub fn from_mmio(mmio : MmioRegion) -> DriverResult<Self> {
        // 先拒绝空基址，再建立带长度检查的 MMIO transport，避免把非法 DTB 地址交给驱动。
        let header = NonNull::new(mmio.base as *mut VirtIOHeader).ok_or(DriverError::InvalidDtb)?;
        let transport =
            unsafe { MmioTransport::new(header, mmio.size) }.map_err(|_| DriverError::Unsupported)?;
        let inner =
            VirtIOBlk::<VirtioHal, MmioTransport>::new(transport).map_err(|_| {
                                                                     DriverError::Unsupported
                                                                 })?;
        Ok(Self { inner,
                  irq_wait : false })
    }
}

impl BlockDevice for VirtioBlkDevice {
    fn total_blocks(&self) -> Option<u64> {
        Some(self.inner
                 .capacity())
    }

    /// 以 LBA 为单位读入 `buf`；长度须为块大小的整数倍，否则由 VirtIO 层返回错误。
    fn read_blocks(&mut self, start_block : Lba, buf : &mut [u8]) -> DriverResult<()> {
        // 先做容量、整块长度和 LBA 溢出检查，再转换为 virtio-drivers 使用的 usize。
        self.check_request_range(start_block, buf.len())?;
        let start = usize::try_from(start_block.0).map_err(|_| DriverError::InvalidParam)?;
        common::block_io::read(&mut self.inner,
                               start,
                               buf,
                               self.irq_wait).map_err(|_| DriverError::IoError)
    }

    /// 将 `buf` 写回磁盘；语义与 [`read_blocks`] 对称。
    fn write_blocks(&mut self, start_block : Lba, buf : &[u8]) -> DriverResult<()> {
        self.check_request_range(start_block, buf.len())?;
        let start = usize::try_from(start_block.0).map_err(|_| DriverError::InvalidParam)?;
        common::block_io::write(&mut self.inner,
                                start,
                                buf,
                                self.irq_wait).map_err(|_| DriverError::IoError)
    }

    fn flush(&mut self) -> DriverResult<()> {
        self.inner
            .flush()
            .map_err(|_| DriverError::IoError)
    }
}
