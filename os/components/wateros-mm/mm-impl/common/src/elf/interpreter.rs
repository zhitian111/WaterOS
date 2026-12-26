//! PT_INTERP 文件路径及历史镜像重映射。脚本解释器由 executable 单独解析。

use super::reader::read_path_exact;
use super::{rd_u32, rd_u64, resolve_elf_path};
use alloc::{format, string::String, vec::Vec};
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
        if filesz == 0 || filesz > 256 {
            return Err(LoadElfError::Parse);
        }
        let mut buf = Vec::new();
        buf.resize(filesz, 0);
        read_path_exact(path, offset, &mut buf)?;
        let nul = buf.iter()
                     .position(|b| *b == 0)
                     .unwrap_or(buf.len());
        let interp = core::str::from_utf8(&buf[..nul]).map_err(|_| LoadElfError::Parse)?;
        return resolve_interp_path(path, interp).map(Some);
    }
    Ok(None)
}

fn remap_interp_path(program_path : &str, interp : &str) -> String {
    let library = interp.strip_prefix("/lib/")
                        .or_else(|| interp.strip_prefix("/lib64/"));
    if let Some(name) = library {
        if program_path.starts_with("/glibc/") {
            return format!("/glibc/lib/{name}");
        }
        if program_path.starts_with("/musl/") {
            // musl 的 libc.so 同时也是动态链接器。
            return String::from("/musl/lib/libc.so");
        }
    }
    String::from(interp)
}

fn resolve_interp_path(program_path : &str, interp : &str) -> Result<String, LoadElfError> {
    let remapped = remap_interp_path(program_path, interp);
    resolve_elf_path(remapped.as_str())
}

#[cfg(test)]
mod tests {
    use super::remap_interp_path;

    #[test]
    fn remaps_glibc_interpreter_into_bundle() {
        assert_eq!(remap_interp_path("/glibc/hackbench",
                                     "/lib/ld-linux-riscv64-lp64d.so.1"),
                   "/glibc/lib/ld-linux-riscv64-lp64d.so.1");
    }

    #[test]
    fn remaps_musl_interpreter_to_libc() {
        assert_eq!(remap_interp_path("/musl/hackbench",
                                     "/lib/ld-musl-riscv64.so.1"),
                   "/musl/lib/libc.so");
    }

    #[test]
    fn preserves_standard_root_interpreter() {
        assert_eq!(remap_interp_path("/usr/bin/sleep",
                                     "/lib/ld-linux-riscv64-lp64d.so.1"),
                   "/lib/ld-linux-riscv64-lp64d.so.1");
    }
}
