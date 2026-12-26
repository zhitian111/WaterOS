//! 全局内核 LoongArch64 页表：根表与中间表由帧分配器分配，运行期 `Box::leak`
//! 永不 `Drop`，避免 PGDL 悬空。
//!
//! ## trap 与映射语义
//!
//! [`init`] 在 **S 态**（内核 PLV0）安装 PGDL 后映射平台 **RAM**
//! （`R|W|X`、一致可缓存）与 **MMIO**（`R|W`、强序非缓存），保证内核、trap
//! 入口、设备 MMIO 访问在同一套映射下有效；不包含 `U`
//! 位，用户态须使用独立用户页表或后续 `protect`/`map_identity_range_user`
//! 等路径。
//!
//! ## 页大小与 PPN
//!
//! 恒等映射使用 `vpn == ppn`（[`VirtPageNum::to_phys_page_identity`]），隐含
//! **4 KiB** 页与物理 RAM 布局一致；`ram_end_exclusive` 须与
//! DTB/固件约定对齐（上界不包含）。

extern crate alloc;

use core::sync::atomic::{AtomicUsize, Ordering};

use api_v0::addr::{PhysAddr, PhysPageNum, VirtAddr, VirtPageNum, PAGE_SIZE};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::MmError;
use api_v0::perm::PagePerm;
use frame_alloctor::frame_alloc_result;
use wateros_base::sync::{BootOnceCell, MultiprocessorSafeCell};

use crate::pagetable::LoongArch64AddressSpace;

struct KernelAddressSpaceCell {
    /// 内核根页表及所有恒等映射；通过多处理器安全单元串行化修改。
    inner : MultiprocessorSafeCell<LoongArch64AddressSpace>,
}

static KERNEL_ASPACE : BootOnceCell<KernelAddressSpaceCell> = BootOnceCell::new();

/// 恒等映射物理 RAM 上界（不包含）；由 `kernel_mm::init` 写入，供 ELF
/// 装载等路径读取。
static PHYS_RAM_END_EXCL : AtomicUsize = AtomicUsize::new(0);

/// 低地址 UART、PLIC/MSI 等 MMIO 窗口起点（含）。
const LOONGARCH64_LOW_MMIO_START : usize = 0x1000_0000;
/// 低地址 MMIO 窗口终点（不含）。
const LOONGARCH64_LOW_MMIO_END : usize = 0x3000_0000;
/// VirtIO PCI BAR/ECAM 窗口起点（含）。
const LOONGARCH64_PCI_MMIO_START : usize = 0x4000_0000;
/// VirtIO PCI MMIO 窗口终点（不含）。
const LOONGARCH64_PCI_MMIO_END : usize = 0x8000_0000;
#[cfg(feature = "loongson2k1000la")]
const LOONGSON2K1000_PCI_ECAM_KERNEL_VA : usize = 0x40_0000_0000;
#[cfg(feature = "loongson2k1000la")]
const LOONGSON2K1000_PCI_ECAM_PHYS : usize = 0xFE_0000_0000;
#[cfg(feature = "loongson2k1000la")]
const LOONGSON2K1000_PCI_ECAM_SIZE : usize = 0x0100_0000;
const LOONGARCH64_PHYS_ADDR_MASK : usize = 0x0000_FFFF_FFFF_FFFF;
#[cfg(feature = "loongson2k1000la")]
const LOONGARCH64_WINDOW_BASE_MASK : usize = 0xFFFF_0000_0000_0000;
#[cfg(feature = "loongson2k1000la")]
const LOONGSON2K1000_LOW_DTB_START : usize = 0x9000_0000_0000_0000;
#[cfg(feature = "loongson2k1000la")]
const LOONGSON2K1000_LOW_DTB_END : usize = 0x9000_0000_0100_0000;

#[inline]
fn phys_page_for_va(va : usize) -> PhysPageNum {
    PhysPageNum((va & LOONGARCH64_PHYS_ADDR_MASK) / PAGE_SIZE)
}

