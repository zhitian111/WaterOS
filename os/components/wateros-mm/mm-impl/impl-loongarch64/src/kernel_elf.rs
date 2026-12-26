//! 只保留目标 ABI、信号返回序列和架构特有的内核映射。

use crate::pagetable::LoongArch64PageTable;
use api_v0::addr::VirtAddr;
use api_v0::address_space::AddressSpaceOps;
use api_v0::kernel_bringup::{LoadElfError, LoadProgramError, LoadedElf, LoadedProgram};
use api_v0::perm::PagePerm;
use impl_common::{AddressSpace, ElfTarget};

impl ElfTarget for LoongArch64PageTable {
    const LAZY : bool = cfg!(feature = "elf-lazy-map");
    const SIGNAL_RETURN : [u8; 8] = [
        0x0b, 0x2c, 0xc2, 0x02, // addi.d $a7, $zero, 139
        0x00, 0x00, 0x2b, 0x00, // syscall 0
    ];
    const MACHINE : u16 = 258;
    const STACK_TOP : usize = 0x0000_007F_FFFF_A000;
    fn can_merge_segment(va : VirtAddr, _old : PagePerm) -> bool { va.0 < 0x9000_0000 }
    fn interpreter_mapped(aspace : &AddressSpace<Self>,
                          path : &str,
                          base : usize)
                          -> Result<(), LoadElfError> {
        patch_loongarch_musl_sched_stubs(aspace, path, base)
    }
}

use api_v0::error::MmError;
pub use impl_common::read_path_bytes;

#[inline]
fn phys_access_addr(pa : usize) -> usize {
    #[cfg(feature = "loongson2k1000la")]
    {
        const CACHED_WINDOW_BASE : usize = 0x9000_0000_0000_0000;
        return CACHED_WINDOW_BASE | pa;
    }
    #[cfg(not(feature = "loongson2k1000la"))]
    {
        pa
    }
}

/// bring-up 镜像中 musl libc 的固定路径。
const MUSL_LIBC_PATH : &str = "/musl/lib/libc.so";
const LOONGARCH_INSN_SYSCALL : u32 = 0x002B_0000;
const LOONGARCH_INSN_RET : u32 = 0x4C00_0020;
const LOONGARCH_INSN_SLLI_W_A0_A0_0 : u32 = 0x0040_8084;
const LOONGARCH_MUSL_SCHED_STUB_MARKER : u32 = 0x02BF_6804; // li.w a0, -ENOSYS

struct MuslSchedStubPatch {
    /// 需要修改的文件字节偏移。
    offset : usize,
    /// stub 应写入的 syscall 编号。
    syscall_nr : u32,
    /// 日志中显示的函数名。
    name : &'static str,
}

const MUSL_SCHED_STUB_PATCHES : &[MuslSchedStubPatch] =
    &[MuslSchedStubPatch { offset : 0x54544,
                           syscall_nr : 118,
                           name : "sched_setparam" },
      MuslSchedStubPatch { offset : 0x54564,
                           syscall_nr : 119,
                           name : "sched_setscheduler" },
      MuslSchedStubPatch { offset : 0x54500,
                           syscall_nr : 120,
                           name : "sched_getscheduler" },
      MuslSchedStubPatch { offset : 0x544E0,
                           syscall_nr : 121,
                           name : "sched_getparam" }];

fn read_mapped_u32<A : AddressSpaceOps>(aspace : &A, va : usize) -> Result<u32, LoadElfError> {
    let pa = aspace.translate_addr(VirtAddr(va))
                   .map_err(LoadElfError::Mm)?
                   .ok_or(LoadElfError::Mm(MmError::NotMapped))?
                   .0;
    let bytes = unsafe { core::slice::from_raw_parts(phys_access_addr(pa) as *const u8, 4) };
    Ok(u32::from_le_bytes([bytes[0],
                           bytes[1],
                           bytes[2], bytes[3]]))
}

fn write_mapped_u32<A : AddressSpaceOps>(aspace : &A,
                                         va : usize,
                                         insn : u32)
                                         -> Result<(), LoadElfError> {
    let pa = aspace.translate_addr(VirtAddr(va))
                   .map_err(LoadElfError::Mm)?
                   .ok_or(LoadElfError::Mm(MmError::NotMapped))?
                   .0;
    for (i, byte) in insn.to_le_bytes()
                         .iter()
                         .enumerate()
    {
        unsafe {
            (phys_access_addr(pa + i) as *mut u8).write_volatile(*byte);
        }
    }
    Ok(())
}

fn loongarch_li_w_a7_imm(imm : u32) -> u32 { 0x0380_000B | ((imm & 0xFFF) << 10) }

fn patch_loongarch_musl_sched_stubs<A : AddressSpaceOps>(aspace : &A,
                                                         interp_path : &str,
                                                         interp_base : usize)
                                                         -> Result<(), LoadElfError> {
    if interp_path != MUSL_LIBC_PATH {
        return Ok(());
    }

    for patch in MUSL_SCHED_STUB_PATCHES {
        let va = interp_base.checked_add(patch.offset)
                            .ok_or(LoadElfError::Parse)?;
        let marker = read_mapped_u32(aspace, va + 4)?;
        if marker != LOONGARCH_MUSL_SCHED_STUB_MARKER {
            runtime::logging::warn!("[elf-load] skip musl sched shim {} at {:#x}: marker {:#x} \
                                     != expected {:#x}",
                                    patch.name,
                                    va,
                                    marker,
                                    LOONGARCH_MUSL_SCHED_STUB_MARKER);
            continue;
        }

        write_mapped_u32(aspace,
                         va,
                         loongarch_li_w_a7_imm(patch.syscall_nr))?;
        write_mapped_u32(aspace, va + 4, LOONGARCH_INSN_SYSCALL)?;
        write_mapped_u32(aspace,
                         va + 8,
                         LOONGARCH_INSN_SLLI_W_A0_A0_0)?;
        write_mapped_u32(aspace, va + 12, LOONGARCH_INSN_RET)?;
        runtime::logging::debug!("[elf-load] patched loongarch musl {} stub at {:#x} -> syscall \
                                  {}",
                                 patch.name,
                                 va,
                                 patch.syscall_nr);
    }
    Ok(())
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
