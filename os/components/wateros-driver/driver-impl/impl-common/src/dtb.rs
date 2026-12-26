//! DTB 访问与节点解析原语。
//!
//! DTB 物理指针由 platform 唯一持有（见 `wateros-platform::init_when_boot`），
//! 本模块只提供按指针解析的只读助手；设备探测与注册等 transport 相关逻辑不在
//! 此处。

use alloc::{string::String, vec::Vec};

use api_v0::{DriverError, DriverResult, IrqLine, MmioRegion};
use fdt::Fdt;

// `unsafe`：`dtb_pa` 指向的 DTB 在内核存活期内常驻且布局合法；返回的 `Fdt` 仅用于只读扫描。
pub fn read_fdt(dtb_pa: usize) -> DriverResult<Fdt<'static>> {
    if dtb_pa == 0 {
        return Err(DriverError::NotFound);
    }
    let fdt = unsafe { Fdt::from_ptr(dtb_pa as *const u8) }.map_err(|_| DriverError::InvalidDtb)?;
    Ok(fdt)
}

/// 从字节偏移读取大端属性，支持非对齐切片。短属性和偏移溢出均返回 `None`。
pub fn read_be_u32(raw: &[u8], offset: usize) -> Option<u32> {
    let bytes = raw.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// 取节点 `reg` 的第一段作为 MMIO 窗口；多段设备当前仅使用首段。
pub fn first_mmio_region(node: fdt::node::FdtNode<'_, '_>) -> Option<MmioRegion> {
    let mut regions = node.reg()?;
    let region = regions.next()?;
    let base = region.starting_address as usize;
    let size = region.size?;
    if size == 0 {
        return None;
    }
    Some(MmioRegion { base, size })
}

/// 仅覆盖「单 cell 中断号 + 可选 interrupt-parent」形态；PLIC/GPIO 复用等复杂描述返回 `None` 而非误解析。
pub fn parse_irq(node: &fdt::node::FdtNode<'_, '_>) -> Option<IrqLine> {
    let irq = node.property("interrupts")?.value;
    // This helper supports one PLIC source cell only; never silently bind a multi-cell specifier.
    if irq.len() != 4 {
        return None;
    }
    let irq_num = read_be_u32(irq, 0)?;
    let parent = node
        .property("interrupt-parent")
        .and_then(|p| read_be_u32(p.value, 0));
    Some(IrqLine {
        irq: irq_num,
        parent,
    })
}

/// `compatible` 为以 `NUL` 分隔的 C 字符串序列；非法 UTF-8 片段丢弃。
pub fn compatible_list(node: &fdt::node::FdtNode<'_, '_>) -> Vec<String> {
    let mut list = Vec::new();
    let Some(raw) = node.property("compatible").map(|p| p.value) else {
        return list;
    };
    for item in raw.split(|b| *b == 0) {
        if item.is_empty() {
            continue;
        }
        if let Ok(text) = core::str::from_utf8(item) {
            list.push(String::from(text));
        }
    }
    list
}

/// 与 `virtio,mmio` 字符串精确一致才视为 virtio-mmio 节点。
pub fn is_virtio_mmio_compatible(compatibles: &[String]) -> bool {
    compatibles.iter().any(|c| c.as_str() == "virtio,mmio")
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use super::{is_virtio_mmio_compatible, read_be_u32};

    #[test]
    fn reads_big_endian_u32_at_offset() {
        let raw = [0x12, 0x34, 0x56, 0x78, 0x9A];
        assert_eq!(read_be_u32(&raw, 0), Some(0x1234_5678));
        assert_eq!(read_be_u32(&raw, 1), Some(0x3456_789A));
        assert_eq!(read_be_u32(&raw, 2), None);
        assert_eq!(read_be_u32(&raw, usize::MAX), None);
    }

    #[test]
    fn matches_virtio_mmio_compatible_exactly() {
        let compatibles = alloc::vec![String::from("virtio,mmio"),
                                      String::from("other")];
        assert!(is_virtio_mmio_compatible(&compatibles));
        let unrelated = alloc::vec![String::from("riscv,uart0")];
        assert!(!is_virtio_mmio_compatible(&unrelated));
    }
}
