//! 只保留目标 ABI、信号返回序列和架构特有的内核映射。

use crate::pagetable::LoongArch64PageTable;
use api_v0::addr::VirtAddr;
use api_v0::kernel_bringup::{LoadElfError, LoadProgramError, LoadedElf, LoadedProgram};
use api_v0::perm::PagePerm;
pub use impl_common::read_path_bytes;
use impl_common::ElfTarget;

impl ElfTarget for LoongArch64PageTable {
    const LAZY : bool = cfg!(feature = "elf-lazy-map");
    const SIGNAL_RETURN : [u8; 8] = [
        0x0b, 0x2c, 0xc2, 0x02, // addi.d $a7, $zero, 139
        0x00, 0x00, 0x2b, 0x00, // syscall 0
    ];
    const MACHINE : u16 = 258;
    const STACK_TOP : usize = 0x0000_007F_FFFF_A000;
    fn can_merge_segment(va : VirtAddr, _old : PagePerm) -> bool { va.0 < 0x9000_0000 }
}

/// 按当前目标 ABI 装入静态内存镜像。
pub fn from_elf_bytes(bytes : &[u8]) -> Result<LoadedElf, LoadElfError> {
    impl_common::from_elf_bytes::<LoongArch64PageTable>(bytes)
}
/// 读取 ELF 路径，建立用户空间并返回执行入口。
pub fn from_elf_path(path : &str) -> Result<LoadedElf, LoadElfError> {
    impl_common::from_elf_path::<LoongArch64PageTable>(path)
}
/// 解析脚本解释器及其参数后加载最终 ELF。
pub fn load_program_from_path(path : &str,
                              argv : &[&str])
                              -> Result<LoadedProgram, LoadProgramError> {
    impl_common::load_program_from_path::<LoongArch64PageTable>(path, argv)
}
