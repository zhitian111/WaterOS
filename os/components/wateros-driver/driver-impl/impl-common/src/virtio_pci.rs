//! VirtIO PCI 设备共用的枚举、BAR 分配与 transport 接线。
//! 平台给出 ECAM 和整个可用 MMIO 窗口。同一总线上的所有设备顺序使用同一分配器。

use api_v0::{DriverError, DriverResult};
use virtio_drivers::transport::pci::bus::{
    BarInfo, Command, ConfigurationAccess, DeviceFunction, MemoryBarType, PciRoot,
};
use virtio_drivers::transport::pci::{self, PciTransport};
use virtio_drivers::transport::DeviceType;

use crate::virtio_hal::VirtioHal;

/// PCI function 的总线地址和设备标识，供 IRQ 接线与诊断使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeInfo {
    pub bus : u8,
    pub device : u8,
    pub function : u8,
    pub vendor_id : u16,
    pub device_id : u16,
}

impl ProbeInfo {
    pub fn location(&self) -> DeviceFunction {
        DeviceFunction { bus : self.bus,
                         device : self.device,
                         function : self.function }
    }
}

/// 只读枚举根总线，返回指定 VirtIO 类型的候选项。是否取首项由设备驱动决定。
pub fn candidates<C : ConfigurationAccess>(root : &PciRoot<C>,
                                           kind : DeviceType)
                                           -> impl Iterator<Item = ProbeInfo> + '_ {
    root.enumerate_bus(0)
        .filter_map(move |(df, info)| {
            (pci::virtio_device_type(&info) == Some(kind)).then_some(ProbeInfo { bus : df.bus,
                                   device : df.device,
                                   function : df.function,
                                   vendor_id : info.vendor_id,
                                   device_id : info.device_id })
        })
}

/// 从半开物理区间分配 PCI 内存 BAR。每次提交整个 function 的布局，失败不推进游标。
#[derive(Debug)]
pub struct BarAllocator {
    next : u64,
    end : u64,
}

impl BarAllocator {
    /// `[start, end)` 必须属于当前总线可映射的 MMIO 窗口，不能与其它分配器重叠。
    pub const fn new(start : u64, end : u64) -> Self { Self { next : start, end } }

    fn plan(&mut self, bars : &[Option<BarInfo>; 6]) -> DriverResult<[Option<u64>; 6]> {
        let mut next = self.next;
        let mut addresses = [None; 6];
        for (index, bar) in bars.iter()
                                .enumerate()
        {
            let Some(BarInfo::Memory { address_type, size, .. }) = bar else {
                continue;
            };
            if *address_type == MemoryBarType::Below1MiB || *size == 0 {
                return Err(DriverError::Unsupported);
            }
            if *address_type == MemoryBarType::Width64 &&
               (index + 1 >= bars.len() || bars[index + 1].is_some())
            {
                return Err(DriverError::InvalidParam);
            }
            let align = size.checked_next_power_of_two()
                            .ok_or(DriverError::Unsupported)?
                            .max(16);
            let start = next.checked_add(align - 1)
                            .ok_or(DriverError::Unsupported)? &
                        !(align - 1);
            next = start.checked_add(*size)
                        .ok_or(DriverError::Unsupported)?;
            if next > self.end || (*address_type == MemoryBarType::Width32 && next > 1 << 32) {
                return Err(DriverError::Unsupported);
            }
            addresses[index] = Some(start);
        }
        self.next = next;
        Ok(addresses)
    }
}

/// 先校验所有内存 BAR，再写入配置并开启总线主控。I/O BAR 保持原样。
/// 一旦向硬件写入地址，即使 transport 握手失败也不再分配这段空间。
pub fn configure<C : ConfigurationAccess>(root : &mut PciRoot<C>,
                                          df : DeviceFunction,
                                          allocator : &mut BarAllocator)
                                          -> DriverResult<PciTransport> {
    let bars = root.bars(df)
                   .map_err(|_| DriverError::Unsupported)?;
    let addresses = allocator.plan(&bars)?;
    for (index, address) in addresses.into_iter()
                                     .enumerate()
    {
        let Some(address) = address else {
            continue;
        };
        let Some(BarInfo::Memory { address_type, size, .. }) = &bars[index] else {
            continue;
        };
        if *address_type == MemoryBarType::Width64 {
            root.set_bar_64(df, index as u8, address);
        } else {
            root.set_bar_32(df, index as u8, address as u32);
        }
        log::info!("[driver][pci] {df} BAR{index} base={address:#x} size={size:#x}");
    }
    let (_, command) = root.get_status_command(df);
    root.set_command(df,
                     command | Command::MEMORY_SPACE | Command::BUS_MASTER);
    PciTransport::new::<VirtioHal, C>(root, df).map_err(|_| DriverError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(address_type : MemoryBarType, size : u64) -> Option<BarInfo> {
        Some(BarInfo::Memory { address_type,
                               size,
                               address : 0,
                               prefetchable : false })
    }

    #[test]
    fn mixed_functions_share_one_aligned_window() {
        let mut pool = BarAllocator::new(0x1001, 0x5000);
        let mut bars = [const { None }; 6];
        bars[0] = memory(MemoryBarType::Width32, 0x100);
        bars[1] = Some(BarInfo::IO { address : 0,
                                     size : 32 });
        bars[4] = memory(MemoryBarType::Width64, 0x1000);
        let first = pool.plan(&bars)
                        .expect("mixed bars");
        assert_eq!(first[0], Some(0x1100));
        assert_eq!(first[1], None);
        assert_eq!(first[4], Some(0x2000));
        assert_eq!(first[5], None);
        let second = pool.plan(&bars)
                         .expect("next function");
        assert_eq!(second[0], Some(0x3000));
        assert_eq!(second[4], Some(0x4000));
        assert!(pool.plan(&bars)
                    .is_err());
    }

    #[test]
    fn rejected_function_never_consumes_space() {
        let mut pool = BarAllocator::new(0x1000, 0x3000);
        for (kind, size) in [(MemoryBarType::Below1MiB, 0x100),
                             (MemoryBarType::Width64, 0),
                             (MemoryBarType::Width64, u64::MAX),
                             (MemoryBarType::Width32, 0x4000)]
        {
            let mut bars = [const { None }; 6];
            bars[0] = memory(MemoryBarType::Width32, 0x1000);
            bars[2] = memory(kind, size);
            assert!(pool.plan(&bars)
                        .is_err());
            assert_eq!(pool.next, 0x1000);
        }
        let mut too_high = BarAllocator::new(1 << 32, u64::MAX);
        let mut bars = [const { None }; 6];
        bars[0] = memory(MemoryBarType::Width32, 0x1000);
        assert!(too_high.plan(&bars)
                        .is_err());
        bars[0] = memory(MemoryBarType::Width64, 0x1000);
        assert_eq!(too_high.plan(&bars)
                           .expect("64-bit BAR")[0],
                   Some(1 << 32));
    }
}
