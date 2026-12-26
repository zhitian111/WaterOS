//! VirtIO 网络设备（PCI transport）实现，用于 QEMU LoongArch64 `virtio-net-pci`。

#![no_std]
extern crate alloc;

use api_v0::{DriverError, DriverResult, NetworkDevice, DEFAULT_MTU};
use virtio_drivers::device::net::VirtIONet;
use virtio_drivers::transport::pci::bus::{
    Cam, ConfigurationAccess, DeviceFunction, MmioCam, PciRoot,
};
use virtio_drivers::transport::pci::PciTransport;
use virtio_drivers::transport::DeviceType as VirtioDeviceType;
use virtio_drivers::PAGE_SIZE;

const _ : () = assert!(PAGE_SIZE == mm_api::addr::PAGE_SIZE);

/// 接收缓冲区大小（含 virtio net header）；须不小于以太网 MTU + virtio header。
const RX_BUF_LEN : usize = 2048;

pub use common::virtio_pci::{
    BarAllocator as VirtioNetPciBarAllocator, ProbeInfo as VirtioNetPciProbeInfo,
};

use common::virtio_hal::VirtioHal;

pub struct VirtioPciNetDevice {
    /// 已完成 PCI 握手的 VirtIO 网络传输与队列状态。
    inner : VirtIONet<VirtioHal, PciTransport, 32>,
}

impl VirtioPciNetDevice {
    pub fn from_pci_root<C : ConfigurationAccess>(root : &mut PciRoot<C>,
                                                  device_function : DeviceFunction,
                                                  bar_allocator : &mut VirtioNetPciBarAllocator)
                                                  -> DriverResult<Self> {
        let transport = common::virtio_pci::configure(root, device_function, bar_allocator)?;
        let mut inner = VirtIONet::<VirtioHal, PciTransport, 32>::new(transport, RX_BUF_LEN)
            .map_err(|_| DriverError::Unsupported)?;
        inner.enable_interrupts();
        Ok(Self { inner })
    }

    /// # Safety
    ///
    /// `config_base` must be directly accessible by the kernel and cover the requested PCI
    /// 配置窗口。
    pub unsafe fn probe_first_from_config(
        config_base : usize,
        cam : Cam,
        bar_allocator : &mut VirtioNetPciBarAllocator)
        -> DriverResult<Option<(Self, VirtioNetPciProbeInfo)>> {
        let cam = unsafe { MmioCam::new(config_base as *mut u8, cam) };
        let mut root = PciRoot::new(cam);
        let candidate = common::virtio_pci::candidates(&root, VirtioDeviceType::Network).next();
        let Some(info) = candidate else {
            return Ok(None);
        };
        let device = Self::from_pci_root(&mut root,
                                         info.location(),
                                         bar_allocator)?;
        Ok(Some((device, info)))
    }

    /// # Safety
    ///
    /// `ecam_base` must be directly accessible by the kernel and cover a PCIe ECAM region.
    pub unsafe fn probe_first_from_ecam(ecam_base : usize,
                                        bar_allocator : &mut VirtioNetPciBarAllocator)
                                        -> DriverResult<Option<(Self, VirtioNetPciProbeInfo)>> {
        unsafe { Self::probe_first_from_config(ecam_base, Cam::Ecam, bar_allocator) }
    }
}

impl NetworkDevice for VirtioPciNetDevice {
    fn mac_address(&self) -> [u8; 6] {
        self.inner
            .mac_address()
    }

    fn mtu(&self) -> usize { DEFAULT_MTU }

    fn is_link_up(&self) -> bool {
        self.inner
            .can_recv() ||
        self.inner
            .can_send()
    }

    fn send(&mut self, buf : &[u8]) -> DriverResult<()> {
        let tx_buf = virtio_drivers::device::net::TxBuffer::from(buf);
        self.inner
            .send(tx_buf)
            .map_err(|_| DriverError::IoError)
    }

    fn receive(&mut self, buf : &mut [u8]) -> DriverResult<usize> {
        match self.inner.receive() {
            Ok(rx_buf) => {
                let packet = rx_buf.packet();
                if packet.len() > buf.len() {
                    // 先将过大的帧交还接收队列，再报告调用者缓冲区不足。
                    if let Err(e) = self.inner
                                        .recycle_rx_buffer(rx_buf)
                    {
                        logging::warn!("[virtio-pci-net] recycle_rx_buffer failed: {:?}",
                                       e);
                    }
                    return Err(DriverError::InvalidParam);
                }
                let len = packet.len()
                                .min(buf.len());
                buf[..len].copy_from_slice(&packet[..len]);
                let packet_len = rx_buf.packet_len();
                if let Err(e) = self.inner
                                    .recycle_rx_buffer(rx_buf)
                {
                    logging::warn!("[virtio-pci-net] recycle_rx_buffer failed: {:?}",
                                   e);
                }
                Ok(packet_len.min(buf.len()))
            }
            Err(virtio_drivers::Error::NotReady) => Ok(0),
            Err(_) => Err(DriverError::IoError),
        }
    }
}
