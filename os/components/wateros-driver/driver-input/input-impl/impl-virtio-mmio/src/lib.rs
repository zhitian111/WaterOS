//! VirtIO-MMIO 键盘/鼠标/平板实现。

#![no_std]
extern crate alloc;

use alloc::string::String;
use api_v0::{
    AbsoluteAxis, DriverError, DriverResult, InputDevice, InputDeviceInfo, InputDeviceKind,
    RawInputEvent,
};
use core::ptr::NonNull;
use driver_api::MmioRegion;
use virtio_drivers::device::input::VirtIOInput;
use virtio_drivers::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers::Hal;

use common::virtio_hal::VirtioHal;

pub struct VirtioInputMmioDevice {
    /// 已完成握手的 VirtIO 输入传输与队列状态。
    inner : VirtIOInput<VirtioHal, MmioTransport<'static>>,
    /// 初始化时读取的稳定设备元数据。
    info : InputDeviceInfo,
}

impl VirtioInputMmioDevice {
    pub fn from_mmio(mmio : MmioRegion) -> DriverResult<Self> {
        // 空基址或 transport 握手失败均拒绝初始化，避免读取非法 MMIO。
        let header = NonNull::new(mmio.base as *mut VirtIOHeader).ok_or(DriverError::InvalidParam)?;
        let transport =
            unsafe { MmioTransport::new(header, mmio.size) }.map_err(|_| DriverError::Unsupported)?;
        let mut inner =
            VirtIOInput::<VirtioHal, MmioTransport>::new(transport).map_err(|_| {
                                                                       DriverError::Unsupported
                                                                   })?;
        let info = query_info(&mut inner);
        Ok(Self { inner, info })
    }
}

impl InputDevice for VirtioInputMmioDevice {
    fn info(&self) -> &InputDeviceInfo { &self.info }

    fn pop_event(&mut self) -> DriverResult<Option<RawInputEvent>> {
        Ok(self.inner
               .pop_pending_event()
               .map(|event| RawInputEvent { event_type : event.event_type,
                                            code : event.code,
                                            value : event.value as i32 }))
    }
}

fn query_info<H : Hal, T : virtio_drivers::transport::Transport>(inner : &mut VirtIOInput<H, T>)
                                                                 -> InputDeviceInfo {
    let name = inner.name()
                    .map(|name| String::from(name.trim_end_matches('\0')))
                    .unwrap_or_else(|_| String::from("VirtIO input"));
    let lower = name.to_ascii_lowercase();
    let has_relative = inner.ev_bits(2)
                            .is_ok_and(|bits| {
                                bits.iter()
                                    .any(|byte| *byte != 0)
                            });
    let has_absolute = inner.ev_bits(3)
                            .is_ok_and(|bits| {
                                bits.iter()
                                    .any(|byte| *byte != 0)
                            });
    let kind = if lower.contains("keyboard") {
        InputDeviceKind::Keyboard
    } else if has_relative || has_absolute || lower.contains("tablet") || lower.contains("mouse") {
        InputDeviceKind::Pointer
    } else {
        InputDeviceKind::Unknown
    };
    let mut axis = |axis| {
        inner.abs_info(axis)
             .ok()
             .map(|info| AbsoluteAxis { minimum : info.min as i32,
                                        maximum : info.max as i32 })
    };
    let absolute_x = if has_absolute { axis(0) } else { None };
    let absolute_y = if has_absolute { axis(1) } else { None };
    InputDeviceInfo { name,
                      kind,
                      absolute_x,
                      absolute_y }
}
