//! Build an unpublished memory root. Publish only after the complete archive is valid.

mod newc;

use alloc::format;
use fs::api::{FsError, FsResult, ReadWriteFs};
use newc::Contents;
use runtime::logging::{error, info};

const BUILTIN : &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/initramfs.cpio"));

fn unpack(root : &mut dyn ReadWriteFs, mut bytes : &[u8]) -> FsResult<()> {
    let len = bytes.len();
    loop {
        let offset = len - bytes.len();
        let entry = match newc::next(&mut bytes) {
            Ok(Some(entry)) => entry,
            Ok(None) => return Ok(()),
            Err(err) => {
                error!("[initramfs] bad newc record at {offset:#x}: {err:?}");
                return Err(FsError::Corrupt);
            }
        };
        let path = format!("/{}", entry.name);
        let result = match entry.contents {
            Contents::Directory if entry.name == "." => Ok(()),
            Contents::Directory => root.mkdir(&path, entry.mode),
            Contents::File(data) => root.write_regular_file(&path, data)
                                        .and_then(|()| root.chmod(&path, entry.mode)),
            Contents::Symlink(target) => root.symlink(&path, target),
        };
        if let Err(err) = result {
            error!("[initramfs] unpack {path}: {err:?}");
            return Err(err);
        }
    }
}

/// Prefer the boot loader's archive. A broken explicit image must fail visibly.
pub(crate) fn mount() -> FsResult<()> {
    let (source, bytes) = match crate::boot_initrd::archive() {
        Some(bytes) => ("external", bytes),
        None => ("embedded", BUILTIN),
    };
    info!("[initramfs] {source} newc ({} bytes)",
          bytes.len());
    let root = fs::new_ramfs_rw(None, 0o755);
    unpack(&mut **root.lock(), bytes)?;
    fs::install_ramfs_root(root)
}
