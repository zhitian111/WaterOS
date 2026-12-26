//! 文件输入与惰性段加载器。VFS 模式下缺页复用已打开的句柄和内容身份。

use super::finalize_elf_read;
use crate::ElfSegmentLoadParams;
#[cfg(feature = "vfs-root-read")]
use alloc::sync::Arc;
use alloc::{boxed::Box, string::String, vec::Vec};
use api_v0::error::{MmError, MmResult};
use api_v0::kernel_bringup::{LoadElfError, RootVolumeReadError};
use api_v0::mmap::DemandPageLoader;
#[cfg(not(feature = "vfs-root-read"))]
use fs::api::{FsError, SharedFs};
#[cfg(feature = "vfs-root-read")]
use spin::Mutex;
#[cfg(feature = "vfs-root-read")]
use vfs::api::{SingleRootReadView, VfsError, VfsIoHandle, VfsOpenFlags, VfsOpenOps};

#[cfg(not(feature = "vfs-root-read"))]
#[inline]
fn map_fs_to_root_vol(e : FsError) -> RootVolumeReadError {
    match e {
        FsError::NotMounted => RootVolumeReadError::NotMounted,
        FsError::NotFound => RootVolumeReadError::NotFound,
        FsError::NotAFile => RootVolumeReadError::NotAFile,
        FsError::InvalidPath => RootVolumeReadError::InvalidPath,
        FsError::NotUtf8 => RootVolumeReadError::NotUtf8,
        FsError::Unsupported => RootVolumeReadError::Unsupported,
        FsError::Driver => RootVolumeReadError::Driver,
        FsError::Corrupt => RootVolumeReadError::Corrupt,
        FsError::Io => RootVolumeReadError::Io,
        FsError::Exists => RootVolumeReadError::Unsupported,
        FsError::NotEmpty => RootVolumeReadError::Unsupported,
    }
}

#[cfg(feature = "vfs-root-read")]
#[inline]
fn map_vfs_to_root_vol(e : VfsError) -> RootVolumeReadError {
    match e {
        VfsError::NotMounted => RootVolumeReadError::NotMounted,
        VfsError::NotFound => RootVolumeReadError::NotFound,
        VfsError::NotAFile => RootVolumeReadError::NotAFile,
        VfsError::InvalidPath | VfsError::Exists => RootVolumeReadError::InvalidPath,
        VfsError::NotEmpty => RootVolumeReadError::Unsupported,
        VfsError::NotUtf8 => RootVolumeReadError::NotUtf8,
        VfsError::NotDirectory | VfsError::TooManySymlinks | VfsError::Unsupported => {
            RootVolumeReadError::Unsupported
        }
        VfsError::Driver => RootVolumeReadError::Driver,
        VfsError::Corrupt => RootVolumeReadError::Corrupt,
        VfsError::Io => RootVolumeReadError::Io,
        VfsError::BadFd |
        VfsError::Busy |
        VfsError::WouldBlock |
        VfsError::Interrupted |
        VfsError::BrokenPipe |
        VfsError::NoDevice |
        VfsError::NoTask |
        VfsError::TooManyOpenFiles |
        VfsError::NoSpace |
        VfsError::NoMemory |
        VfsError::ReadOnlyFs |
        VfsError::AccessDenied |
        VfsError::OperationNotPermitted => RootVolumeReadError::Unsupported,
    }
}

/// 从根 RO 句柄读整文件；ELF 路径双读校验（见 common `finalize_elf_read`）。
#[cfg(not(feature = "vfs-root-read"))]
fn read_whole_file_ro_retry_bad_prefix(root : &SharedFs,
                                       path : &str)
                                       -> Result<Vec<u8>, LoadElfError> {
    let read_once = || {
        let g = root.lock();
        g.read(path)
         .map_err(|e| {
             runtime::logging::trace!("[elf-load] abort: Fs::read err={:?} path={}",
                                      e,
                                      path);
             LoadElfError::RootVolume(map_fs_to_root_vol(e))
         })
    };
    let first = read_once()?;
    finalize_elf_read(path, first, read_once)
}

