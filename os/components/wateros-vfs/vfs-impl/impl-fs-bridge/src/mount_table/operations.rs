//! 更新辅助卷和挂载树。挂载、移动和卸载成功后在注册表锁外处理页缓存和代次。
//! 权限传播标记只改变挂载属性，不更换路由身份。
use alloc::{boxed::Box, string::String, sync::Arc, vec::Vec};
use api_v0::{normalize_absolute_path, VfsError, VfsResult};
use fs::{LocalRwFs, SharedFs, SharedRwFs};
use spin::Mutex;
use wateros_base_config::fs::BOOTSTRAP_TMPFS_LIMIT_BYTES;

use super::{
    assert_mount_point_directory_in, join_mount_path, new_mount_identity, rel_under_mount,
    AuxMount, MountEntry, MountNamespace, MountPropagation, NamespaceTarget,
};

fn bump_mount_generation_after_cache_flush() {
    if let Err(e) = crate::reset_file_page_cache() {
        log::warn!("[vfs-bridge] page cache flush before mount_gen bump failed: {:?}",
                   e);
    }
    fs::rootfs::active_impl::bump_mount_generation();
}

pub(super) fn mount_aux_common(ns : &mut MountNamespace,
                               mount_point : &str,
                               fs : AuxMount,
                               device_key : &str,
                               fstype : &'static str,
                               readonly : bool)
                               -> VfsResult<()> {
    let mp = String::from(normalize_absolute_path(mount_point)?.as_str());
    if mp == "/" {
        return Err(VfsError::InvalidPath);
    }
    assert_mount_point_directory_in(ns, mp.as_str())?;
    if ns.is_mount_point(&mp) {
        return Err(VfsError::Exists);
    }
    ns.entries
      .push(MountEntry { mount_point : mp,
                         device : String::from(device_key),
                         fs,
                         identity : new_mount_identity(device_key),
                         readonly,
                         fstype,
                         propagation : MountPropagation::Private });
    Ok(())
}

/// 所有单点挂载共用目录校验、设备身份分配、发布和缓存处理。
fn mount(target : NamespaceTarget,
         path : &str,
         volume : AuxMount,
         device : &str,
         fstype : &'static str,
         readonly : bool)
         -> VfsResult<()> {
    target.update(|ns| mount_aux_common(ns, path, volume, device, fstype, readonly))?;
    bump_mount_generation_after_cache_flush();
    Ok(())
}

pub(crate) fn mount_aux_at_rw(path : &str, fs : SharedRwFs, device : &str) -> VfsResult<()> {
    mount(NamespaceTarget::current(),
          path,
          AuxMount::Rw(fs),
          device,
          "ext4",
          false)
}

pub(crate) fn mount_aux_at_ro(path : &str, fs : SharedFs, device : &str) -> VfsResult<()> {
    mount(NamespaceTarget::current(),
          path,
          AuxMount::Ro(fs),
          device,
          "ext4",
          true)
}

fn mount_tmpfs(target : NamespaceTarget, path : &str, limit : Option<usize>) -> VfsResult<()> {
    let fs = fs::new_ramfs_rw(limit, 0o1777);
    mount(target,
          path,
          AuxMount::Rw(fs),
          "tmpfs",
          "tmpfs",
          false)
}

pub(crate) fn mount_tmpfs_at(path : &str) -> VfsResult<()> { mount_tmpfs_at_with_limit(path, None) }

pub(crate) fn mount_tmpfs_at_with_limit(path : &str, limit : Option<usize>) -> VfsResult<()> {
    mount_tmpfs(NamespaceTarget::current(), path, limit)
}

pub(crate) fn mount_bootstrap_tmpfs_at(path : &str) -> VfsResult<()> {
    mount_tmpfs(NamespaceTarget::Bootstrap,
                path,
                Some(BOOTSTRAP_TMPFS_LIMIT_BYTES))
}

pub(crate) fn mount_cgroup_at(mount_point : &str, v2 : bool, options : &str) -> VfsResult<()> {
    let tmp = crate::tmpfs::TmpFs::new_cgroup(v2, options).map_err(crate::map_fs_err)?;
    let fs : SharedRwFs = Arc::new(Mutex::new(LocalRwFs::new(Box::new(tmp))));
    let fstype = if v2 { "cgroup2" } else { "cgroup" };
    mount(NamespaceTarget::current(),
          mount_point,
          AuxMount::Rw(fs),
          "cgroup",
          fstype,
          false)
}