#[inline]
fn kernel_va_window_base() -> usize {
    #[cfg(feature = "loongson2k1000la")]
    {
        // 2K1000 DMW1 cached direct-memory window. Keep all kernel physical
        // page-table accesses on the same explicit alias used by page faults.
        return 0x9000_0000_0000_0000;
    }
    #[cfg(not(feature = "loongson2k1000la"))]
    { 0 }
}

#[inline]
fn kernel_access_addr(pa : usize) -> usize {
    kernel_va_window_base() | (pa & LOONGARCH64_PHYS_ADDR_MASK)
}

#[inline]
pub(crate) fn phys_ram_end_exclusive() -> usize {
    let v = PHYS_RAM_END_EXCL.load(Ordering::Acquire);
    if v != 0 {
        v
    } else {
        // 回退值：仓库 QEMU LoongArch64 `virt -m 1G` 高 RAM 段上界。
        0xC000_0000
    }
}

// `KERNEL_ASPACE` 的初始化发布后才允许访问；调用方不得在启动顺序完成前进入此锁。
#[inline]
fn with_kernel_aspace<R>(f: impl FnOnce(&mut LoongArch64AddressSpace) -> R) -> R {
    let cell = KERNEL_ASPACE.get().expect("kernel_mm: not initialized");
    let mut guard = cell.inner.exclusive_access();
    f(&mut guard)
}

/// 安装后的内核 PGDL 值（与 `AddressSpaceHandle::from_raw` 配合使用）。
///
/// 缓存由 `mm-api` 的 `kernel_satp` 模块维护，`init` 末尾自动写入。
#[inline]
pub fn kernel_satp() -> usize { api_v0::kernel_satp::get() }