/// 从根卷读取 `path` 的完整字节（含 ELF 双读校验）。
pub fn read_path_bytes(path : &str) -> Result<Vec<u8>, LoadElfError> {
    #[cfg(feature = "vfs-root-read")]
    {
        let view = vfs::root::read_view();
        read_whole_file_ro_retry_bad_prefix_vfs(view, path)
    }
    #[cfg(not(feature = "vfs-root-read"))]
    {
        let root = fs::rootfs::active_impl::root_fs().ok_or_else(|| {
                       runtime::logging::trace!("[elf-load] abort: no root_fs (mount/driver?)");
                       LoadElfError::NoRootFs
                   })?;
        read_whole_file_ro_retry_bad_prefix(&root, path)
    }
}

#[cfg(feature = "vfs-root-read")]
pub fn resolve_elf_path(path : &str) -> Result<String, LoadElfError> {
    vfs::resolve_symlink_absolute(path, vfs::api::FinalSymlink::Follow)
        .map_err(|error| LoadElfError::RootVolume(map_vfs_to_root_vol(error)))
}

#[cfg(not(feature = "vfs-root-read"))]
pub fn resolve_elf_path(path : &str) -> Result<String, LoadElfError> { Ok(String::from(path)) }

fn read_path_range(path : &str, offset : u64, buf : &mut [u8]) -> Result<usize, LoadElfError> {
    #[cfg(feature = "vfs-root-read")]
    {
        let view = vfs::root::read_view();
        view.read_range(path, offset, buf)
            .map_err(|e| {
                runtime::logging::trace!("[elf-load] abort: Vfs::read_range err={:?} path={} \
                                          offset={} len={}",
                                         e,
                                         path,
                                         offset,
                                         buf.len());
                LoadElfError::RootVolume(map_vfs_to_root_vol(e))
            })
    }
    #[cfg(not(feature = "vfs-root-read"))]
    {
        let root = fs::rootfs::active_impl::root_fs().ok_or_else(|| {
                       runtime::logging::trace!("[elf-load] abort: no root_fs (mount/driver?)");
                       LoadElfError::NoRootFs
                   })?;
        let g = root.lock();
        g.read_range(path, offset, buf)
         .map_err(|e| {
             runtime::logging::trace!("[elf-load] abort: Fs::read_range err={:?} path={} \
                                       offset={} len={}",
                                      e,
                                      path,
                                      offset,
                                      buf.len());
             LoadElfError::RootVolume(map_fs_to_root_vol(e))
         })
    }
}

pub(super) fn read_path_exact(path : &str,
                              offset : u64,
                              buf : &mut [u8])
                              -> Result<(), LoadElfError> {
    // 文件系统允许短读，因此循环直到目标缓冲填满；返回 0 视为 EOF/损坏，避免无界重试。
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = read_path_range(path,
                                offset.checked_add(filled as u64)
                                      .ok_or(LoadElfError::Parse)?,
                                &mut buf[filled..])?;
        if n == 0 {
            return Err(LoadElfError::Parse);
        }
        filled += n;
    }
    Ok(())
}

/// 从根卷读取 `path` 的前缀，最多 `len` 字节；用于 exec 探测，避免大 ELF 整读。
pub fn read_path_prefix(path : &str, len : usize) -> Result<Vec<u8>, LoadElfError> {
    let mut data = Vec::new();
    data.resize(len, 0);
    let n = read_path_range(path, 0, &mut data)?;
    data.truncate(n);
    Ok(data)
}

#[cfg(feature = "vfs-root-read")]
fn read_whole_file_ro_retry_bad_prefix_vfs(view : &dyn SingleRootReadView,
                                           path : &str)
                                           -> Result<Vec<u8>, LoadElfError> {
    let read_once = || {
        view.read(path)
            .map_err(|e| {
                runtime::logging::trace!("[elf-load] abort: Vfs::read err={:?} path={}",
                                         e,
                                         path);
                LoadElfError::RootVolume(map_vfs_to_root_vol(e))
            })
    };
    let first = read_once()?;
    finalize_elf_read(path, first, read_once)
}

