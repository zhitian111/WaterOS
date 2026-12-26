#![no_std]

//! 文件系统聚合层：统一 [`api_v0::FsImpl`] 注册、启动期根卷探测，并转发 devfs / rootfs 子 crate。
//!
//! 语义契约：[`init`] 刷新 devfs 并探测块设备、注入 rootfs 所选 impl，**不**挂载根卷；
//! bring-up 可挂载默认块设备，也可安装已解包的 ramfs。
//! 默认 ext4 RW 实现为 `impl-another-ext4`；旧实现保留为回退 feature。
extern crate alloc;

#[cfg(any(all(feature = "impl-another-ext4", feature = "impl-ext4-rs"),
          all(feature = "impl-another-ext4", feature = "impl-ext4"),
          all(feature = "impl-ext4-rs", feature = "impl-ext4"),))]
compile_error!("select only one ext4 backend");

use alloc::vec::Vec;

mod root;
pub use root::{install_ramfs_root, replace_ramfs_root};

/// 重导出 [`api_v0`]，供依赖方以 `wateros_fs::api` 访问稳定 API 面。
pub mod api {
    pub use ::api_v0::*;
}
/// 设备文件系统（devfs）子系统：节点枚举、块设备查找与默认根块路径。
pub mod devfs {
    pub use ::devfs::*;
}
/// 进程信息伪文件系统（procfs）子系统。
pub mod procfs {
    pub use ::procfs::*;
}
/// 根文件系统（rootfs）子系统：当前根卷句柄与挂载入口。
pub mod rootfs {
    pub use ::rootfs::*;
}

#[cfg(feature = "impl-another-ext4")]
/// 默认的 another_ext4 实现 crate。
pub use impl_another_ext4;
#[cfg(feature = "impl-ext4")]
/// 可选的 ext4 实现 crate（由 `impl-ext4` feature 启用）。
pub use impl_ext4;
#[cfg(feature = "impl-ext4-rs")]
/// 可选的 ext4_rs 实现 crate（由 `impl-ext4-rs` feature 启用）。
pub use impl_ext4_rs;
#[cfg(feature = "impl-ramfs")]
/// 物理页 payload 后端 ramfs 实现 crate；tmpfs 策略层复用此实现。
pub use impl_ramfs;

pub use api_v0::*;

/// 聚合层维护的 FS impl 注册表。每个 impl 暴露一个 `'static FsImpl`，按特性宏静态拼接。
///
/// 内核 devfs 是注册项之一（仅供 supported_fs 列示），ext4 是块设备路径上的真实根 FS impl。
pub fn registered_fs_impls() -> &'static [&'static dyn api_v0::FsImpl] {
    static TABLE : &[&'static dyn api_v0::FsImpl] = &[#[cfg(feature = "impl-ext4-rs")]
                                                      &impl_ext4_rs::IMPL,
                                                      #[cfg(feature = "impl-another-ext4")]
                                                      &impl_another_ext4::IMPL,
                                                      #[cfg(feature = "impl-ext4")]
                                                      &impl_ext4::IMPL,
                                                      #[cfg(feature = "impl-ramfs")]
                                                      &impl_ramfs::IMPL,
                                                      &devfs::active_impl::IMPL,
                                                      &procfs::active_impl::IMPL];
    TABLE
}

/// 扁平化所有已注册 impl 的 [`FsCapability`]，便于 supported_fs 一行打印。
pub fn supported_fs_summary() -> Vec<api_v0::FsCapability> {
    let mut out = Vec::new();
    for imp in registered_fs_impls() {
        for cap in imp.supported() {
            out.push(*cap);
        }
    }
    out
}

/// 在注册表中选择一条匹配 `(kind, mode)` 的 impl；无匹配返回 None。
pub fn pick_fs_impl(kind : api_v0::FsKind,
                    mode : api_v0::FsAccessMode)
                    -> Option<&'static dyn api_v0::FsImpl> {
    registered_fs_impls().iter()
                         .copied()
                         .find(|imp| imp.supports(kind, mode))
}

// 启动期诊断：把各 impl 声明的能力打到日志，便于对照 probe/mount 失败原因。
fn log_supported_fs() {
    for cap in supported_fs_summary() {
        logging::info!("[fs] supported: kind={:?} access={:?}",
                       cap.kind,
                       cap.access);
    }
}

/// 文件系统子系统初始化：打印能力、刷新 devfs，探测根块设备并注入活动 impl（不挂载根卷）。
pub fn init_after_boot() {
    logging::info!("[fs] init begin");
    log_supported_fs();
    let node_count = devfs::active_impl::refresh();
    logging::info!("[fs] devfs refreshed, nodes={}",
                   node_count);

    let Some(dev_path) = devfs::active_impl::default_root_block_path() else {
        logging::warn!("[fs] init: no root block device available");
        logging::info!("[fs] init end (no block device)");
        return;
    };
    let device = match devfs::active_impl::lookup_block_device(dev_path.as_str()) {
        Ok(d) => d,
        Err(err) => {
            logging::warn!("[fs] init: lookup block device {:?} failed: {:?}",
                           dev_path,
                           err);
            logging::info!("[fs] init end (lookup failed)");
            return;
        }
    };

    let mut chosen = probe_root_device(&device);
    if chosen.is_none() {
        // 整盘不是文件系统（带分区表的整盘镜像）时，探测第一个可识别的分区。
        for partition in devfs::active_impl::partition_block_paths() {
            if let Ok(partition_device) = devfs::active_impl::lookup_block_device(&partition) {
                if let Some(found) = probe_root_device(&partition_device) {
                    logging::info!("[fs] init: probed root partition {}", partition);
                    chosen = Some(found);
                    break;
                }
            }
        }
    }

    let Some((imp, kind)) = chosen else {
        logging::warn!("[fs] init: no impl recognizes block device {:?}",
                       dev_path);
        logging::info!("[fs] init end (probe miss)");
        return;
    };
    logging::info!("[fs] init: probe matched impl={} kind={:?} (mount deferred to bring-up RW)",
                   imp.name(),
                   kind);
    rootfs::active_impl::set_active_fs_impl(imp);
    logging::info!("[fs] init end");
}

