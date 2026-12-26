//! LoongArch QEMU VirtIO-PCI GPU 实现。

#![no_std]
extern crate alloc;

use core::slice;

use api_v0::{
    DisplayDevice, DriverError, DriverResult, FramebufferInfo, FramebufferRegion, PixelFormat,
};
use virtio_drivers::device::gpu::VirtIOGpu;
use virtio_drivers::transport::pci::bus::{
    Cam, ConfigurationAccess, DeviceFunction, MmioCam, PciRoot,
};
use virtio_drivers::transport::pci::PciTransport;
use virtio_drivers::transport::DeviceType as VirtioDeviceType;
use virtio_drivers::PAGE_SIZE;

const _ : () = assert!(PAGE_SIZE == mm_api::addr::PAGE_SIZE);

pub use common::virtio_pci::{
    BarAllocator as VirtioGpuPciBarAllocator, ProbeInfo as VirtioGpuPciProbeInfo,
};

use common::virtio_hal::VirtioHal;

/// 使用 `virtio-gpu-pci` transport 的显示设备。
pub struct VirtioGpuPciDevice {
    inner : VirtIOGpu<VirtioHal, PciTransport>,
    info : FramebufferInfo,
}

impl VirtioGpuPciDevice {
    fn from_pci_root<C : ConfigurationAccess>(root : &mut PciRoot<C>,
                                              df : DeviceFunction,
                                              allocator : &mut VirtioGpuPciBarAllocator)
                                              -> DriverResult<Self> {
        let transport = common::virtio_pci::configure(root, df, allocator)?;
        let mut inner =
            VirtIOGpu::<VirtioHal, PciTransport>::new(transport).map_err(|_| {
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
        // DMA 缓冲区不足以容纳所有像素时不能暴露部分 framebuffer。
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

    /// 扫描 PCI bus 0，并初始化第一个 VirtIO GPU。
    ///
    /// # Safety
    ///
    /// `config_base` 必须指向内核可访问的 PCIe ECAM 配置空间。
    pub unsafe fn probe_first_from_ecam(config_base : usize,
                                        allocator : &mut VirtioGpuPciBarAllocator)
                                        -> DriverResult<Option<(Self, VirtioGpuPciProbeInfo)>> {
        let cam = unsafe { MmioCam::new(config_base as *mut u8, Cam::Ecam) };
        let mut root = PciRoot::new(cam);
        let candidate = common::virtio_pci::candidates(&root, VirtioDeviceType::GPU).next();
        let Some(info) = candidate else {
            return Ok(None);
        };
        let device = Self::from_pci_root(&mut root, info.location(), allocator)?;
        Ok(Some((device, info)))
    }
}

impl DisplayDevice for VirtioGpuPciDevice {
    fn info(&self) -> FramebufferInfo { self.info }

    fn framebuffer(&mut self) -> DriverResult<&mut [u8]> {
        // SAFETY：DMA 对象由 `inner` 持有，且设备 Mutex 保证这里是唯一可写借用。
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
