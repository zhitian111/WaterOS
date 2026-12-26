//! DTB 设备表扫描与平台设备探测（transport: virtio-mmio）。

use alloc::{string::String, sync::Arc, vec::Vec};

use api_v0::{DeviceInfo, DeviceType, DriverError, DriverResult, MmioRegion};
use character::is_uart_compatible;
use common::dtb;
use spin::Mutex;

/// 最近一次 [`scan_device_info`] 填充的节点摘要表；供注册与诊断只读访问。
static DEVICE_INFOS : Mutex<Option<Arc<[DeviceInfo]>>> = Mutex::new(None);

/// 这里只接受内核已恒等映射的 QEMU virt 外设窗口。RTC 用独立映射。
pub(crate) fn valid_window(region : MmioRegion, minimum : usize) -> bool {
    use wateros_base_config::mm::{QEMU_VIRT_MMIO_PHYS_END, QEMU_VIRT_MMIO_PHYS_START};
    region.base >= QEMU_VIRT_MMIO_PHYS_START &&
    region.size >= minimum &&
    region.base
          .checked_add(region.size)
          .is_some_and(|end| end <= QEMU_VIRT_MMIO_PHYS_END)
}

// `word_offset` 为 u32 字偏移，与 VirtIO-MMIO 寄存器布局一致；访问须落在已映射的物理窗口内。
fn mmio_read32(base : usize, word_offset : usize) -> u32 {
    // 仅对 DTB 已声明窗口做 volatile 读取；偏移单位是 32 位寄存器字。
    let ptr = (base as *const u32).wrapping_add(word_offset);
    unsafe { core::ptr::read_volatile(ptr) }
}

// 魔数 0x74726976 即小端 "virt"；device id 遵循 VirtIO 规范（2=block，1=network）。
fn probe_virtio_device_type(mmio : MmioRegion) -> DeviceType {
    if !valid_window(mmio, 12) ||
       !mmio.base
            .is_multiple_of(4)
    {
        log::warn!("[driver] invalid virtio-mmio window: {mmio:?}");
        return DeviceType::Unknown;
    }
    let magic = mmio_read32(mmio.base, 0);
    let device_id = mmio_read32(mmio.base, 2);
    log::info!("[driver] virtio-mmio {mmio:?} magic={magic:#x} device_id={device_id}");
    if magic != 0x74726976 {
        return DeviceType::Unknown;
    }
    match device_id {
        2 => DeviceType::Block,
        1 => DeviceType::Network,
        16 => DeviceType::Display,
        18 => DeviceType::Input,
        _ => DeviceType::Unknown,
    }
}

/// 生成 devfs 侧稳定路径片段；将 `@`/`/` 替换为 `_` 避免路径分隔歧义。
pub(crate) fn sys_dev_path_for_dtb_node(node_name : &str) -> String {
    let safe = node_name.replace('@', "_")
                        .replace('/', "_");
    alloc::format!("/dev/sys/{}", safe)
}

/// 遍历 DTB 并一次发布完整快照。枚举、日志和 MMIO 访问不持快照锁。
pub fn scan_device_info() -> DriverResult<usize> {
    let fdt = dtb::read_fdt(platform::dtb_pa())?;
    let mut devices = Vec::new();
    for node in fdt.all_nodes() {
        let compatibles = dtb::compatible_list(&node);
        let Some(compatible) = compatibles.first()
                                          .cloned()
        else {
            continue;
        };
        let mmio = dtb::first_mmio_region(node);
        let device_type = if dtb::is_virtio_mmio_compatible(&compatibles) {
            mmio.map(probe_virtio_device_type)
                .unwrap_or(DeviceType::Unknown)
        } else if is_uart_compatible(&compatibles) {
            DeviceType::Character
        } else {
            DeviceType::Unknown
        };
        devices.push(DeviceInfo { node_name : String::from(node.name),
                                  compatible,
                                  compatibles,
                                  device_type,
                                  mmio,
                                  irq : dtb::parse_irq(&node) });
    }
    let count = devices.len();
    let snapshot = Arc::from(devices);
    *DEVICE_INFOS.lock() = Some(snapshot);
    Ok(count)
}

/// 复制快照引用后释放锁，回调可安全构造 transport。
pub fn with_device_infos<R>(f : impl FnOnce(&[DeviceInfo]) -> R) -> R {
    let infos = DEVICE_INFOS.lock()
                            .clone();
    f(infos.as_deref()
           .unwrap_or_default())
}

/// 读取 QEMU virt 的 Goldfish RTC 当前 UTC 纳秒值。
///
/// 读取低 32 位会把同一时刻的高 32 位锁存到相邻寄存器，因此顺序必须是 low、high。
pub fn goldfish_rtc_realtime_ns() -> DriverResult<u64> {
    let rtc = with_device_infos(|infos| {
                  infos.iter()
                       .find(|info| {
                           info.compatibles
                               .iter()
                               .any(|compatible| compatible == "google,goldfish-rtc")
                       })
                       .and_then(|info| info.mmio)
                       .filter(|region| {
                           region.size >= 8 &&
                           region.base
                                 .is_multiple_of(4) &&
                           region.base
                                 .checked_add(8)
                                 .is_some()
                       })
              }).ok_or(DriverError::NotFound)?;
    let low = u64::from(mmio_read32(rtc.base, 0));
    let high = u64::from(mmio_read32(rtc.base, 1));
    let ns = (high << 32) | low;
    if ns == 0 {
        return Err(DriverError::IoError);
    }
    Ok(ns)
}