pub(crate) fn mount_securityfs_at(path : &str) -> VfsResult<()> {
    mount(NamespaceTarget::current(),
          path,
          AuxMount::PseudoSecurity,
          "securityfs",
          "securityfs",
          true)
}

fn mount_proc(target : NamespaceTarget, path : &str) -> VfsResult<()> {
    mount(target,
          path,
          AuxMount::PseudoProc,
          "proc",
          "proc",
          true)
}

pub fn mount_aux_proc_at(path : &str) -> VfsResult<()> {
    mount_proc(NamespaceTarget::current(), path)
}

pub fn mount_bootstrap_proc_at(path : &str) -> VfsResult<()> {
    mount_proc(NamespaceTarget::Bootstrap, path)
}

fn mount_sys(target : NamespaceTarget, path : &str) -> VfsResult<()> {
    mount(target,
          path,
          AuxMount::PseudoSys,
          "sysfs",
          "sysfs",
          true)
}

pub fn mount_aux_sys_at(path : &str) -> VfsResult<()> {
    mount_sys(NamespaceTarget::current(), path)
}

pub fn mount_bootstrap_sys_at(path : &str) -> VfsResult<()> {
    mount_sys(NamespaceTarget::Bootstrap, path)
}

pub(crate) fn mount_bind_at(source : &str, target : &str, recursive : bool) -> VfsResult<()> {
    let source = String::from(normalize_absolute_path(source)?.as_str());
    let target = String::from(normalize_absolute_path(target)?.as_str());
    if target == "/" {
        return Err(VfsError::InvalidPath);
    }
    NamespaceTarget::current().update(|ns| {
                                  if ns.bind_forbidden(source.as_str()) {
                                      return Err(VfsError::InvalidPath);
                                  }
                                  assert_mount_point_directory_in(ns, target.as_str())?;
                                  if ns.is_mount_point(target.as_str()) {
                                      return Err(VfsError::Exists);
                                  }
                                  if recursive {
                                      recursive_bind(ns, source.as_str(), target.as_str())?;
                                  } else {
                                      ns.entries
                                        .push(MountEntry { mount_point : target,
                                                           device : String::from("bind"),
                                                           fs : AuxMount::Bind { source },
                                                           identity:
                                                               new_mount_identity("bind"),
                                                           readonly : false,
                                                           fstype : "bind",
                                                           propagation:
                                                               MountPropagation::Private });
                                  }
                                  Ok(())
                              })?;
    bump_mount_generation_after_cache_flush();
    Ok(())
}

fn recursive_bind(ns : &mut MountNamespace,
                  source_root : &str,
                  target_root : &str)
                  -> VfsResult<()> {
    let mut pairs : Vec<(String, String)> = Vec::new();
    pairs.push((String::from(source_root), String::from(target_root)));
    let mut mounts : Vec<String> = ns.entries
                                     .iter()
                                     .filter_map(|e| {
                                         if ns.is_under_mount(e.mount_point
                                                               .as_str(),
                                                              source_root) &&
                                            e.mount_point != source_root
                                         {
                                             Some(e.mount_point
                                                   .clone())
                                         } else {
                                             None
                                         }
                                     })
                                     .collect();
    mounts.sort_by_key(|p| p.len());
    for mp in mounts {
        let rel = rel_under_mount(mp.as_str(), source_root);
        let dst = join_mount_path(target_root, rel.as_str());
        pairs.push((mp, dst));
    }
    for (src, dst) in pairs {
        if ns.is_mount_point(dst.as_str()) {
            continue;
        }
        assert_mount_point_directory_in(ns, dst.as_str())?;
        ns.entries
          .push(MountEntry { mount_point : dst,
                             device : String::from("bind"),
                             fs : AuxMount::Bind { source : src.clone() },
                             identity : new_mount_identity("bind"),
                             readonly : false,
                             fstype : "bind",
                             propagation : MountPropagation::Private });
    }
    Ok(())
}

