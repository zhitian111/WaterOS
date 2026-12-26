//! LoongArch virt 负责 PCI ECAM 探测和 INTx 接线。整个总线共用一份 BAR 窗口。

use alloc::{string::String, vec::Vec};
use api_v0::DriverResult;
use common::{irq, pci_irq, virtio_pci::ProbeInfo};

use crate::{enumerate, machine::publish, uart};

pub(crate) fn register_devices() -> DriverResult<Vec<String>> {
    uart::init_default_virt_uart();
    let base = enumerate::find_config_base();
    let mut bars = enumerate::bar_window();
    log::info!("[driver-la] PCI config base = {base:#x}");

    if let Some((mut dev, info)) = optional_device("block",
                                                   enumerate::probe_virtio_blk_pci(base, &mut bars))
    {
        if register_irq(base, info, irq::BLOCK) {
            dev.enable_irq_wait();
        }
        publish::block(dev, info.location());
    }
    if let Some((dev, info)) = optional_device("network",
                                               enumerate::probe_virtio_net_pci(base, &mut bars))
    {
        register_irq(base, info, irq::NETWORK);
        publish::network(dev, info.location());
    }
    #[cfg(feature = "display")]
    if let Some((dev, info)) = optional_device("display",
                                               enumerate::probe_virtio_gpu_pci(base, &mut bars))
    {
        register_irq(base, info, irq::DISPLAY);
        publish::display(dev, info.location());
    }
    #[cfg(feature = "input")]
    match enumerate::probe_virtio_input_pci(base, &mut bars) {
        Ok(devices) => {
            for (dev, info) in devices {
                register_irq(base, info, irq::INPUT);
                publish::input(dev, info.location());
            }
        }
        Err(error) => log::warn!("[driver-la] PCI input probe failed: {error:?}"),
    }

    uart::register_uart_character_device();
    // 本板使用已完成初始化、DLAB 已清零的常驻 Byte16550 窗口。
    if let Err(error) = unsafe { irq::register_uart(2, uart::QEMU_LOONGARCH64_UART16550_BASE) } {
        log::warn!("[driver-la] UART IRQ registration failed: {error:?}");
    }
    Ok(Vec::new())
}

fn optional_device<T>(kind : &str, result : DriverResult<Option<T>>) -> Option<T> {
    match result {
        Ok(Some(device)) => Some(device),
        Ok(None) => {
            log::info!("[driver-la] no PCI {kind} device on bus 0");
            None
        }
        Err(error) => {
            log::warn!("[driver-la] PCI {kind} probe failed: {error:?}");
            None
        }
    }
}

/// QEMU virt 根总线按 device 和 INTA..INTD 轮转到 PCH pin 16..19。
fn register_irq(config_base : usize, info : ProbeInfo, event : u32) -> bool {
    let df = info.location();
    // 设备已完成 BAR 配置。ECAM、ISR 和设备均由内核持有至关机。
    let result = unsafe { pci_irq::find_isr(config_base, df) }.and_then(|(isr, pin)| {
                     let line = 16 + ((df.device as u32 + pin as u32 - 1) & 3);
                     // 先发布 ISR 地址，再在对应的 function 上启用 INTx。
                     unsafe {
                         irq::register_pci(line, isr, event)?;
                         pci_irq::enable_intx(config_base, df);
                     }
                     log::info!("[driver-la] PCI {df} INT{pin} -> IRQ {line}");
                     Ok(())
                 });
    if let Err(error) = result {
        log::warn!("[driver-la] PCI {df} IRQ registration failed: {error:?}");
    }
    result.is_ok()
}
