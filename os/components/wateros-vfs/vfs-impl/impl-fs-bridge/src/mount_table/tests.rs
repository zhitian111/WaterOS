//! 使用局部挂载表，覆盖无根启动、挂载点边界、失败回滚和过期快照冲突。
use super::operations::{mount_aux_common, remove_mount};
use super::*;

pub(crate) fn mount_table_self_test() -> VfsResult<()> {
    let fs = fs::new_ramfs_rw(None, 0o755);
    fs.lock()
      .mkdir("/child", 0o755)
      .map_err(crate::map_fs_err)?;
    let parent = MountEntry { mount_point : String::from("/test"),
                              device : String::from("tmpfs"),
                              fs : AuxMount::Rw(fs),
                              identity : new_mount_identity("tmpfs"),
                              readonly : false,
                              fstype : "tmpfs",
                              propagation : MountPropagation::Private };
    let previous = Arc::new(MountNamespace { entries : alloc::vec![parent],
                                             promoted_root : None });
    let attach = |ns : &mut MountNamespace| {
        let volume = AuxMount::Rw(fs::new_ramfs_rw(None, 0o755));
        mount_aux_common(ns,
                         "/test/child",
                         volume,
                         "tmpfs",
                         "tmpfs",
                         false)
    };
    let failed = previous.changed(|ns| {
                             attach(ns)?;
                             attach(ns)
                         });
    assert!(matches!(failed, Err(VfsError::Exists)));
    assert_eq!(previous.entries
                       .len(),
               1);

    let next = previous.changed(attach)?;
    let stale = previous.changed(|ns| remove_mount(ns, "/test"))?;
    let mut slot = previous.clone();
    previous.publish(&mut slot, &next)?;
    assert_eq!(previous.publish(&mut slot, &stale),
               Err(VfsError::Busy));
    let first = slot.entries[0].identity;
    let second = slot.entries[1].identity;
    assert_eq!(first.device_minor, second.device_minor);
    assert_ne!(first.mount_id, second.mount_id);
    assert!(matches!(resolve_material_route(&slot, "/test/child/x")?,
                     FsRoute::AuxRw { rel, identity, .. } if rel == "/x" && identity == second));
    assert!(matches!(resolve_material_route(&slot, "/test/childish")?,
                     FsRoute::AuxRw { rel, identity, .. } if rel == "/childish" && identity == first));
    let unmounted = slot.changed(|ns| remove_mount(ns, "/test/child"))?;
    assert_eq!(unmounted.entries
                        .len(),
               1);
    assert!(slot.is_mount_point("/test/child"));
    Ok(())
}
