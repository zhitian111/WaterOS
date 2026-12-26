# fs-rootfs

[返回 wateros-fs](../README.md) · [devfs](../fs-devfs/README.md) · [VFS](../../wateros-vfs/README.md)

rootfs 保存当前活动文件系统实现和已挂载根卷句柄。它负责“哪个 backend/哪个块设备是根”，不负责路径解析、per-task root/cwd、mount namespace 或页缓存；这些属于 VFS。

## 状态

[`registry.rs`](rootfs-impl/impl-kernel/src/registry.rs) 中分别保存探测结果和根卷快照。

| 状态 | 含义 |
| --- | --- |
| `ACTIVE_FS_IMPL` | 聚合层 probe 后选择的 `'static dyn FsImpl` |
| `ROOT` | 一个 `Mutex<Option<RootVolume>>`，整组发布只读句柄、可选读写句柄和可选设备路径 |

[`state.rs`](rootfs-impl/impl-kernel/src/state.rs) 的 `MOUNT_GENERATION` 在根卷发布、清除或挂载视图变化后递增，VFS 用它识别旧缓存。

## 启动调用链

1. `fs::init_after_boot` 刷新 devfs 并探测块设备。选中的实现留给后续挂载，未探测到设备也能启动内存根。
2. `fs::install_ramfs_root` 在初始根为空时安装已完整解包的 ramfs。内存根没有块设备路径，`is_ramfs_root()` 为真。
3. PID 1 挂载块卷后可通过 [VFS](../../wateros-vfs/vfs-impl/impl-fs-bridge/README.md) 发起一次换根。VFS 验证并同步后调用 `fs::replace_ramfs_root`，传入源挂载的 RW 句柄及真实设备路径。
4. 两次发布都通过 [ReadView](../src/root.rs) 在同一 RW 实例上提供 RO 视图，避免再次打开块卷。调用方在挂载表锁外放下旧内存根的引用，仍被持有的句柄按 `Arc` 生命周期释放。

直接从块设备创建 RW 根的 `mount_root_rw_from_block_path` 仍保留，两个视图都挂载成功后才整体发布。

## 辅助挂载

`mount_aux_ro_from_block_path` 与 `mount_aux_rw_from_block_path` 创建独立卷句柄，不替换根槽。若 path alias 最终指向与根相同的 `Arc` block device：

- RO 可复用已有 `RootVolume.ro`；
- RW 可复用已有 `RootVolume.rw`；
- 避免对同一设备建立互不知情的多份 RW backend/cache。

比较设备身份应使用 `Arc::ptr_eq` 或稳定 device identity，不能只比较路径字符串，因为 `/dev/vblk0`、`/dev/vda`、`/dev/vda1` 当前可能是同一对象。

## 修改与回归

新增根选择策略时定义：多盘优先级、无设备、probe miss、RO-only backend、重复挂载和 alias。新增 unmount/switch-root 必须先处理 VFS mount/page cache/open handles 与写回，再改变 generation 和全局槽。

回归应覆盖成功和失败两种情况。无盘时可安装内存根，直接挂载默认块卷返回 `NotMounted`；坏 superblock probe miss；正常镜像同时可读 ELF 和写文件；同盘 alias auxiliary mount 不创建第二个 RW 实例；重复启动/挂载不泄漏 handle。
