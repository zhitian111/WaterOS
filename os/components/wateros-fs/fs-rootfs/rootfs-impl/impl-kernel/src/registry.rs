use super::*;

/// 零大小根卷管理器；实际状态位于受锁保护的全局槽。
pub struct KernelRootFsManager;

/// 一次发布同一卷的读写视图和来源，避免换根时混用新旧卷。
/// 有 RW 视图且没有块设备路径的卷专指启动时安装的 ramfs。
pub(crate) struct RootVolume {
    pub(crate) ro: fs_api_v0::SharedFs,
    pub(crate) rw: Option<fs_api_v0::SharedRwFs>,
    pub(crate) device: Option<String>,
}

impl RootVolume {
    pub(crate) fn is_ramfs(&self) -> bool { self.rw.is_some() && self.device.is_none() }
}

pub(crate) static ROOT: Mutex<Option<RootVolume>> = Mutex::new(None);

/// 在锁外释放原卷，避免 ramfs 逐页回收时持有根卷锁。
pub(crate) fn publish_root(next: Option<RootVolume>) {
    let old = {
        let mut slot = ROOT.lock();
        let old = core::mem::replace(&mut *slot, next);
        bump_mount_generation();
        old
    };
    drop(old);
}

// 生命周期：'static 引用指向注册表中的 impl，由链接期/聚合 init 保证长于内核运行期。
/// 由聚合层在启动期注入的「当前根 FS impl」。聚合层根据 `probe` 选定后调用 [`set_active_fs_impl`]。
// 本变量代码由AI完成
/// 启动期注入的文件系统实现；引用必须在整个内核运行期有效。
pub(crate) static ACTIVE_FS_IMPL: Mutex<Option<&'static dyn FsImpl>> = Mutex::new(None);

#[cfg(feature = "self_test")]
pub fn self_test() {
    logging::info!("[fs/rootfs/impl-kernel] self_test begin");
    let before = mount_generation();
    assert!(mount_generation() >= before);
    assert_eq!(core::mem::size_of::<KernelRootFsManager>(), 0);
    logging::info!("[fs/rootfs/impl-kernel] self_test complete");
}

impl api_v0::RootFsManager for KernelRootFsManager {
    fn set_root_fs(&mut self, fs: fs_api_v0::SharedFs) {
        publish_root(Some(RootVolume { ro: fs, rw: None, device: None }));
    }

    fn root_fs(&self) -> Option<fs_api_v0::SharedFs> {
        ROOT.lock().as_ref().map(|root| root.ro.clone())
    }

    fn clear_root_fs(&mut self) { publish_root(None); }

    fn mount_root_from_block_path(&mut self, path: &str) -> fs_api_v0::FsResult<()> {
        let device = devfs::active_impl::lookup_block_device(path)?;
        let imp = ACTIVE_FS_IMPL.lock().ok_or(fs_api_v0::FsError::Unsupported)?;
        let ro = imp.mount_ro(device)?;
        publish_root(Some(RootVolume { ro, rw: None, device: Some(path.to_string()) }));
        Ok(())
    }

    fn current_root_device_path(&self) -> Option<String> {
        ROOT.lock().as_ref().and_then(|root| root.device.clone())
    }
}
