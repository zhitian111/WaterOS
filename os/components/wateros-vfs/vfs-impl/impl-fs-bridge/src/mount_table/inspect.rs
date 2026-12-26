//! statfs 和 /proc/mounts 的观察视图。输出行时不持有任务注册表锁。
use alloc::{string::String, sync::Arc, vec::Vec};
use api_v0::normalize_absolute_path;
use fs::procfs::api::ProcMountLine;

use super::{
    bootstrap_mount_namespace_snapshot, mount_namespace_snapshot, resolve_material_route,
    root_mount_device, AuxMount, FsRoute, MountEntry, MountNamespace, MOUNT_NS_REGISTRY,
};

/// 只读枚举不会替未初始化任务创建绑定。
fn visible_namespace() -> Arc<MountNamespace> {
    task::current_task_id().and_then(|task| {
                               MOUNT_NS_REGISTRY.exclusive_access()
                                                .namespace_for(task)
                                                .cloned()
                           })
                           .unwrap_or_else(bootstrap_mount_namespace_snapshot)
}

pub(crate) fn mount_statfs_magic(abs : &str) -> Option<isize> {
    let Ok(abs) = normalize_absolute_path(abs) else {
        return None;
    };
    // 与 resolve_route 使用同一套快照（含惰性初始化兜底）：per-task 命名空间
    // 可能尚未从 bootstrap 命名空间同步 /proc 等早期挂载，直接查 registry 会
    // 漏掉挂载条目，导致 statfs 回退到 ext4 魔数（systemd 据此误报 /proc
    // 未挂载）。
    let ns = mount_namespace_snapshot();
    let Some(ent) = ns.longest_match(abs.as_str()) else {
        // BusyBox switch_root 检查根文件系统类型。普通块根继续使用原有 ext4 缺省值。
        return fs::rootfs::active_impl::is_ramfs_root().then_some(0x8584_58F6);
    };
    Some(match ent.fstype {
        "tmpfs" => 0x0102_1994,
        "cgroup" => 0x0027_E0EB,
        "cgroup2" => 0x6367_7270,
        "proc" => 0x9FA0,
        "sysfs" => 0x6265_6572,
        "securityfs" => 0x7363_6673,
        "bind" => mount_statfs_magic_for_path(&ns, abs.as_str()).unwrap_or(0xEF53),
        _ => 0xEF53,
    })
}

fn mount_statfs_magic_for_path(ns : &MountNamespace, abs : &str) -> Option<isize> {
    let route = resolve_material_route(ns, abs).ok()?;
    let path = match route {
        FsRoute::Root { abs, .. } => abs,
        FsRoute::AuxRw { .. } | FsRoute::AuxRo { .. } => return Some(0xEF53),
        FsRoute::PseudoProc { .. } => return Some(0x9FA0),
        FsRoute::PseudoSys { .. } => return Some(0x6265_6572),
        FsRoute::PseudoSecurity { .. } => return Some(0x7363_6673),
    };
    mount_statfs_magic(path.as_str())
}

pub fn is_proc_mounted_at(mount_point : &str) -> bool {
    let Ok(mp) = normalize_absolute_path(mount_point) else {
        return false;
    };
    visible_namespace().exact_mount(mp.as_str())
                       .is_some_and(|entry| matches!(entry.fs, AuxMount::PseudoProc))
}

pub fn is_mount_point(mount_point : &str) -> bool {
    let Ok(mp) = normalize_absolute_path(mount_point) else {
        return false;
    };
    mount_namespace_snapshot().is_mount_point(mp.as_str())
}

fn device_for(entry : &MountEntry) -> String {
    match entry.fs {
        AuxMount::Bind { ref source } => source.clone(),
        _ => entry.device.clone(),
    }
}

pub fn list_proc_mount_lines() -> Vec<ProcMountLine> {
    let mut out = Vec::new();
    if fs::rootfs::active_impl::root_rw_fs().is_some() {
        out.push(ProcMountLine { device : root_mount_device(),
                                 mount_point : String::from("/"),
                                 fstype : String::from(if fs::rootfs::active_impl::is_ramfs_root() {
                                                           "ramfs"
                                                       } else {
                                                           "ext4"
                                                       }),
                                 readonly : false });
    }
    for entry in &visible_namespace().entries {
        out.push(ProcMountLine { device : device_for(entry),
                                 mount_point : entry.mount_point
                                                    .clone(),
                                 fstype : String::from(entry.fstype),
                                 readonly : entry.readonly });
    }
    out
}
