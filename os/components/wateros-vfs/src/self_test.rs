//! BSP 在启动用户态和发布 initramfs 之前运行。此时没有其它根卷发布者。
//! 每次只安装自己创建的 ramfs，测试完成或返回错误后都回收根与页缓存。

use alloc::sync::Arc;

use fs::rootfs::{active_impl::KernelRootFsManager, RootFsManager};

use super::active_impl;
use super::api::*;

fn check(condition : bool) -> VfsResult<()> {
    if condition {
        Ok(())
    } else {
        Err(VfsError::Io)
    }
}

/// install 的空槽检查保护已有根。每个用例都重新建卷，文件名和执行顺序互不依赖。
fn with_ramfs(test : impl FnOnce() -> VfsResult<()>) -> VfsResult<()> {
    let root = fs::new_ramfs_rw(None, 0o755);
    let weak = Arc::downgrade(&root);
    fs::install_ramfs_root(root).map_err(|err| match err {
                                    fs::FsError::Exists => VfsError::Exists,
                                    _ => VfsError::Io,
                                })?;
    let result = test();
    // 测试闭包中的所有句柄、读租约和会话均已释放，仍沿原挂载代次处理页缓存。
    let cleanup = impl_fs_bridge::reset_file_page_cache();
    KernelRootFsManager.clear_root_fs();
    check(weak.upgrade()
              .is_none() &&
          fs::root_rw_fs().is_none())?;
    cleanup?;
    result
}

fn with_file(name : &str,
             data : &[u8],
             test : impl FnOnce(&str) -> VfsResult<()>)
             -> VfsResult<()> {
    with_ramfs(|| {
        let backend = active_impl::backend();
        let mut session = backend.mount_rw_session(VfsFsKind::RamFs)?;
        session.write_regular_file_at_root(name, data)?;
        let path = alloc::format!("/{name}");
        let result = test(&path);
        impl_fs_bridge::unlink_path(&path, false)?;
        check(!backend.exists(&path)?)?;
        result
    })
}

fn mkdir() -> VfsResult<()> {
    with_ramfs(|| {
        let backend = active_impl::backend();
        let mut session = backend.mount_rw_session(VfsFsKind::RamFs)?;
        let path = "/directory";
        session.mkdir(path, 0o755)?;
        let metadata = backend.metadata(path);
        session.rmdir(path)?;
        check(!backend.exists(path)? && metadata?.node_type == VfsNodeType::Directory)
    })
}

/// 定位读写都不能推进顺序偏移。中间不能用 seek 掩盖 write_at 的错误。
fn positional_io(path : &str) -> VfsResult<()> {
    let flags = VfsOpenFlags(VfsOpenFlags::READ | VfsOpenFlags::WRITE);
    let mut file = active_impl::backend().open(path, flags)?;
    check(file.write_at(0, b"hello")? == 5 && file.write_at(5, b" world")? == 6)?;
    check(file.seek(0, VfsSeekWhence::Cur)? == 0)?;
    let mut buf = [0; 11];
    check(file.read_at(0, &mut buf)? == buf.len() && &buf == b"hello world")?;
    let mut seq = [0; 2];
    check(file.read(&mut seq)? == seq.len() && &seq == b"he")?;
    file.close()
}

fn open_read_seek(path : &str) -> VfsResult<()> {
    let mut file = active_impl::backend().open(path, VfsOpenFlags::read())?;
    let mut buf = [0; 16];
    let n = file.read(&mut buf)?;
    check(&buf[..n] == b"open-smoke" &&
          file.metadata()?
              .size ==
          n as u64)?;
    check(file.seek(0, VfsSeekWhence::Set)? == 0)?;
    check(file.read(&mut buf[..1])? == 1 && buf[0] == b'o')?;
    file.close()
}

fn read_byte(file : &mut dyn VfsIoHandle, expected : u8) -> VfsResult<()> {
    let mut byte = [0];
    check(file.read(&mut byte)? == 1 && byte[0] == expected)
}

const O_NONBLOCK : u32 = 0o4000;

/// 真正经过 fd 表的 dup 和 fork。只使用局部表，绝不碰运行任务的描述符。
#[cfg(feature = "impl-fd-session")]
fn descriptor_aliases(path : &str) -> VfsResult<()> {
    use impl_fd_session::{PerTaskFdRegistry, SharedIoHandle};

    let mut registry = PerTaskFdRegistry::new();
    let (parent, child) = (10, 11);
    let file = active_impl::backend().open(path, VfsOpenFlags::read())?;
    let source = SharedIoHandle::new(file, false);
    let weak = source.downgrade();
    let fd = registry.install_fd(parent, &source, 0, true)?;
    drop(source);
    let alias = registry.dup_fd_for_task(parent, fd, 0, false)?;
    check(registry.copy_fd_table_from_parent(child, parent)
                  .is_empty())?;
    check(registry.get_fd_flags(parent, fd)? == 1 && registry.get_fd_flags(child, alias)? == 0)?;

    registry.io_handle_for_task(parent, fd)?
            .with_io(|file| read_byte(file, b'a'))?;
    registry.io_handle_for_task(parent, alias)?
            .with_io(|file| {
                read_byte(file, b'b')?;
                file.set_open_status_flags(O_NONBLOCK)
            })?;
    registry.take_fd_for_close(parent, fd)?
            .close()?;
    registry.take_fd_for_close(parent, alias)?
            .close()?;
    let inherited = registry.take_fd_for_close(child, fd)?;
    check(inherited.downgrade()
                   .identity() ==
          weak.identity())?;
    inherited.with_io(|file| {
                 check(file.open_status_flags() & O_NONBLOCK != 0)?;
                 read_byte(file, b'c')
             })?;
    inherited.close()?;
    registry.take_fd_for_close(child, alias)?
            .close()?;
    check(weak.is_expired())
}