/// QEMU virt LoongArch64 RAM 恒等映射（S 态、无 `U`），保证 trap /
/// 调度代码可执行。
///
/// `ram_end_exclusive` 为物理 RAM 上界（不包含），应与 DTB `/memory` 或
/// bring-up 约定一致。`initrd` 是固件已载入的 PPN 半开区间。
pub fn init(_dtb_pa : usize, ram_end_exclusive : usize, initrd : Option<(PhysPageNum, PhysPageNum)>) {
    let ram_base_low = platform::memory::kernel_layout().ram.start;
    assert!(ram_end_exclusive > ram_base_low,
            "kernel_mm: ram_end_exclusive must be above RAM base");
    PHYS_RAM_END_EXCL.store(ram_end_exclusive, Ordering::Release);

    let window_base = kernel_va_window_base();
    let kernel_ram_start = window_base | ram_base_low;
    let kernel_ram_end = window_base | ram_end_exclusive;

    // 内核镜像结束地址之后的帧才可分配，避免覆盖正在执行的内核代码或静态数据。
    let kernel_end_va : usize;
    unsafe {
        core::arch::asm!("la {}, kernel_end", out(reg) kernel_end_va);
    }
    let kernel_end_pa = kernel_end_va & LOONGARCH64_PHYS_ADDR_MASK;
    let start_ppn = (kernel_end_pa + PAGE_SIZE - 1) / PAGE_SIZE;
    let end_ppn = ram_end_exclusive / PAGE_SIZE;
    frame_alloctor::init_frame_allocator_with_ranges(PhysPageNum(start_ppn),
                                                     PhysPageNum(end_ppn),
                                                     initrd.as_slice());

    let mut aspace = LoongArch64AddressSpace::new_kernel()
        .expect("kernel_mm: LoongArch64AddressSpace::new_kernel failed");

    let map_ram_identity = |aspace : &mut LoongArch64AddressSpace,
                            start : usize,
                            end : usize,
                            perm : PagePerm,
                            what : &str| {
        let lo = VirtAddr(start).floor_page();
        let hi = VirtAddr(end).ceil_page();
        for vpn_raw in lo.0..hi.0 {
            let vpn = VirtPageNum(vpn_raw);
            let ppn = phys_page_for_va(vpn.start_addr().0);
            aspace.map_page_to_ppn(vpn, ppn, perm)
                  .unwrap_or_else(|e| {
                      panic!("kernel_mm: identity map {} [{:#x},{:#x}): {:?}",
                             what, start, end, e)
                  });
        }
    };

    let map_mmio_identity = |aspace : &mut LoongArch64AddressSpace,
                             start : usize,
                             end : usize,
                             perm : PagePerm,
                             what : &str| {
        let lo = VirtAddr(start).floor_page();
        let hi = VirtAddr(end).ceil_page();
        for vpn_raw in lo.0..hi.0 {
            let vpn = VirtPageNum(vpn_raw);
            let ppn = vpn.to_phys_page_identity();
            aspace.map_mmio_page_to_ppn(vpn, ppn, perm)
                  .unwrap_or_else(|e| {
                      panic!("kernel_mm: identity map {} [{:#x},{:#x}): {:?}",
                             what, start, end, e)
                  });
        }
    };

    map_ram_identity(&mut aspace,
                     kernel_ram_start,
                     kernel_ram_end,
                     PagePerm::R | PagePerm::W | PagePerm::X,
                     "RAM");

    // Some vendor U-Boot builds relocate the boot DTB below 16 MiB even when
    // `fdt_high` requests in-place use.  Keep the DMW cached alias mapped after
    // switching from the static early page table, so later platform/driver FDT
    // readers continue to see the same address.
    #[cfg(feature = "loongson2k1000la")]
    map_ram_identity(&mut aspace,
                     LOONGSON2K1000_LOW_DTB_START,
                     LOONGSON2K1000_LOW_DTB_END,
                     PagePerm::R | PagePerm::W | PagePerm::X,
                     "2K1000 low DTB window");

    // 访问 UART、PLIC/MSI、PCI ECAM 等低地址 MMIO 必须映射；与 `-m` 无关。
    map_mmio_identity(&mut aspace,
                      LOONGARCH64_LOW_MMIO_START,
                      LOONGARCH64_LOW_MMIO_END,
                      PagePerm::R | PagePerm::W,
                      "low MMIO");

    // VirtIO PCI transport 会在该窗口内分配 BAR，启用 PGDL 后也要恒等映射。
    map_mmio_identity(&mut aspace,
                      LOONGARCH64_PCI_MMIO_START,
                      LOONGARCH64_PCI_MMIO_END,
                      PagePerm::R | PagePerm::W,
                      "PCI MMIO");

    // 2K1000 的 PCIe ECAM 物理地址超出三级页表低 39 位虚拟空间，映射到固定内核 VA 别名。
    #[cfg(feature = "loongson2k1000la")]
    for page in 0..(LOONGSON2K1000_PCI_ECAM_SIZE / PAGE_SIZE) {
        let vpn = VirtPageNum(LOONGSON2K1000_PCI_ECAM_KERNEL_VA / PAGE_SIZE + page);
        let ppn = PhysPageNum(LOONGSON2K1000_PCI_ECAM_PHYS / PAGE_SIZE + page);
        aspace.map_mmio_page_to_ppn(vpn, ppn, PagePerm::R | PagePerm::W)
              .unwrap_or_else(|e| {
                  panic!("kernel_mm: map 2K1000 PCI ECAM {:#x} -> {:#x}: {:?}",
                         vpn.start_addr().0,
                         ppn.start_addr().0,
                         e)
              });
    }

    // 选一枚帧池内真实 RAM 帧，用已建立的 RAM 恒等映射做 PGDL 切换后的访存探针。
    // 避免额外低地址 VA 受 LoongArch64 PGDL/PGDH 选择规则影响。
    let probe_ppn = frame_alloc_result().expect("kernel_mm: frame oom for probe");
    let probe_va = VirtAddr(window_base | (probe_ppn.0 * PAGE_SIZE + 0x2A0));

    let pgdl_target = aspace.satp_value();
    runtime::logging::trace!("[kernel-mm] identity map RAM [{:#x},{:#x}) MMIO [{:#x},{:#x}) pgdl \
                              target={:#x}",
                             kernel_ram_start,
                             kernel_ram_end,
                             LOONGARCH64_LOW_MMIO_START,
                             LOONGARCH64_LOW_MMIO_END,
                             pgdl_target);
    platform::arch::paging::activate_address_space_token_and_flush(pgdl_target);
    platform::arch::paging::enable_paging();
    // Keep the probe below as the authoritative validation. Firmware/hardware
    // may canonicalize or mask the PGDL CSR value when it is read back.

    let translated = aspace.translate_addr(probe_va)
                           .expect("kernel_mm: translate")
                           .expect("kernel_mm: probe should translate");
    assert_eq!(translated.0,
               probe_ppn.0 * PAGE_SIZE + probe_va.page_offset(),
               "kernel_mm: translate_addr mismatch");

    let probe_ptr = probe_va.0 as *mut u64;
    unsafe {
        probe_ptr.write_volatile(0x1122_3344_5566_7788);
    }
    let probe_pa = PhysAddr(probe_ppn.0 * PAGE_SIZE + probe_va.page_offset());
    let phys_ptr = kernel_access_addr(probe_pa.0) as *const u64;
    let observed = unsafe { phys_ptr.read_volatile() };
    assert_eq!(observed, 0x1122_3344_5566_7788);
    runtime::logging::trace!("[kernel-mm] paging probe ok va={:#x} -> pa={:#x}",
                             probe_va.0,
                             probe_pa.0);

    KERNEL_ASPACE.init(KernelAddressSpaceCell { inner : MultiprocessorSafeCell::new(aspace) })
                 .expect("kernel_mm: duplicate initialization");
    api_v0::kernel_satp::set(pgdl_target);
    api_v0::user_aspace_lifecycle::register_drop_user_aspace_hook(crate::kernel_mm_impl::drop_user_aspace);
    api_v0::user_aspace_lifecycle::register_aspace_cpu_hooks(crate::user_aspace::mark_active,
                                                              crate::user_aspace::mark_inactive);
    api_v0::user_mapping::register_snapshot_user_mappings_hook(
        crate::user_aspace::snapshot_user_mappings,
    );
}

