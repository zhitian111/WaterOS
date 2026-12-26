//! 外部 initrd 的启动期探测与只读发布。

use base::sync::BootOnceCell;
use core::ops::Range;

static ARCHIVE : BootOnceCell<&'static [u8]> = BootOnceCell::new();

/// BSP 在切换页表前调用。仅 QEMU 的 direct-kernel boot 已约定外部镜像来源。
#[cfg(any(feature = "qemu-riscv64-opensbi", feature = "qemu-loongarch64-virt"))]
pub(crate) fn probe(dtb_pa : usize, _efi : usize) -> Result<Option<Range<usize>>, &'static str> {
    unsafe extern "C" {
        static kernel_start : u8;
        static kernel_end : u8;
    }

    if dtb_pa == 0 {
        return Err("missing boot device tree");
    }
    // SAFETY: BSP 传入和平台 RAM 探测相同的常驻 DTB 地址，尚未启用分页。
    let fdt = unsafe { fdt::Fdt::from_ptr(dtb_pa as *const u8) }
        .map_err(|_| "invalid boot device tree")?;
    let from_dtb = fdt.find_node("/chosen").map(|node| {
        (node.property("linux,initrd-start"), node.property("linux,initrd-end"))
    });
    let range = match from_dtb {
        Some((Some(start), Some(end))) => {
            let start = start.as_usize().ok_or("invalid initrd-start")?;
            let end = end.as_usize().ok_or("invalid initrd-end")?;
            start..end
        }
        Some((None, None)) | None => {
            #[cfg(feature = "qemu-riscv64-opensbi")]
            return Ok(None);
            #[cfg(feature = "qemu-loongarch64-virt")]
            {
                // SAFETY: QEMU 启动参数 r6 由入口汇编原样传递，此时仍能读取低 RAM。
                let Some(range) = (unsafe { platform::active_impl::initrd::from_efi(_efi) })? else {
                    return Ok(None);
                };
                range
            }
        }
        _ => return Err("incomplete initrd range in /chosen"),
    };
    let ram = platform::memory::kernel_layout().ram;
    let dtb_end = dtb_pa.checked_add(fdt.total_size()).ok_or("DTB range overflow")?;
    let image_start = core::ptr::addr_of!(kernel_start) as usize;
    let image_end = core::ptr::addr_of!(kernel_end) as usize;
    if range.is_empty() || range.start < ram.start || range.end > ram.end ||
       range.len() > isize::MAX as usize {
        return Err("initrd outside mapped RAM");
    }
    if (range.start < image_end && image_start < range.end) ||
       (range.start < dtb_end && dtb_pa < range.end) {
        return Err("initrd overlaps kernel or DTB");
    }
    Ok(Some(range))
}

#[cfg(not(any(feature = "qemu-riscv64-opensbi", feature = "qemu-loongarch64-virt")))]
pub(crate) fn probe(_dtb_pa : usize, _efi : usize) -> Result<Option<Range<usize>>, &'static str> {
    Ok(None)
}

/// # Safety
/// 仅可发布 probe 校验过且 MM 已永久保留并恒等映射的只读归档。
pub(crate) unsafe fn publish(range : Range<usize>) {
    // SAFETY: 由调用者确保范围已恒等映射、不会被分配或修改，并已检查长度上界。
    let bytes = unsafe { core::slice::from_raw_parts(range.start as *const u8, range.len()) };
    ARCHIVE.init(bytes).expect("duplicate initrd publication");
    runtime::logging::info!("[boot] external initrd {:#x}..{:#x}", range.start, range.end);
}

/// 无外部 initrd 时由上层决定是否加载内嵌归档。
pub(crate) fn archive() -> Option<&'static [u8]> { ARCHIVE.get().copied() }