/// 临时 I/O 句柄离开 OFD 锁后使用。它共享文件状态，但不会分配描述符。
fn temporary_handle(path : &str) -> VfsResult<()> {
    let backend = active_impl::backend();
    let mut first = backend.open(path, VfsOpenFlags::read())?;
    let mut temporary = first.duplicate()?;
    read_byte(first.as_mut(), b'a')?;
    read_byte(temporary.as_mut(), b'b')?;
    temporary.set_open_status_flags(O_NONBLOCK)?;
    temporary.close()?;
    check(first.open_status_flags() & O_NONBLOCK != 0)?;
    read_byte(first.as_mut(), b'c')?;
    let mut independent = backend.open(path, VfsOpenFlags::read())?;
    check(independent.open_status_flags() & O_NONBLOCK == 0)?;
    read_byte(independent.as_mut(), b'a')?;
    independent.close()?;
    first.close()
}

/// 只有 finish 提交已复制字节，取消和零进度故障不得消费数据。
fn prepared_read(path : &str) -> VfsResult<()> {
    let backend = active_impl::backend();
    let mut handle = backend.open(path,
                                  VfsOpenFlags(VfsOpenFlags::READ | VfsOpenFlags::WRITE))?;
    let mut temporary = handle.duplicate()?;
    let lease = handle.prepare_read(3)?
                      .acquire()?;
    check(lease.bytes() == b"abc")?;
    check(matches!(temporary.prepare_read(1),
                   Err(VfsError::Busy)) &&
          temporary.seek(0, VfsSeekWhence::Cur) == Err(VfsError::Busy) &&
          temporary.write(b"q") == Err(VfsError::Busy))?;

    let mut independent = backend.open(path, VfsOpenFlags::read())?;
    let independent_lease = independent.prepare_read(1)?
                                       .acquire()?;
    check(independent_lease.bytes() == b"a")?;
    drop(independent_lease);
    independent.close()?;
    check(lease.finish(VfsCopyProgress { copied : 1,
                                         complete : false })? ==
          VfsReadFinish::Bytes(1))?;
    check(temporary.seek(0, VfsSeekWhence::Cur)? == 1)?;

    let cancelled = handle.prepare_read(2)?
                          .acquire()?;
    check(cancelled.bytes() == b"bc")?;
    drop(cancelled);
    check(handle.seek(0, VfsSeekWhence::Cur)? == 1)?;
    let faulted = handle.prepare_read(2)?
                        .acquire()?;
    check(faulted.finish(VfsCopyProgress { copied : 0,
                                           complete : false })? ==
          VfsReadFinish::Fault)?;
    check(handle.seek(0, VfsSeekWhence::Cur)? == 1)?;

    let complete = handle.prepare_read(8)?
                         .acquire()?;
    check(complete.bytes() == b"bcd")?;
    check(complete.finish(VfsCopyProgress { copied : 3,
                                            complete : true })? ==
          VfsReadFinish::Bytes(3))?;
    check(handle.seek(0, VfsSeekWhence::Cur)? == 4)?;
    let eof = handle.prepare_read(1)?
                    .acquire()?;
    check(eof.bytes()
             .is_empty())?;
    check(eof.finish(VfsCopyProgress { copied : 0,
                                       complete : true })? ==
          VfsReadFinish::Bytes(0))?;
    temporary.close()?;
    handle.close()
}

pub(super) fn run() {
    // 故意在任何文件打开测试之前检查读租约，避免依赖前一项的文件或缓存。
    with_file("prepared", b"abcd", prepared_read).expect("VFS prepared read");
    #[cfg(feature = "impl-fd-session")]
    with_file("aliases", b"abcd", descriptor_aliases).expect("VFS dup/fork");
    with_file("temporary", b"abcd", temporary_handle).expect("VFS temporary I/O handle");
    with_file("positional", b"", positional_io).expect("VFS read_at/write_at");
    with_file("open", b"open-smoke", open_read_seek).expect("VFS open/seek");
    with_file("verify", b"vfs-smoke", |path| {
        check(active_impl::backend().read(path)? == b"vfs-smoke")
    }).expect("VFS RW readback");
    mkdir().expect("VFS mkdir/rmdir");
    let backend = active_impl::backend();
    assert_eq!(backend.exists("/dev/null"), Ok(true));
    assert_eq!(backend.metadata("/dev/null")
                      .expect("VFS /dev/null")
                      .mode,
               0o20666);
    log::info!("[vfs] self_test ramfs file and device checks passed");
}