/// 用已注册 FS 实现探测块设备，返回首个识别出的 (impl, kind)。
fn probe_root_device(
    device : &driver_block_api_v0::SharedBlockDevice,
) -> Option<(&'static dyn api_v0::FsImpl, api_v0::FsKind)> {
    for imp in registered_fs_impls() {
        match imp.probe(device) {
            Ok(Some(kind)) if imp.supports(kind, api_v0::FsAccessMode::ReadWrite) => {
                return Some((*imp, kind));
            }
            Ok(Some(kind)) if imp.supports(kind, api_v0::FsAccessMode::ReadOnly) => {
                return Some((*imp, kind));
            }
            Ok(_) => {}
            Err(err) => logging::warn!("[fs] probe via {} failed: {:?}",
                                       imp.name(),
                                       err),
        }
    }
    None
}

/// FS 启动前阶段入口；只建立不依赖块设备的边界，不提前访问根卷。
pub fn init_when_boot() {
    logging::info!("[fs] init_when_boot: filesystem facade ready");
}

/// 兼容旧调用方的初始化入口。
pub fn init() {
    init_after_boot();
}

/// bring-up：在 [`init`] 之后将默认根块设备以 **RW** 挂载为全局根卷。
pub fn mount_default_root_rw() -> api_v0::FsResult<()> {
    rootfs::active_impl::mount_default_root_rw()
}

/// 当前根读写句柄；未挂载时为 `None`。
pub fn root_rw_fs() -> Option<api_v0::SharedRwFs> { rootfs::active_impl::root_rw_fs() }

/// 创建一个 physical-page-backed ramfs RW 句柄，供 VFS tmpfs 策略层挂载。
#[cfg(feature = "impl-ramfs")]
pub fn new_ramfs_rw(limit_bytes : Option<usize>, root_mode : u16) -> api_v0::SharedRwFs {
    impl_ramfs::new_shared_rw(limit_bytes, root_mode)
}

/// 从块设备挂载独立 RO 卷（用户态 `mount` + `MS_RDONLY`）；不替换根卷句柄。
pub fn mount_aux_ro_from_block_path(path : &str) -> api_v0::FsResult<api_v0::SharedFs> {
    rootfs::active_impl::mount_aux_ro_from_block_path(path)
}

/// 从块设备挂载独立 RW 卷（用户态 `mount`）；不替换根卷句柄。
pub fn mount_aux_rw_from_block_path(path : &str) -> api_v0::FsResult<api_v0::SharedRwFs> {
    rootfs::active_impl::mount_aux_rw_from_block_path(path)
}

/// 自检入口：调用 API 层样例测试；在启用 `impl-ext4` 时对已挂载 RW ext4 做最小校验。
pub fn test() {
    logging::trace!("[fs] test begin");
    api_v0::test();
    #[cfg(all(feature = "impl-ramfs", feature = "self_test"))]
    impl_ramfs::self_test();
    #[cfg(all(feature = "impl-ramfs", not(feature = "self_test")))]
    impl_ramfs::test();
    procfs::active_impl::test();

    #[cfg(feature = "impl-ext4")]
    {
        let Some(rw) = rootfs::active_impl::root_rw_fs() else {
            logging::warn!("[fs] ext4 rw test skipped: {:?}",
                           api_v0::FsError::NotMounted);
            logging::trace!("[fs] test end");
            return;
        };
        if let Err(err) = impl_ext4::rw_self_test(rw.clone()) {
            logging::warn!("[fs] ext4 rw test failed: {:?}", err);
        }
        if let Err(err) = impl_ext4::rw_mkdir_verify(rw, "fs_mkdir_smoke") {
            logging::warn!("[fs] ext4 mkdir smoke failed: {:?}",
                           err);
        }
    }
    logging::trace!("[fs] test end");
}

/// FS 组件统一内核态自检入口；具体 impl 检查由本聚合层负责调度。
#[cfg(feature = "self_test")]
pub fn self_test() {
    logging::info!("[fs] self_test begin");
    api_v0::test();
    devfs::self_test();
    rootfs::self_test();
    impl_devfs::self_test();
    #[cfg(feature = "impl-ramfs")]
    {
        impl_ramfs::self_test();
        root::self_test();
    }
    #[cfg(feature = "impl-another-ext4")]
    impl_another_ext4::self_test();
    #[cfg(feature = "impl-ext4")]
    impl_ext4::self_test();
    #[cfg(feature = "impl-ext4-rs")]
    impl_ext4_rs::self_test();
    procfs::active_impl::self_test();
    logging::info!("[fs] self_test complete; temporary test resources were reclaimed");
}
