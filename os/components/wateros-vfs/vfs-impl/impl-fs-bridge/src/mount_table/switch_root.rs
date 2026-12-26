//! 初始 ramfs 向已经挂载的块卷交接。根卷由 FS 全局持有，只允许单进程启动期换根。

use super::*;

/// 只保留新根内的子挂载。bind 使用物理路径作为源，不能让旧根中的路径误指向新卷。
fn rebase_namespace(ns : &MountNamespace, source : &str) -> VfsResult<MountNamespace> {
    let root = ns.exact_mount(source)
                 .ok_or(VfsError::NotFound)?;
    let mut next = MountNamespace { promoted_root : Some(root.identity),
                                    entries : Vec::new() };
    for entry in &ns.entries {
        if entry.mount_point == source || !ns.is_under_mount(&entry.mount_point, source) {
            continue;
        }
        let mut child = entry.clone();
        child.mount_point = rel_under_mount(&entry.mount_point, source);
        if let AuxMount::Bind { source: path } = &mut child.fs {
            if !ns.is_under_mount(path, source) {
                return Err(VfsError::Unsupported);
            }
            *path = rel_under_mount(path, source);
        }
        next.entries
            .push(child);
    }
    Ok(next)
}

/// 将规范化源挂载提升为全局根，保留挂载 ID 和子挂载。仅供 VFS 的 cwd 切换路径调用。
/// 仅允许初始化期间的单线程 PID 1 调用，普通进程的独立挂载命名空间不能替换全局根。
pub fn switch_root(source : &str) -> VfsResult<()> {
    if source == "/" || !fs::rootfs::active_impl::is_ramfs_root() {
        return Err(VfsError::InvalidPath);
    }
    let process = task::current_process_snapshot().ok_or(VfsError::NoTask)?;
    if process.pid.raw() != 1 {
        return Err(VfsError::OperationNotPermitted);
    }
    if process.task_count != 1 || task::all_process_pids().len() != 1 {
        return Err(VfsError::Busy);
    }

    let previous = mount_namespace_snapshot();
    let mount = previous.exact_mount(source)
                        .ok_or(VfsError::NotFound)?;
    if mount.readonly {
        return Err(VfsError::ReadOnlyFs);
    }
    let AuxMount::Rw(root) = &mount.fs else {
        return Err(VfsError::Unsupported);
    };
    if mount.fstype != "ext4" {
        return Err(VfsError::Unsupported);
    }
    assert_mount_point_directory_in(&previous, source)?;
    let next = Arc::new(rebase_namespace(&previous, source)?);

    // I/O 必须走旧路径，在挂载表锁外完成。失败时根卷和挂载表保持原状。
    crate::path_ops::flush_all_pages()?;
    root.lock()
        .sync()
        .map_err(crate::map_fs_err)?;
    let mut reg = MOUNT_NS_REGISTRY.exclusive_access();
    let ns = reg.namespace_slot_mut(process.leader_task_id)
                .ok_or(VfsError::NoTask)?;
    if !Arc::ptr_eq(ns, &previous) {
        return Err(VfsError::Busy);
    }
    let old_root =
        fs::replace_ramfs_root(root.clone(), mount.device.clone()).map_err(crate::map_fs_err)?;
    *ns = next.clone();
    let old_bootstrap = BOOTSTRAP_MOUNT_NS.lock()
                                          .replace(next);
    drop(reg);
    // 现有读者持有的快照仍有效。后续查询按新代次重建缓存。
    drop(old_bootstrap);
    // 仍有稳定 inode 租约时由最后一个持有者释放旧卷。
    drop(old_root);
    Ok(())
}

/// 仅使用局部快照，覆盖挂载 ID、完整路径边界、子挂载、bind 重定位及错误回滚。
#[cfg(feature = "self_test")]
pub(crate) fn switch_root_self_test() {
    let mut id = 1;
    let mut entry = |path : &str, fs : AuxMount| {
        id += 1;
        MountEntry { mount_point : String::from(path),
                     device : String::from("test"),
                     identity : MountIdentity { device_major : 0,
                                                device_minor : 1,
                                                mount_id : id },
                     fs,
                     readonly : false,
                     fstype : "test",
                     propagation : MountPropagation::Private }
    };
    let mut ns = MountNamespace::default();
    ns.entries
      .push(entry("/new",
                  AuxMount::Rw(fs::new_ramfs_rw(None, 0o755))));
    ns.entries
      .push(entry("/new/proc", AuxMount::PseudoProc));
    ns.entries
      .push(entry("/newer", AuxMount::PseudoSys));
    ns.entries
      .push(entry("/new/alias",
                  AuxMount::Bind { source : String::from("/new/proc") }));
    let next = rebase_namespace(&ns, "/new").expect("rebase initramfs namespace");
    assert_eq!(next.promoted_root,
               Some(ns.entries[0].identity));
    assert_eq!(next.entries.len(), 2);
    assert!(matches!(resolve_material_route(&next, "/alias/1"),
                     Ok(FsRoute::PseudoProc { rel, .. }) if rel == "/1"));
    assert!(matches!(rebase_namespace(&ns, "/missing"),
                     Err(VfsError::NotFound)));
    ns.entries
      .push(entry("/new/bad",
                  AuxMount::Bind { source : String::from("/newer") }));
    assert!(matches!(rebase_namespace(&ns, "/new"),
                     Err(VfsError::Unsupported)));
    assert!(ns.is_mount_point("/new/proc"));
}
