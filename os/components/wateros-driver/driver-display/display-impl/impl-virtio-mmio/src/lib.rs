//! RISC-V QEMU VirtIO-MMIO GPU 实现。

#![no_std]
extern crate alloc;

use core::{ptr::NonNull, slice};

use api_v0::{
    DisplayDevice, DriverError, DriverResult, FramebufferInfo, FramebufferRegion, PixelFormat,
};
use driver_api::MmioRegion;
use virtio_drivers::device::gpu::VirtIOGpu;
use virtio_drivers::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers::PAGE_SIZE;

const _ : () = assert!(PAGE_SIZE == mm_api::addr::PAGE_SIZE);

use common::virtio_hal::VirtioHal;

/// 使用 `virtio-gpu-device` 的显示设备。
pub struct VirtioGpuMmioDevice {
    inner : VirtIOGpu<VirtioHal, MmioTransport<'static>>,
    info : FramebufferInfo,
}

impl VirtioGpuMmioDevice {
    /// 从 DTB 枚举得到的 VirtIO-MMIO 窗口初始化 GPU 并创建 framebuffer。
    pub fn from_mmio(mmio : MmioRegion) -> DriverResult<Self> {
        // 先检查窗口基址和传输长度，再让 virtio 驱动读取寄存器，避免非法 MMIO 访问。
        let header = NonNull::new(mmio.base as *mut VirtIOHeader).ok_or(DriverError::InvalidParam)?;
        let transport =
            unsafe { MmioTransport::new(header, mmio.size) }.map_err(|_| DriverError::Unsupported)?;
        let mut inner =
            VirtIOGpu::<VirtioHal, MmioTransport>::new(transport).map_err(|_| {
                                                                     DriverError::Unsupported
                                                                 })?;
        let (width, height) = inner.resolution()
                                   .map_err(|_| DriverError::IoError)?;
        let framebuffer = inner.setup_framebuffer()
                               .map_err(|_| DriverError::IoError)?;
        let stride = width as usize * 4;
        let byte_len = stride.checked_mul(height as usize)
                             .ok_or(DriverError::InvalidParam)?;
        let mapped_len = byte_len.checked_add(PAGE_SIZE - 1)
                                 .ok_or(DriverError::InvalidParam)? /
                         PAGE_SIZE *
                         PAGE_SIZE;
        // 设备返回的 DMA 缓冲区必须覆盖全部像素；不足时不能截断 framebuffer。
        if framebuffer.len() < byte_len {
            return Err(DriverError::IoError);
        }
        let info = FramebufferInfo { width,
                                     height,
                                     stride,
                                     format : PixelFormat::Bgra8888,
                                     byte_len,
                                     phys_base : framebuffer.as_mut_ptr() as usize,
                                     mapped_len,
                                     base : framebuffer.as_mut_ptr() as usize };
        Ok(Self { inner, info })
    }
}

impl DisplayDevice for VirtioGpuMmioDevice {
    fn info(&self) -> FramebufferInfo { self.info }

    fn framebuffer(&mut self) -> DriverResult<&mut [u8]> {
        // SAFETY：`inner` 持有 framebuffer DMA；设备通过 Mutex 独占借用，地址和长度
        // 在初始化后保持不变，直到本对象析构。
        Ok(unsafe {
            slice::from_raw_parts_mut(self.info.base as *mut u8,
                                      self.info.byte_len)
        })
    }

    fn flush(&mut self) -> DriverResult<()> {
        self.inner
            .flush()
            .map_err(|_| DriverError::IoError)
    }

    fn flush_region(&mut self, region : FramebufferRegion) -> DriverResult<()> {
        self.inner
            .flush_region(region.x,
                          region.y,
                          region.width,
                          region.height)
            .map_err(|_| DriverError::IoError)
    }
}
