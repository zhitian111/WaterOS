//! 将 VFS 元数据适配到 cred 的授权策略。路径遍历和 errno 归 syscall 层。

use crate::vfs_util::vfs_error_to_errno;
use api_v0::ErrNo;
use cred::{Capability, Gid, ProcessCredentials, Uid};
use vfs::api::{SingleRootReadView, VfsError, VfsMetadata, VfsNodeType};

pub(crate) const X_OK : u32 = 1;
pub(crate) const W_OK : u32 = 2;
pub(crate) const R_OK : u32 = 4;

/// VfsMetadata.mode 的类型位在部分后端缺失，以 node_type 为准。
pub(crate) fn allowed(cred : &ProcessCredentials, meta : &VfsMetadata, mask : u32) -> bool {
    let mut mode = u32::from(meta.mode) & 0o7777;
    if meta.node_type == VfsNodeType::Directory {
        mode |= 0o040000;
    }
    cred::may_access_inode(cred,
                           Uid(meta.uid),
                           Gid(meta.gid),
                           mode,
                           mask)
}

pub(super) fn owner_or_fowner(cred : &ProcessCredentials, meta : &VfsMetadata) -> bool {
    cred.fs_uid.0 == meta.uid || cred::has_cap(cred, Capability::Fowner)
}

pub(super) fn check_sticky_parent(parent : &VfsMetadata,
                                  child : &VfsMetadata,
                                  cred : &ProcessCredentials)
                                  -> Result<(), ErrNo> {
    if parent.mode & 0o1000 == 0 || cred.fs_uid.0 == parent.uid || owner_or_fowner(cred, child) {
        Ok(())
    } else {
        Err(ErrNo::EPERM)
    }
}

/// 传入已展开中间符号链接的绝对路径，按顺序检查祖先目录的搜索权限。
pub(crate) fn check_parent_search(path : &str, cred : &ProcessCredentials) -> Result<(), ErrNo> {
    if cred::has_cap(cred, Capability::DacOverride) ||
       cred::has_cap(cred, Capability::DacReadSearch)
    {
        return Ok(());
    }
    for (end, _) in path.trim_end_matches('/')
                        .match_indices('/')
    {
        let prefix = if end == 0 { "/" } else { &path[..end] };
        let meta = vfs::active_impl::backend().metadata(prefix)
                                              .map_err(|error| match error {
                                                  VfsError::NotAFile => ErrNo::ENOTDIR,
                                                  other => vfs_error_to_errno(other),
                                              })?;
        if meta.node_type != VfsNodeType::Directory {
            return Err(ErrNo::ENOTDIR);
        }
        if !allowed(cred, &meta, X_OK) {
            return Err(ErrNo::EACCES);
        }
    }
    Ok(())
}

/// 创建、删除和改名都要求父目录可搜索且可写。
pub(super) fn check_directory_create(path : &str,
                                     cred : &ProcessCredentials)
                                     -> Result<VfsMetadata, ErrNo> {
    check_parent_search(path, cred)?;
    let meta = vfs::active_impl::backend().metadata(path)
                                          .map_err(vfs_error_to_errno)?;
    if meta.node_type != VfsNodeType::Directory {
        return Err(ErrNo::ENOTDIR);
    }
    if !allowed(cred, &meta, W_OK | X_OK) {
        return Err(ErrNo::EACCES);
    }
    Ok(meta)
}

pub(super) fn parent_path(path : &str) -> &str {
    path.rsplit_once('/')
        .map(|(parent, _)| parent)
        .filter(|path| !path.is_empty())
        .unwrap_or("/")
}

pub(super) fn check_parent_create(path : &str,
                                  cred : &ProcessCredentials)
                                  -> Result<VfsMetadata, ErrNo> {
    check_directory_create(parent_path(path), cred)
}