pub(crate) fn set_mount_propagation(mount_point : &str,
                                    propagation : MountPropagation,
                                    recursive : bool)
                                    -> VfsResult<()> {
    let mp = String::from(normalize_absolute_path(mount_point)?.as_str());
    NamespaceTarget::current().update(|ns| {
                                  if !ns.is_mount_point(mp.as_str()) {
                                      return Err(VfsError::NotFound);
                                  }
                                  let targets : Vec<String> = if recursive {
                                      ns.entries
                                        .iter()
                                        .filter_map(|e| {
                                            if e.mount_point == mp ||
                                               ns.is_under_mount(e.mount_point
                                                                  .as_str(),
                                                                 mp.as_str())
                                            {
                                                Some(e.mount_point
                                                      .clone())
                                            } else {
                                                None
                                            }
                                        })
                                        .collect()
                                  } else {
                                      alloc::vec![mp.clone()]
                                  };
                                  for target in targets {
                                      if let Some(ent) = ns.exact_mount_mut(target.as_str()) {
                                          ent.propagation = propagation;
                                      }
                                  }
                                  Ok(())
                              })
}

pub(crate) fn move_mount_at(source : &str, target : &str) -> VfsResult<()> {
    let source = String::from(normalize_absolute_path(source)?.as_str());
    let target = String::from(normalize_absolute_path(target)?.as_str());
    if source == "/" || target == "/" {
        return Err(VfsError::InvalidPath);
    }
    NamespaceTarget::current().update(|ns| {
                                  if !ns.is_mount_point(source.as_str()) {
                                      return Err(VfsError::NotFound);
                                  }
                                  if ns.is_under_mount(target.as_str(), source.as_str()) {
                                      return Err(VfsError::InvalidPath);
                                  }
                                  if ns.is_mount_point(target.as_str()) {
                                      return Err(VfsError::Exists);
                                  }
                                  assert_mount_point_directory_in(ns, target.as_str())?;
                                  let prefix = source.clone();
                                  let mut renames : Vec<(String, String)> = Vec::new();
                                  for ent in ns.entries.iter() {
                                      if ent.mount_point == prefix {
                                          renames.push((ent.mount_point
                                                           .clone(),
                                                        target.clone()));
                                      } else if ns.is_under_mount(&ent.mount_point, &prefix) {
                                          let rest = ent.mount_point
                                                        .strip_prefix(&prefix)
                                                        .unwrap_or("");
                                          renames.push((ent.mount_point
                                                           .clone(),
                                                        join_mount_path(target.as_str(), rest)));
                                      }
                                  }
                                  for (old, new) in renames {
                                      if let Some(ent) = ns.exact_mount_mut(old.as_str()) {
                                          ent.mount_point = new;
                                      }
                                  }
                                  Ok(())
                              })?;
    bump_mount_generation_after_cache_flush();
    Ok(())
}

pub(crate) fn remount_aux_readonly(mount_point : &str) -> VfsResult<()> {
    let mp = String::from(normalize_absolute_path(mount_point)?.as_str());
    NamespaceTarget::current().update(|ns| {
                                  let ent = ns.exact_mount_mut(mp.as_str())
                                              .ok_or(VfsError::NotFound)?;
                                  if !matches!(ent.fs, AuxMount::Rw(_)) {
                                      return Err(VfsError::InvalidPath);
                                  }
                                  ent.readonly = true;
                                  Ok(())
                              })?;
    bump_mount_generation_after_cache_flush();
    Ok(())
}

pub(super) fn remove_mount(ns : &mut MountNamespace, path : &str) -> VfsResult<()> {
    let pos = ns.entries
                .iter()
                .position(|entry| entry.mount_point == path)
                .ok_or(VfsError::NotFound)?;
    ns.entries
      .remove(pos);
    Ok(())
}

pub(crate) fn unmount_aux_at(mount_point : &str, _detach : bool) -> VfsResult<()> {
    let mp = normalize_absolute_path(mount_point)?;
    if mp.as_str() == "/" {
        return Err(VfsError::InvalidPath);
    }
    NamespaceTarget::current().update(|ns| remove_mount(ns, mp.as_str()))?;
    bump_mount_generation_after_cache_flush();
    Ok(())
}
