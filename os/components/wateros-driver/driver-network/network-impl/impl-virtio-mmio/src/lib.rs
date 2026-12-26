//! VirtIO 网络设备（MMIO 传输）实现，供平台驱动在枚举到 `virtio,mmio` + network 设备后实例化。
//!
//! **DMA / HAL**：与块设备共用 linker 保留的固定 DMA pool 和 staging share/unshare 策略。

#![no_std]
extern crate alloc;
use core::ptr::NonNull;

use api_v0::{DriverError, DriverResult, NetworkDevice, DEFAULT_MTU};
use driver_api::MmioRegion;
use virtio_drivers::device::net::VirtIONet;
use virtio_drivers::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers::PAGE_SIZE;

const _ : () = assert!(PAGE_SIZE == mm_api::addr::PAGE_SIZE);

/// 接收缓冲区大小（含 virtio net header）；须不小于 `MIN_BUFFER_LEN`（1526）。
const RX_BUF_LEN : usize = 2048;

use common::virtio_hal::VirtioHal;

/// VirtIO-MMIO 上的网络设备（`virtio-net`）。
pub struct VirtioNetDevice {
    inner : VirtIONet<VirtioHal, MmioTransport<'static>, 32>,
}

impl VirtioNetDevice {
    /// 在给定 MMIO 窗口内探测并初始化 `virtio-net`；头指针或传输握手失败时映射为 [`DriverError`]。
    ///
    /// 调用前须完成内核页表、MMIO 和 DMA 池映射。
    pub fn from_mmio(mmio : MmioRegion) -> DriverResult<Self> {
        // 先拒绝空基址并检查 transport 握手；失败时不暴露半初始化网络队列。
        let header = NonNull::new(mmio.base as *mut VirtIOHeader).ok_or(DriverError::InvalidDtb)?;
        let transport =
            unsafe { MmioTransport::new(header, mmio.size) }.map_err(|_| DriverError::Unsupported)?;
        let mut inner = VirtIONet::<VirtioHal, MmioTransport, 32>::new(transport, RX_BUF_LEN)
            .map_err(|_| DriverError::Unsupported)?;
        inner.enable_interrupts();
        Ok(Self { inner })
    }
}

impl NetworkDevice for VirtioNetDevice {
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
                    // 缓冲区不足时先回收 DMA 接收缓冲，再返回 InvalidParam，避免队列泄漏。
                    if let Err(e) = self.inner
                                        .recycle_rx_buffer(rx_buf)
                    {
                        logging::warn!("[virtio-net] recycle_rx_buffer failed: {:?}",
                                       e);
                    }
                    return Err(DriverError::InvalidParam);
                }
                let len = packet.len()
                                .min(buf.len());
                buf[..len].copy_from_slice(&packet[..len]);
                let packet_len = rx_buf.packet_len();
                // 回收缓冲区到接收队列以便下次接收。
                if let Err(e) = self.inner
                                    .recycle_rx_buffer(rx_buf)
                {
                    logging::warn!("[virtio-net] recycle_rx_buffer failed: {:?}",
                                   e);
                }
                Ok(packet_len.min(buf.len()))
            }
            Err(virtio_drivers::Error::NotReady) => Ok(0),
            Err(_) => Err(DriverError::IoError),
        }
    }
}