pub(super) struct ElfPathSegmentLoader {
    path : String,
    params : ElfSegmentLoadParams,
    shareable : bool,
    #[cfg(feature = "vfs-root-read")]
    handle : Arc<Mutex<Box<dyn VfsIoHandle>>>,
}

impl ElfPathSegmentLoader {
    pub(super) fn new(path : &str,
                      vbase : usize,
                      p_offset : usize,
                      filesz : usize,
                      vma_start : usize,
                      shareable : bool)
                      -> Result<Self, LoadElfError> {
        let vma_file_origin = p_offset.saturating_sub(vbase.saturating_sub(vma_start));
        #[cfg(feature = "vfs-root-read")]
        let handle =
            vfs::active_impl::backend().open(path, VfsOpenFlags::read())
                                       .map_err(|error| {
                                           LoadElfError::RootVolume(map_vfs_to_root_vol(error))
                                       })?;
        Ok(Self { path : String::from(path),
                  params : ElfSegmentLoadParams { vbase,
                                                  p_offset,
                                                  filesz,
                                                  vma_start,
                                                  vma_file_origin },
                  shareable,
                  #[cfg(feature = "vfs-root-read")]
                  handle : Arc::new(Mutex::new(handle)) })
    }
}

#[cfg(feature = "vfs-root-read")]
fn read_handle_exact(handle : &Arc<Mutex<Box<dyn VfsIoHandle>>>,
                     offset : u64,
                     buf : &mut [u8])
                     -> MmResult<()> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = handle.lock()
                      .read_at(offset.checked_add(filled as u64)
                                     .ok_or(MmError::AccessViolation)?,
                               &mut buf[filled..])
                      .map_err(|_| MmError::AccessViolation)?;
        if n == 0 {
            return Err(MmError::AccessViolation);
        }
        filled += n;
    }
    Ok(())
}

impl DemandPageLoader for ElfPathSegmentLoader {
    fn duplicate_box(&self) -> MmResult<Box<dyn DemandPageLoader>> {
        Ok(Box::new(Self { path : self.path
                                      .clone(),
                           params:
                               self.params.clone(),
                           shareable:
                               self.shareable,
                           #[cfg(feature = "vfs-root-read")]
                           handle:
                               self.handle.clone() }))
    }

    fn load_page(&mut self, file_offset : usize, dst : &mut [u8]) -> MmResult<()> {
        self.params
            .fill_page(file_offset, dst, |pos, buf| {
                #[cfg(feature = "vfs-root-read")]
                {
                    read_handle_exact(&self.handle, pos as u64, buf)
                }
                #[cfg(not(feature = "vfs-root-read"))]
                {
                    read_path_exact(&self.path, pos as u64, buf).map_err(|_| {
                                                                    MmError::AccessViolation
                                                                })
                }
            })
    }

    fn load_shared_page(&mut self,
                        file_offset : usize)
                        -> MmResult<Option<api_v0::addr::PhysPageNum>> {
        #[cfg(feature = "vfs-root-read")]
        {
            if !self.shareable {
                return Ok(None);
            }
            let Some(identity) = self.handle
                                     .lock()
                                     .file_content_identity()
            else {
                return Ok(None);
            };
            let ppn = crate::load_or_get_readonly_elf_page(&identity,
                                                           &self.params,
                                                           file_offset,
                                                           |dst| {
                                                               self.params.fill_page(file_offset,dst,|pos,buf|read_handle_exact(&self.handle,pos as u64,buf))
                                                           })?;
            Ok(Some(ppn))
        }
        #[cfg(not(feature = "vfs-root-read"))]
        {
            let _ = file_offset;
            Ok(None)
        }
    }
}
