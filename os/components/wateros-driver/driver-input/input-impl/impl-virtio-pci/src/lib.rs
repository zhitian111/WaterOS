//! LoongArch QEMU VirtIO-PCI 输入设备实现。

#![no_std]
extern crate alloc;

use alloc::{string::String, vec::Vec};
use api_v0::{
    AbsoluteAxis, DriverError, DriverResult, InputDevice, InputDeviceInfo, InputDeviceKind,
    RawInputEvent,
};
use virtio_drivers::device::input::VirtIOInput;
use virtio_drivers::transport::pci::bus::{
    Cam, ConfigurationAccess, DeviceFunction, MmioCam, PciRoot,
};
use virtio_drivers::transport::pci::PciTransport;
use virtio_drivers::transport::DeviceType as VirtioDeviceType;
use virtio_drivers::Hal;

pub use common::virtio_pci::{
    BarAllocator as VirtioInputPciBarAllocator, ProbeInfo as VirtioInputPciProbeInfo,
};

use common::virtio_hal::VirtioHal;

pub struct VirtioInputPciDevice {
    inner : VirtIOInput<VirtioHal, PciTransport>,
    info : InputDeviceInfo,
}

impl VirtioInputPciDevice {
    fn from_root<C : ConfigurationAccess>(root : &mut PciRoot<C>,
                                          df : DeviceFunction,
                                          allocator : &mut VirtioInputPciBarAllocator)
                                          -> DriverResult<Self> {
        let transport = common::virtio_pci::configure(root, df, allocator)?;
        let mut inner =
            VirtIOInput::<VirtioHal, PciTransport>::new(transport).map_err(|_| {
                                                                      DriverError::Unsupported
                                                                  })?;
        let info = query_info(&mut inner);
        Ok(Self { inner, info })
    }

    /// 扫描并初始化 bus 0 上全部 VirtIO input 设备。
    ///
    /// # Safety
    /// `config_base` 必须指向内核可访问的 PCIe ECAM。
    pub unsafe fn probe_all_from_ecam(config_base : usize,
                                      allocator : &mut VirtioInputPciBarAllocator)
                                      -> DriverResult<Vec<(Self, VirtioInputPciProbeInfo)>> {
        let cam = unsafe { MmioCam::new(config_base as *mut u8, Cam::Ecam) };
        let mut root = PciRoot::new(cam);
        let candidates : Vec<_> =
            common::virtio_pci::candidates(&root, VirtioDeviceType::Input).collect();
        let mut result = Vec::new();
        for info in candidates {
            let device = Self::from_root(&mut root, info.location(), allocator)?;
            result.push((device, info));
        }
        Ok(result)
    }
}

impl InputDevice for VirtioInputPciDevice {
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
