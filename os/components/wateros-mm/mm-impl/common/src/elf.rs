//! 从文件或内存装载 ELF。架构相关布局和信号返回序列由 ElfTarget 指定。
//!
//! 头部和段校验返回 LoadElfError，路径探针仅用于决定是否重读文件。

use crate::{fill_elf_load_page, ElfSegmentLoadParams};
use alloc::vec::Vec;
use api_v0::error::MmResult;
use api_v0::executable as exec_probe;
use api_v0::kernel_bringup::LoadElfError;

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

/// 仅检查 mm-api 接受的 ELF64 小端前缀；通过不代表程序头、入口或段范围有效。
#[inline]
pub fn elf64_le_prefix_ok(data : &[u8]) -> bool { exec_probe::is_elf_prefix(data) }

/// 判断输入是否为文本/脚本；这类输入不应触发 ELF 重读，否则会制造无意义的 I/O 和日志。
#[inline]
pub fn skip_elf_prefix_retry(data : &[u8]) -> bool { exec_probe::is_text_file(data) }

/// 检查 `e_entry` 是否位于某个可装载段内。
///
/// 该检查可以发现 ELF 前缀正确、但程序头或入口因文件系统读取不一致而损坏的镜像。
pub fn elf_entry_plausible(data : &[u8]) -> bool {
    if data.len() < 0x40 {
        return false;
    }
    let e_entry = match rd_u64(data, 0x18) {
        Some(v) => v as usize,
        None => return false,
    };
    if e_entry == 0 {
        return false;
    }
    let e_phoff = match rd_u64(data, 0x20) {
        Some(v) => v as usize,
        None => return false,
    };
    let e_phentsize = match rd_u16(data, 0x36) {
        Some(v) => v as usize,
        None => return false,
    };
    let e_phnum = match rd_u16(data, 0x38) {
        Some(v) => v as usize,
        None => return false,
    };
    if e_phentsize < 56 || e_phnum == 0 {
        return false;
    }
    for i in 0..e_phnum {
        let Some(ph) = e_phoff.checked_add(i * e_phentsize) else {
            return false;
        };
        if ph.checked_add(56)
             .is_none_or(|end| end > data.len())
        {
            return false;
        }
        if rd_u32(data, ph) != Some(PT_LOAD) {
            continue;
        }
        let p_vaddr = match rd_u64(data, ph + 16) {
            Some(v) => v as usize,
            None => return false,
        };
        let p_memsz = match rd_u64(data, ph + 40) {
            Some(v) => v as usize,
            None => return false,
        };
        if p_memsz == 0 {
            continue;
        }
        let Some(p_end) = p_vaddr.checked_add(p_memsz) else {
            return false;
        };
        if e_entry >= p_vaddr && e_entry < p_end {
            return true;
        }
    }
    false
}

/// 判断一次 ELF 读取结果是否达到装载最低要求。
#[inline]
pub fn elf_read_acceptable(data : &[u8]) -> bool {
    elf64_le_prefix_ok(data) && elf_entry_plausible(data)
}

/// 稳定从根文件系统读取的 ELF 字节。
///
/// 两次读取不一致时进行第三次读取作为仲裁；否则选择满足可装载检查的版本。非 ELF 文本原样
/// 返回，避免脚本/shebang 探测产生无意义的重试。三次都不满足时仍返回最后一次结果，让上层给出
/// 精确的 ELF 解析错误而不是在此处伪造成功。
pub fn finalize_elf_read(path : &str,
                         first : Vec<u8>,
                         read_again : impl Fn() -> Result<Vec<u8>, LoadElfError>)
                         -> Result<Vec<u8>, LoadElfError> {
    if skip_elf_prefix_retry(&first) || !elf64_le_prefix_ok(&first) {
        return Ok(first);
    }
    let second = read_again()?;
    if first == second {
        if elf_read_acceptable(&first) {
            return Ok(first);
        }
        if !elf_read_acceptable(&second) {
            let n = second.len().min(16);
            runtime::logging::warn!("[elf-load] stable read bad ELF64-LE image (len={} \
                                     first{}={:02x?}) path={}",
                                    second.len(),
                                    n,
                                    &second[..n],
                                    path);
        }
        return Ok(second);
    }
    runtime::logging::warn!("[elf-load] inconsistent ELF reads path={} len {} vs {}; third read",
                            path,
                            first.len(),
                            second.len());
    let third = read_again()?;
    if second == third && elf_read_acceptable(&second) {
        return Ok(second);
    }
    if first == third && elf_read_acceptable(&first) {
        return Ok(first);
    }
    if elf_read_acceptable(&second) {
        return Ok(second);
    }
    if elf_read_acceptable(&third) {
        return Ok(third);
    }
    if elf_read_acceptable(&first) {
        return Ok(first);
    }
    Ok(second)
}

/// 查找某个入口 PC 在 `PT_LOAD` 段中对应的文件偏移；任一 ELF 表越界、加法溢出或不在段内时返回 `None`。
pub fn entry_file_offset(data : &[u8], entry_pc : usize) -> Option<usize> {
    let e_phoff = rd_u64(data, 0x20)? as usize;
    let e_phentsize = rd_u16(data, 0x36)? as usize;
    let e_phnum = rd_u16(data, 0x38)? as usize;
    if e_phentsize < 56 || e_phnum == 0 {
        return None;
    }
    for i in 0..e_phnum {
        let ph = e_phoff.checked_add(i * e_phentsize)?;
        if ph.checked_add(56)? > data.len() {
            return None;
        }
        if rd_u32(data, ph)? != PT_LOAD {
            continue;
        }
        let p_vaddr = rd_u64(data, ph + 16)? as usize;
        let p_offset = rd_u64(data, ph + 8)? as usize;
        let p_memsz = rd_u64(data, ph + 40)? as usize;
        let p_end = p_vaddr.checked_add(p_memsz)?;
        if entry_pc >= p_vaddr && entry_pc < p_end {
            return p_offset.checked_add(entry_pc - p_vaddr);
        }
    }
    None
}
