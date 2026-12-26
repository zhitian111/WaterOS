//! VirtIO 块设备（PCI 传输）实现，供 QEMU LoongArch64 `virtio-blk-pci` 等路径使用。
//!
//! PCI BAR 承载 VirtIO capability 区域，而非 MMIO 寄存器文件；DMA 契约与
//! [`impl-virtio-mmio`] 一致：链接器保留的 DMA 池在恒等映射下 `paddr == vaddr`。

#![no_std]
extern crate alloc;

use api_v0::{BlockDevice, DriverError, DriverResult, Lba};
use virtio_drivers::device::blk::VirtIOBlk;
use virtio_drivers::transport::pci::bus::{
    Cam, ConfigurationAccess, DeviceFunction, MmioCam, PciRoot,
};
use virtio_drivers::transport::pci::PciTransport;
use virtio_drivers::transport::DeviceType as VirtioDeviceType;
use virtio_drivers::PAGE_SIZE;

const _ : () = assert!(PAGE_SIZE == mm_api::addr::PAGE_SIZE);

pub use common::virtio_pci::{
    BarAllocator as VirtioPciBarAllocator, ProbeInfo as VirtioPciProbeInfo,
};

use common::virtio_hal::VirtioHal;

/// 由 PCI 传输承载的 VirtIO 块设备。
pub struct VirtioPciBlkDevice {
    irq_wait : bool,
    inner : VirtIOBlk<VirtioHal, PciTransport>,
}

impl VirtioPciBlkDevice {
    /// Enable completion interrupts after the platform has registered this device's IRQ route.
    pub fn enable_irq_wait(&mut self) {
        self.inner
            .enable_interrupts();
        self.irq_wait = true;
    }

    /// 从已发现的 PCI function 配置并初始化块设备；BAR 无法分配或握手失败时返回错误。
    pub fn from_pci_root<C : ConfigurationAccess>(root : &mut PciRoot<C>,
                                                  device_function : DeviceFunction,
                                                  bar_allocator : &mut VirtioPciBarAllocator)
                                                  -> DriverResult<Self> {
        let transport = common::virtio_pci::configure(root, device_function, bar_allocator)?;
        let inner = VirtIOBlk::<VirtioHal, PciTransport>::new(transport).map_err(|_| {
                                                                            DriverError::Unsupported
                                                                        })?;
        Ok(Self { inner,
                  irq_wait : false })
    }

    /// 扫描内存映射 PCI CAM/ECAM 窗口中的 bus 0，返回首个 VirtIO 块设备。
    ///
    /// # Safety
    ///
    /// `config_base` must be directly accessible by the kernel and cover the requested PCI
    /// 配置窗口。
    pub unsafe fn probe_first_from_config(config_base : usize,
                                          cam : Cam,
                                          bar_allocator : &mut VirtioPciBarAllocator)
                                          -> DriverResult<Option<(Self, VirtioPciProbeInfo)>> {
        let cam = unsafe { MmioCam::new(config_base as *mut u8, cam) };
        let mut root = PciRoot::new(cam);
        let candidate = common::virtio_pci::candidates(&root, VirtioDeviceType::Block).next();
        let Some(info) = candidate else {
            return Ok(None);
        };
        let device = Self::from_pci_root(&mut root,
                                         info.location(),
                                         bar_allocator)?;
        Ok(Some((device, info)))
    }

    /// 扫描 ECAM 窗口中的 bus 0，返回首个 VirtIO 块设备。
    ///
    /// # Safety
    ///
    /// `ecam_base` must be directly accessible by the kernel and cover a PCIe ECAM region.
    pub unsafe fn probe_first_from_ecam(ecam_base : usize,
                                        bar_allocator : &mut VirtioPciBarAllocator)
                                        -> DriverResult<Option<(Self, VirtioPciProbeInfo)>> {
        unsafe { Self::probe_first_from_config(ecam_base, Cam::Ecam, bar_allocator) }
    }

    /// 扫描传统内存映射 CAM 窗口中的 bus 0，返回首个 VirtIO 块设备。
    ///
    /// # Safety
    ///
    /// `cam_base` must be directly accessible by the kernel and cover a PCI CAM region.
    pub unsafe fn probe_first_from_mmio_cam(cam_base : usize,
                                            bar_allocator : &mut VirtioPciBarAllocator)
                                            -> DriverResult<Option<(Self, VirtioPciProbeInfo)>>
    {
        unsafe { Self::probe_first_from_config(cam_base, Cam::MmioCam, bar_allocator) }
    }
}

impl BlockDevice for VirtioPciBlkDevice {
    fn total_blocks(&self) -> Option<u64> {
        Some(self.inner
                 .capacity())
    }

    fn read_blocks(&mut self, start_block : Lba, buf : &mut [u8]) -> DriverResult<()> {
        self.check_request_range(start_block, buf.len())?;
        let start = usize::try_from(start_block.0).map_err(|_| DriverError::InvalidParam)?;
        common::block_io::read(&mut self.inner,
                               start,
                               buf,
                               self.irq_wait).map_err(|_| DriverError::IoError)
    }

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