/// 将 `[va_start, va_end)` 内每一虚拟页映射到 **恒等物理页**，并设置
/// `perm`（通常含 `U` 供用户态访问）。
pub fn map_identity_range_user(start : VirtAddr, end : VirtAddr, perm : PagePerm) {
    assert!(start.0 < end.0,
            "kernel_mm: empty range");
    let mut vpn = start.floor_page();
    let vpn_end = end.ceil_page();
    with_kernel_aspace(|a| while vpn.0 < vpn_end.0 {
        let ppn = vpn.to_phys_page_identity();
        match a.map_page_to_ppn(vpn, ppn, perm) {
            Ok(()) => {}
            Err(MmError::AlreadyMapped) => {}
            Err(e) => panic!("kernel_mm: map {:?} -> {:?}: {:?}",
                             vpn, ppn, e),
        }
        vpn = VirtPageNum(vpn.0 + 1);
    });
}

/// 为已恒等映射的内核文本页增加 `U`，供用户态执行（如 stage4
/// 入口落在内核镜像内）。
pub fn ensure_user_execute_for_kernel_va(va : usize) {
    let vpn = VirtAddr(va).floor_page();
    with_kernel_aspace(|a| a.protect_page(vpn,
                              PagePerm::R | PagePerm::X | PagePerm::U))
        .expect("kernel_mm: protect_page for user exec");
}

/// 为一段虚拟地址分配匿名帧并映射（用于用户栈等）。
pub fn map_anon_range_user(start : VirtAddr, end : VirtAddr, perm : PagePerm) {
    assert!(start.0 < end.0,
            "kernel_mm: empty anon range");
    let mut vpn = start.floor_page();
    let vpn_end = end.ceil_page();
    with_kernel_aspace(|a| while vpn.0 < vpn_end.0 {
        if a.translate_addr(vpn.start_addr())
            .ok()
            .flatten()
            .is_none()
        {
            let ppn = frame_alloc_result().expect("kernel_mm: frame oom for anon map");
            match a.map_page_to_ppn(vpn, ppn, perm) {
                Ok(()) => {}
                Err(MmError::AlreadyMapped) => {}
                Err(e) => panic!("kernel_mm: anon map {:?}: {:?}", vpn, e),
            }
        }
        vpn = VirtPageNum(vpn.0 + 1);
    });
}
