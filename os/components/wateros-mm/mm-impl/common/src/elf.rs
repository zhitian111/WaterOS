//! 从文件或内存装载 ELF。架构相关布局和信号返回序列由 ElfTarget 指定。
//!
//! 文件读取错误由后端报告，头部、程序表与段范围统一在装载时检查。

use crate::{fill_elf_load_page, ElfSegmentLoadParams};
use api_v0::error::MmResult;

mod executable;
mod header;
mod interpreter;
mod loader;
mod reader;
mod segments;

pub use executable::load_program_from_path;
pub use header::{rd_u16, rd_u32, rd_u64, PT_LOAD};
pub use loader::{from_elf_bytes, from_elf_path, ElfTarget};
pub use reader::{read_path_bytes, resolve_elf_path};

impl ElfSegmentLoadParams {
    pub fn page_va_from_file_offset(&self, file_offset : usize) -> usize {
        self.vma_start + file_offset.saturating_sub(self.vma_file_origin)
    }

    pub fn fill_page<F>(&self,
                        file_offset : usize,
                        dst : &mut [u8],
                        read_file : F)
                        -> MmResult<()>
        where F : FnMut(usize, &mut [u8]) -> MmResult<()>
    {
        fill_elf_load_page(self.vbase,
                           self.p_offset,
                           self.filesz,
                           self.page_va_from_file_offset(file_offset),
                           dst,
                           read_file)
    }
}
