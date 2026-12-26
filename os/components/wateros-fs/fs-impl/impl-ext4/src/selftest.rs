//! ext4 自检：RO 与 RW 根卷路径。

use alloc::{string::String, vec, vec::Vec};
use api_v0::{FsDirEntry, FsError, FsMetadata, FsNodeType, FsResult, SharedFs, SharedRwFs};
use wateros_base_config::fs::FILE_PAGE_SIZE;

/// 在只读卷上检查根目录和文件范围读取，不要求镜像包含特定工作负载。
pub fn ro_self_test(fs : SharedFs) -> FsResult<()> {
    let fs = fs.lock();
    range_smoke(|dir| fs.read_dir(dir),
                |path| fs.metadata(path),
                |path, buf| fs.read_range(path, 0, buf))
}

/// 在同一个读写句柄上执行与只读卷相同的检查。
pub fn rw_self_test(rw : SharedRwFs) -> FsResult<()> {
    let fs = rw.lock();
    range_smoke(|dir| fs.read_dir(dir),
                |path| fs.metadata(path),
                |path, buf| fs.read_range(path, 0, buf))
}

/// 限制启动抽样的目录数，避免为查找样本而遍历整个卷。不跟随符号链接。
fn range_smoke(read_dir : impl Fn(&str) -> FsResult<Vec<FsDirEntry>>,
               metadata : impl Fn(&str) -> FsResult<FsMetadata>,
               read_prefix : impl Fn(&str, &mut [u8]) -> FsResult<usize>)
               -> FsResult<()> {
    const MAX_DIRECTORIES : usize = 16;
    if metadata("/")?.node_type != FsNodeType::Directory {
        return Err(FsError::Io);
    }
    let mut dirs = vec![String::from("/")];
    let mut index = 0;
    while index < dirs.len() {
        for entry in read_dir(&dirs[index])? {
            if matches!(entry.name.as_str(), "." | "..") {
                continue;
            }
            let mut path = dirs[index].clone();
            if path != "/" {
                path.push('/');
            }
            path.push_str(&entry.name);
            match entry.node_type {
                FsNodeType::Directory if dirs.len() < MAX_DIRECTORIES => {
                    dirs.push(path);
                }
                FsNodeType::File if metadata(&path)?.size >= FILE_PAGE_SIZE as u64 => {
                    let mut buf = vec![0u8; FILE_PAGE_SIZE];
                    let n = read_prefix(&path, &mut buf)?;
                    if n == 0 || n > buf.len() {
                        return Err(FsError::Io);
                    }
                    logging::info!("[fs::ext4][test] read_range path={} n={}",
                                   path,
                                   n);
                    return Ok(());
                }
                _ => {}
            }
        }
        index += 1;
    }
    logging::info!("[fs::ext4][test] no page-sized regular file in {} sampled directories",
                   index);
    Ok(())
}

/// RW：在根下创建临时目录并用同一 RW 句柄校验类型。
pub fn rw_mkdir_verify(rw : SharedRwFs, dir_name : &str) -> FsResult<()> {
    if dir_name.is_empty() || dir_name.contains('/') {
        return Err(api_v0::FsError::InvalidPath);
    }
    let mut path = String::from("/");
    path.push_str(dir_name);
    {
        let mut guard = rw.lock();
        guard.mkdir(path.as_str(), 0o755)?;
    }
    let meta = rw.lock()
                 .metadata(path.as_str())?;
    if meta.node_type != FsNodeType::Directory {
        return Err(api_v0::FsError::Io);
    }
    logging::info!("[fs::ext4][test] mkdir OK path={}",
                   path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(path : &str) -> FsResult<FsMetadata> {
        let node_type = match path {
            "/" => FsNodeType::Directory,
            "/payload/record" => FsNodeType::File,
            _ => return Err(FsError::NotFound),
        };
        Ok(FsMetadata { node_type,
                        size : FILE_PAGE_SIZE as u64,
                        mode : 0,
                        inode : 1,
                        nlink : 1,
                        uid : 0,
                        gid : 0 })
    }

    fn entries(dir : &str) -> FsResult<Vec<FsDirEntry>> {
        match dir {
            "/" => Ok(vec![FsDirEntry { name:
                                            "alias".into(),
                                        node_type:
                                            FsNodeType::Symlink },
                           FsDirEntry { name:
                                            "payload".into(),
                                        node_type:
                                            FsNodeType::Directory },]),
            "/payload" => Ok(vec![FsDirEntry { name:
                                                   "record".into(),
                                               node_type:
                                                   FsNodeType::File }]),
            _ => Err(FsError::NotFound),
        }
    }

    #[test]
    fn reads_real_directory_entries_and_reports_failed_reads() {
        let visited = core::cell::Cell::new(false);
        range_smoke(entries, metadata, |path, bytes| {
            assert_eq!(path, "/payload/record");
            visited.set(true);
            Ok(bytes.len())
        }).unwrap();
        assert!(visited.get());
        assert_eq!(range_smoke(entries, metadata, |_, _| Ok(0)),
                   Err(FsError::Io));
        assert_eq!(range_smoke(entries, metadata, |_, _| {
                       Err(FsError::Driver)
                   }),
                   Err(FsError::Driver));
    }

    #[cfg(feature = "self_test")]
    #[test]
    fn backend_declares_read_and_write_mount_support() { crate::self_test(); }
}
