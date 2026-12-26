//! QEMU direct-kernel boot 在 DTB 之前的低 RAM 构造 EFI 系统表。
//! 通过固件传入的系统表地址和 Linux initrd GUID 读取归档，避免绑定到某版
//! QEMU 的 initrd 地址或 EFI 配置表项顺序。

use core::ops::Range;

// LINUX_EFI_INITRD_MEDIA_GUID，前三个整数按小端存放。
const INITRD_GUID : [u8; 16] = [0x27, 0xe4, 0x68, 0x55, 0xfc, 0x68, 0x3d, 0x4f,
                                0xac, 0x74, 0xca, 0x55, 0x52, 0x31, 0xcc, 0x68];

/// 返回启动时加载的 initrd 物理字节范围，未提供时为 `None`。
///
/// # Safety
/// 仅由 BSP 在启用分页前调用。QEMU 保证系统表至 DTB 之间为可读的低 RAM，
/// 固件不会再写入。返回地址还须按实际 RAM 和内核布局校验。
pub unsafe fn from_efi(system_table : usize) -> Result<Option<Range<usize>>, &'static str> {
    let end = crate::boot::DEVICE_TREE_PHYS_ADDR;
    if system_table == 0 || system_table >= end {
        return Ok(None);
    }
    // SAFETY: 上述启动契约保证这个半开区间已映射且在读取期间保持不变。
    let data = unsafe {
        core::slice::from_raw_parts(system_table as *const u8, end - system_table)
    };
    parse(system_table, data)
}

fn parse(base : usize, data : &[u8]) -> Result<Option<Range<usize>>, &'static str> {
    // 老版本固件的第三个启动参数未必是 EFI 系统表。
    if !data.starts_with(b"IBI SYST") {
        return Ok(None);
    }
    fn word(data : &[u8], offset : usize) -> Result<usize, &'static str> {
        let bytes = data.get(offset..).and_then(|rest| rest.first_chunk::<8>())
            .ok_or("truncated EFI initrd data")?;
        Ok(u64::from_le_bytes(*bytes) as usize)
    }
    let at = |pa : usize| {
        pa.checked_sub(base).and_then(|offset| data.get(offset..)).ok_or("bad EFI table address")
    };
    // EFI_SYSTEM_TABLE64 尾部为条目数、配置表指针。每项为 16 字节 GUID 和指针。
    let count = word(data, 104)?;
    if count == 0 {
        return Ok(None);
    }
    let entries = at(word(data, 112)?)?;
    if count > entries.len() / 24 {
        return Err("truncated EFI configuration table");
    }
    for entry in entries.chunks_exact(24).take(count) {
        if entry.starts_with(&INITRD_GUID) {
            let info = at(word(entry, 16)?)?;
            let start = word(info, 0)?;
            let len = word(info, 8)?;
            // 即使没有 -initrd，QEMU 也会发布空的 Linux initrd 表。
            if start == 0 && len == 0 {
                return Ok(None);
            }
            let end = start.checked_add(len).ok_or("EFI initrd range overflow")?;
            return Ok(Some(start..end));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_initrd_by_guid_and_checks_bounds() {
        let mut data = [0u8; 184];
        data[..8].copy_from_slice(b"IBI SYST");
        data[104..112].copy_from_slice(&2u64.to_le_bytes());
        data[112..120].copy_from_slice(&(0x200u64 + 120).to_le_bytes());
        data[144..160].copy_from_slice(&INITRD_GUID);
        data[160..168].copy_from_slice(&(0x200u64 + 168).to_le_bytes());
        assert_eq!(parse(0x200, &data), Ok(None));
        data[168..176].copy_from_slice(&0x8000_0000u64.to_le_bytes());
        data[176..184].copy_from_slice(&513u64.to_le_bytes());
        assert_eq!(parse(0x200, &data), Ok(Some(0x8000_0000..0x8000_0201)));
        assert!(parse(0x200, &data[..183]).is_err());
        data[176..184].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(parse(0x200, &data).is_err());
    }
}
