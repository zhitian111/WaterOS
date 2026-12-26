//! 为已经可写的卷构造根只读视图。内存根与换根后的块卷均共享原有对象，避免重复挂载。

use alloc::{boxed::Box, string::String, sync::Arc, vec::Vec};
use api_v0::{
    FsDirEntry, FsError, FsMetadata, FsNodeType, FsResult, LocalFs, ReadOnlyFs, SharedFs,
    SharedRwFs,
};
use driver_block_api_v0::SharedBlockDevice;
use spin::Mutex;

struct ReadView(SharedRwFs);

impl ReadOnlyFs for ReadView {
    fn mount(&mut self, _device : SharedBlockDevice) -> FsResult<()> { Err(FsError::Unsupported) }
    fn is_mounted(&self) -> bool {
        self.0
            .lock()
            .is_mounted()
    }
    fn exists(&self, path : &str) -> FsResult<bool> {
        self.0
            .lock()
            .exists(path)
    }
    fn metadata(&self, path : &str) -> FsResult<FsMetadata> {
        self.0
            .lock()
            .metadata(path)
    }
    fn read(&self, path : &str) -> FsResult<Vec<u8>> {
        self.0
            .lock()
            .read(path)
    }
    fn read_range(&self, path : &str, offset : u64, buf : &mut [u8]) -> FsResult<usize> {
        self.0
            .lock()
            .read_range(path, offset, buf)
    }
    fn read_dir(&self, path : &str) -> FsResult<Vec<FsDirEntry>> {
        self.0
            .lock()
            .read_dir(path)
    }
    fn read_symlink(&self, path : &str) -> FsResult<Vec<u8>> {
        self.0
            .lock()
            .read_symlink(path)
    }
}

fn read_view(root : &SharedRwFs) -> SharedFs {
    Arc::new(Mutex::new(LocalFs::new(Box::new(ReadView(root.clone())))))
}

/// 安装已完整解包的启动 ramfs，保留探测到的块卷实现供后续 mount 使用。
/// 现有根不会被覆盖，失败时不发布部分视图。
pub fn install_ramfs_root(root : SharedRwFs) -> FsResult<()> {
    if root.lock()
           .metadata("/")?
           .node_type !=
       FsNodeType::Directory
    {
        return Err(FsError::InvalidPath);
    }
    rootfs::active_impl::install_ramfs_root(read_view(&root), root)
}

/// 仅供 VFS 在初始 ramfs 上换根时调用。调用方先验证 RW 块卷并同步页缓存，
/// 然后在挂载表锁内发布该卷，最后在锁外释放返回的旧根。
pub fn replace_ramfs_root(root : SharedRwFs, device : String) -> FsResult<SharedRwFs> {
    rootfs::active_impl::replace_ramfs_root(read_view(&root), root, device)
}

/// 检查安装内存根所用的两种句柄共享 inode 和卷生命周期，不触碰全局启动根。
#[cfg(all(feature = "self_test", feature = "impl-ramfs"))]
pub(crate) fn self_test() {
    let rw = crate::new_ramfs_rw(None, 0o755);
    let weak = Arc::downgrade(&rw);
    let ro = read_view(&rw);
    rw.lock()
      .write_regular_file("/init", b"init")
      .expect("ramfs root self-test write");
    drop(rw);
    let mut buf = [0; 3];
    assert_eq!(ro.lock()
                 .read_range("/init", 1, &mut buf),
               Ok(3));
    assert_eq!(&buf, b"nit");
    drop(ro);
    assert!(weak.upgrade()
                .is_none());
}
