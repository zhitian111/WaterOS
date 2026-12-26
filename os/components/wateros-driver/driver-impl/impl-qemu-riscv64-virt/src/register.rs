//! RISC-V virt 负责 DTB 设备归属、MMIO 构造和 PLIC source 接线。
//! 已完成构造的设备统一经 machine::publish 发布。

use alloc::{string::String, vec::Vec};
use api_v0::{DeviceInfo, DeviceType, DriverError, DriverResult, MmioRegion};
use common::{dtb, irq};

use crate::{enumerate, machine::publish, uart};

/// 只使用本轮 DTB 快照。未绑定的 VirtIO 节点交给 devfs 诊断。
pub(crate) fn register_devices() -> DriverResult<Vec<String>> {
    enumerate::scan_device_info()?;
    enumerate::with_device_infos(|infos| {
        register_uarts(infos);
        let mut unbound = Vec::new();
        for info in infos {
            if !dtb::is_virtio_mmio_compatible(&info.compatibles) {
                continue;
            }
            if let Err(error) = bind_virtio(info) {
                if info.device_type == DeviceType::Unknown {
                    log::info!("[driver] unbound virtio-mmio node={}",
                               info.node_name);
                } else {
                    log::warn!("[driver] virtio-mmio node={} type={:?} probe failed: {error:?}",
                               info.node_name,
                               info.device_type);
                }
                unbound.push(enumerate::sys_dev_path_for_dtb_node(&info.node_name));
            }
        }
        Ok(unbound)
    })
}

fn bind_virtio(info : &DeviceInfo) -> DriverResult<()> {
    let mmio = info.mmio
                   .ok_or(DriverError::InvalidParam)?;
    let compat = &info.compatibles;
    let kind = info.device_type;
    let location = info.node_name
                       .as_str();
    match kind {
        DeviceType::Block if block::block_subsystem_claims_device(compat, kind) => {
            let mut dev = block::VirtioBlkDevice::from_mmio(mmio)?;
            if register_irq(info, mmio, irq::BLOCK) {
                dev.enable_irq_wait();
            }
            publish::block(dev, location);
        }
        DeviceType::Network if network::network_subsystem_claims_device(compat, kind) => {
            let dev = network::VirtioNetDevice::from_mmio(mmio)?;
            register_irq(info, mmio, irq::NETWORK);
            publish::network(dev, location);
        }
        #[cfg(feature = "display")]
        DeviceType::Display if display::display_subsystem_claims_device(compat, kind) => {
            let dev = display::VirtioGpuMmioDevice::from_mmio(mmio)?;
            register_irq(info, mmio, irq::DISPLAY);
            publish::display(dev, location);
        }
        #[cfg(feature = "input")]
        DeviceType::Input if input::input_subsystem_claims_device(compat, kind) => {
            let dev = input::VirtioInputMmioDevice::from_mmio(mmio)?;
            register_irq(info, mmio, irq::INPUT);
            publish::input(dev, location);
        }
        _ => return Err(DriverError::Unsupported),
    }
    Ok(())
}

fn register_uarts(infos : &[DeviceInfo]) {
    let mut found = false;
    for info in infos {
        if !character::character_subsystem_claims_device(&info.compatibles, info.device_type) {
            continue;
        }
        let Some(mmio) = info.mmio
                             .filter(|m| enumerate::valid_window(*m, 8))
        else {
            log::warn!("[driver] invalid UART window: {}",
                       info.node_name);
            continue;
        };
        let index = uart::register_uart_character_device(mmio.base);
        found = true;
        if let Some(line) = info.irq {
            // 此节点是已初始化的 Byte16550，寄存器窗口在内核整个生命周期保持映射。
            if let Err(error) = unsafe { irq::register_uart(line.irq, mmio.base) } {
                log::warn!("[driver] UART IRQ {} registration failed: {error:?}",
                           line.irq);
            }
        }
        log::info!("[driver] registered UART #{index} base={:#x}",
                   mmio.base);
    }
    if !found {
        let index = uart::register_uart_character_device(uart::QEMU_VIRT_UART0_BASE);
        log::info!("[driver] registered fallback UART #{index}");
    }
}

fn register_irq(info : &DeviceInfo, mmio : MmioRegion, event : u32) -> bool {
    let Some(line) = info.irq else {
        return false;
    };
    if mmio.size < 0x68 {
        return false;
    }
    // DTB 区间已校验，设备已初始化且寄存器常驻，含 offset 0x64 的 ACK 字。
    match unsafe { irq::register_mmio(line.irq, mmio.base, event) } {
        Ok(()) => {
            log::info!("[driver] IRQ {} registered for {}",
                       line.irq,
                       info.node_name);
            true
        }
        Err(error) => {
            log::warn!("[driver] IRQ {} registration failed: {error:?}",
                       line.irq);
            false
        }
    }
}
