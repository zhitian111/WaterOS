//! 路由只依赖调用开始时取得的命名空间快照。展开 bind 时沿物理源路径继续匹配，
//! 限制跳转次数，避免循环别名在内核中无限重试。
use super::{mount_namespace_snapshot, root_identity, AuxMount, MountIdentity, MountNamespace};
use alloc::string::String;
use api_v0::{normalize_absolute_path, VfsError, VfsResult};
use fs::{FsNodeType, SharedFs, SharedRwFs};

/// 路径路由：根卷相对路径，或辅助卷 + 卷内相对路径，或 procfs 伪挂载。
pub(crate) enum FsRoute {
    Root {
        abs : String,
        identity : MountIdentity,
    },
    AuxRw {
        fs : SharedRwFs,
        rel : String,
        identity : MountIdentity,
        readonly : bool,
    },
    AuxRo {
        fs : SharedFs,
        rel : String,
        identity : MountIdentity,
    },
    PseudoProc {
        rel : String,
        identity : MountIdentity,
    },
    PseudoSys {
        rel : String,
        identity : MountIdentity,
    },
    PseudoSecurity {
        rel : String,
        identity : MountIdentity,
    },
}

pub(super) fn rel_under_mount(full : &str, mount_point : &str) -> String {
    if full == mount_point {
        return String::from("/");
    }
    let rest = full.strip_prefix(mount_point)
                   .unwrap_or(full);
    if rest.is_empty() {
        String::from("/")
    } else if rest.starts_with('/') {
        String::from(rest)
    } else {
        alloc::format!("/{}", rest)
    }
}

pub(super) fn join_mount_path(mount : &str, rel : &str) -> String {
    if rel == "/" {
        return String::from(mount);
    }
    let mount = mount.trim_end_matches('/');
    alloc::format!("{mount}{rel}")
}

const BIND_CHAIN_LIMIT : usize = 32;

pub(super) fn resolve_material_route(ns : &MountNamespace, abs : &str) -> VfsResult<FsRoute> {
    let mut current = String::from(normalize_absolute_path(abs)?.as_str());
    for _ in 0..BIND_CHAIN_LIMIT {
        let Some(ent) = ns.longest_match(current.as_str()) else {
            return Ok(FsRoute::Root { abs : current,
                                      identity : ns.promoted_root
                                                   .unwrap_or_else(root_identity) });
        };
        let rel = rel_under_mount(current.as_str(),
                                  ent.mount_point
                                     .as_str());
        match &ent.fs {
            AuxMount::Bind { source } => {
                current = join_mount_path(source.as_str(), rel.as_str());
                continue;
            }
            AuxMount::Rw(fs) => {
                return Ok(FsRoute::AuxRw { fs : fs.clone(),
                                           rel,
                                           identity : ent.identity,
                                           readonly : ent.readonly });
            }
            AuxMount::Ro(fs) => {
                return Ok(FsRoute::AuxRo { fs : fs.clone(),
                                           rel,
                                           identity : ent.identity });
            }
            AuxMount::PseudoProc => {
                return Ok(FsRoute::PseudoProc { rel,
                                                identity : ent.identity });
            }
            AuxMount::PseudoSys => {
                return Ok(FsRoute::PseudoSys { rel,
                                               identity : ent.identity });
            }
            AuxMount::PseudoSecurity => {
                return Ok(FsRoute::PseudoSecurity { rel,
                                                    identity : ent.identity });
            }
        }
    }
    Err(VfsError::InvalidPath)
}

pub(crate) fn resolve_route(path : &str) -> VfsResult<FsRoute> {
    let ns = mount_namespace_snapshot();
    resolve_material_route(&ns, path)
}

/// 写路径、带 `O_CREAT`/`O_WRONLY` 的 open 等须先调用；RO / procfs 返回 [`VfsError::ReadOnlyFs`]。
pub fn assert_path_writable(path : &str) -> VfsResult<()> {
    match resolve_route(path)? {
        FsRoute::AuxRw { readonly: true, .. } |
        FsRoute::AuxRo { .. } |
        FsRoute::PseudoProc { .. } |
        FsRoute::PseudoSys { .. } |
        FsRoute::PseudoSecurity { .. } => Err(VfsError::ReadOnlyFs),
        _ => Ok(()),
    }
}

/// 在已持有的 `ns` 上校验挂载点目录，不调用 [`resolve_route`]（避免 mount 表锁重入）。
pub(super) fn assert_mount_point_directory_in(ns : &MountNamespace, path : &str) -> VfsResult<()> {
    match resolve_material_route(ns, path)? {
        FsRoute::PseudoProc { .. } | FsRoute::PseudoSys { .. } | FsRoute::PseudoSecurity { .. } => {
            Err(VfsError::NotAFile)
        }
        FsRoute::Root { abs, .. } => {
            let meta = crate::root_rw()?.lock()
                                        .metadata(abs.as_str())
                                        .map_err(crate::map_fs_err)?;
            if meta.node_type != FsNodeType::Directory {
                return Err(VfsError::NotAFile);
            }
            Ok(())
        }
        FsRoute::AuxRw { fs, rel, .. } => {
            let meta = fs.lock()
                         .metadata(rel.as_str())
                         .map_err(crate::map_fs_err)?;
            if meta.node_type != FsNodeType::Directory {
                return Err(VfsError::NotAFile);
            }
            Ok(())
        }
        FsRoute::AuxRo { fs, rel, .. } => {
            let meta = fs.lock()
                         .metadata(rel.as_str())
                         .map_err(crate::map_fs_err)?;
            if meta.node_type != FsNodeType::Directory {
                return Err(VfsError::NotAFile);
            }
            Ok(())
        }
    }
}
