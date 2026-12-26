//! 按 ELF 声明的 PT_INTERP 路径查找解释器。库布局和兼容链接由根文件系统提供。

use super::reader::read_path_exact;
use super::{rd_u32, rd_u64, resolve_elf_path};
use alloc::{string::String, vec::Vec};
use api_v0::kernel_bringup::LoadElfError;

const PT_INTERP : u32 = 3;
pub(super) fn read_interp_path(path : &str,
                               phdrs : &[u8],
                               phentsize : usize,
                               phnum : usize)
                               -> Result<Option<String>, LoadElfError> {
    for i in 0..phnum {
        let ph = i * phentsize;
        if ph + phentsize > phdrs.len() {
            return Err(LoadElfError::Parse);
        }
        if rd_u32(phdrs, ph).ok_or(LoadElfError::Parse)? != PT_INTERP {
            continue;
        }
        let offset = rd_u64(phdrs, ph + 8).ok_or(LoadElfError::Parse)?;
        let filesz = rd_u64(phdrs, ph + 32).ok_or(LoadElfError::Parse)? as usize;
        if !(2..=256).contains(&filesz) {
            return Err(LoadElfError::Parse);
        }
        let mut buf = Vec::new();
        buf.resize(filesz, 0);
        read_path_exact(path, offset, &mut buf)?;
        // 重写过解释器路径的工具可保留原 p_filesz，并用 NUL 补齐尾部。
        let end = buf.iter().position(|&b| b == 0).ok_or(LoadElfError::Parse)?;
        if end == 0 || buf[end..].iter().any(|&b| b != 0) {
            return Err(LoadElfError::Parse);
        }
        let path = core::str::from_utf8(&buf[..end]).map_err(|_| LoadElfError::Parse)?;
        return resolve_elf_path(path).map(Some);
    }
    Ok(None)
}
