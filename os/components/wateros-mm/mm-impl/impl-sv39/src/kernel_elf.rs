//! 只保留目标 ABI、信号返回序列和架构特有的内核映射。

use crate::pagetable::Sv39PageTable;
use api_v0::addr::VirtAddr;
use api_v0::address_space::AddressSpaceOps;
use api_v0::kernel_bringup::{LoadElfError, LoadProgramError, LoadedElf, LoadedProgram};
use api_v0::perm::PagePerm;
use impl_common::{AddressSpace, ElfTarget};

impl ElfTarget for Sv39PageTable {
    const LAZY : bool = cfg!(feature = "elf-lazy-map");
    const SIGNAL_RETURN : [u8; 8] = [
        0x93, 0x08, 0xb0, 0x08, // addi a7, zero, 139
        0x73, 0x00, 0x00, 0x00, // ecall
    ];
    const MACHINE : u16 = 243;
    const STACK_TOP : usize = 0x0000_0000_7FFF_A000;
    fn prepare_user_space(aspace : &mut AddressSpace<Self>) -> Result<(), LoadElfError> {
        map_kernel_trampoline_window(aspace)
    }
    fn can_merge_segment(_va : VirtAddr, old : PagePerm) -> bool { old.user() }
}

use alloc::vec::Vec;
/// 读取根目录中的文件，读取前跟随最终符号链接。
pub fn read_path_bytes(path : &str) -> Result<Vec<u8>, LoadElfError> {
    impl_common::read_path_bytes(&impl_common::resolve_elf_path(path)?)
}

unsafe extern "C" {
    static __alltraps: u8;
    static __wateros_riscv_restore_user_from_frame: u8;
    static __wateros_riscv_kernel_satp: usize;
    static __wateros_riscv_return_frame: u8;
}

fn map_kernel_trampoline_page<A : AddressSpaceOps>(aspace : &mut A,
                                                   va : usize,
                                                   perm : PagePerm)
                                                   -> Result<(), LoadElfError> {
    let vpn = VirtAddr(va).floor_page();
    let ppn = vpn.to_phys_page_identity();
    if aspace.translate_addr(vpn.start_addr())
             .map_err(LoadElfError::Mm)?
             .is_some()
    {
        let old = aspace.leaf_page_perm(vpn)
                        .map_err(LoadElfError::Mm)?
                        .ok_or(LoadElfError::Parse)?;
        if old.user() {
            return Err(LoadElfError::Parse);
        }
        aspace.protect_page(vpn, old | perm)
              .map_err(LoadElfError::Mm)?;
        return Ok(());
    }
    aspace.map_page_to_ppn(vpn, ppn, perm)
          .map_err(LoadElfError::Mm)
}

/// 用户页表中的唯一内核窗口：trap 入口代码页与内核 `satp` 槽位页。
fn map_kernel_trampoline_window<A : AddressSpaceOps>(aspace : &mut A) -> Result<(), LoadElfError> {
    let trap_entry = core::ptr::addr_of!(__alltraps) as usize;
    let trap_return = core::ptr::addr_of!(__wateros_riscv_restore_user_from_frame) as usize;
    let satp_slot = core::ptr::addr_of!(__wateros_riscv_kernel_satp) as usize;
    let return_frame = core::ptr::addr_of!(__wateros_riscv_return_frame) as usize;
    map_kernel_trampoline_page(aspace,
                               trap_entry,
                               PagePerm::R | PagePerm::X)?;
    map_kernel_trampoline_page(aspace,
                               trap_return,
                               PagePerm::R | PagePerm::X)?;
    map_kernel_trampoline_page(aspace, satp_slot, PagePerm::R)?;
    map_kernel_trampoline_page(aspace,
                               return_frame,
                               PagePerm::R | PagePerm::W)?;
    Ok(())
}


/// 按当前目标 ABI 装入静态内存镜像。
pub fn from_elf_bytes(bytes : &[u8]) -> Result<LoadedElf, LoadElfError> {
    impl_common::from_elf_bytes::<Sv39PageTable>(bytes)
}
/// 读取 ELF 路径，建立用户空间并返回执行入口。
pub fn from_elf_path(path : &str) -> Result<LoadedElf, LoadElfError> {
    impl_common::from_elf_path::<Sv39PageTable>(path)
}
/// 解析脚本解释器及其参数后加载最终 ELF。
pub fn load_program_from_path(path : &str,
                              argv : &[&str])
                              -> Result<LoadedProgram, LoadProgramError> {
    impl_common::load_program_from_path::<Sv39PageTable>(path, argv)
}
