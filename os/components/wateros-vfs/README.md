# wateros-vfs

[项目首页](../../../README.md) · [内核工程](../../README.md) · [架构说明](../../../README.md#系统架构)

`wateros-vfs` 为内核提供统一的文件访问中间层：上承 syscall、任务和内存管理，下接根文件系统、伪文件系统及设备句柄。它将绝对路径解析、当前工作目录、符号链接、挂载命名空间、每任务文件描述符表和打开文件生命周期组合起来，并以稳定的 `VfsIoHandle` 契约隔离具体后端。普通文件可经页缓存完成共享读取、脏页跟踪、预取和批量写回；管道、控制台、字符设备及可选图形设备则由 fd-session 提供相应句柄。VFS 负责路由、资源持有和错误分类，不直接实现 ext4 磁盘格式、块设备传输或 Linux syscall ABI。

## 从 initramfs 换根

初始 ramfs 上的 PID 1 通过 `MS_MOVE` 将已挂载的读写 ext4 卷移到 `/`。
[`cwd::switch_root`](src/cwd.rs) 负责工作目录随卷迁移，
[FS 桥接层](vfs-impl/impl-fs-bridge/README.md) 负责子挂载、缓存和卷身份。
这个入口仅在单进程、单线程启动期可用。比赛环境可以保留内存根并通过 bind 提供目录。

## 定位和边界

`wateros-vfs` 是 syscall、MM 和 `wateros-fs` 之间的 VFS 聚合层。它把路径、打开态句柄、每任务
fd/cwd、挂载命名空间和文件页缓存组合为稳定的 VFS 面；`vfs-api/api-v0` 只定义契约，实际行为由
`impl-fd-session`、`impl-fs-bridge` 和 `impl-page-cache` 提供（见各自 `Cargo.toml`）。

它拥有路径规范化/符号链接解析、fd 槽位和句柄生命周期、挂载路由、读预约提交以及缓存一致性；不拥有
ext4/inode 的磁盘实现（由 `wateros-fs`）、块设备传输（由 `wateros-driver`）或 syscall 参数和 errno
转换（由 `wateros-syscall`）。组件本身不按 ISA 分叉；RISC-V/LoongArch 的差异由下游平台和驱动隐藏。

## 代码地图

| 语义层 | 主要路径 | 当前职责 |
| --- | --- | --- |
| 聚合 facade | `src/lib.rs` | feature 选择 `active_impl::backend()`，导出路径解析、fd/cwd/mount_ns 和图形设备入口 |
| 公共契约 | `vfs-api/api-v0/src/{backend,handle,fd,mount,resolve}.rs` | `VfsBackend`、`VfsIoHandle`、`VfsFdSession`、挂载/路径/错误契约；不依赖 FS |
| [fd 会话](vfs-impl/impl-fd-session/README.md) | `registry.rs`、`fd_table.rs`、`open_description.rs`、`cwd.rs`、`handles/`、`file_lock/` | 任务绑定、描述符和 OFD、文件系统上下文、特殊设备、管道与文件锁 |
| [FS 桥接](vfs-impl/impl-fs-bridge/README.md) | `path_ops.rs`、`mount_table.rs`、`mount_table/`、`paged_handle.rs`、`file_handle.rs` | 挂载快照、根卷与伪 FS 路由、普通文件和目录句柄、稳定节点 |
| 页缓存 | `vfs-impl/impl-page-cache/src/{lib,file_cache,cache_state}.rs` | 按挂载代次和文件身份索引的共享 LRU、脏页、预取和批量写回 |

`bridge-fs-api`、`impl-fd-session` 是默认 feature；`user-graphics` 追加 `/dev/fb0`/evdev，
`cache-layer-diagnostics` 打开缓存诊断，`self_test` 仅在显式启用时导出。关闭桥接时 facade 使用
`UnsupportedBackend`，能力列表为空，挂载返回 `VfsError::Unsupported`（`src/lib.rs`）。

## 核心状态与数据结构

| 状态 | 关键字段/存储 | 并发与生命周期不变量 |
| --- | --- | --- |
| `PerTaskFdRegistry` | `TaskId → TableId → Files`，已发布槽位存于 `Arc<FdTable>` 的有序映射，未发布编号单独预留 | 槽位保存 CLOEXEC 和 `SharedIoHandle`。同一 OFD 的描述符和租约共享 `Arc<OpenFileDescription>`，最后一份强引用在注册表锁外执行 `close_once` |
| `PerTaskCwdRegistry` | 任务到 cwd、root、umask 的绑定和执行映像快照（`cwd.rs`） | `CLONE_FS` 只共享目录、root 与掩码。执行路径与参数按写时复制分离，任务退出时清理 |
| `MountNamespace` / `MountEntry` | 注册表保存 `Arc<MountNamespace>`。初始根来自 FS，辅助挂载使用完整路径段的最长前缀匹配 | 读者使用只读快照。修改在锁外准备，提交时发现同一槽已被更新则返回 `Busy`，避免覆盖并发更新 |
| `StableNodeLease` / detached 状态 | 弱引用索引按挂载代次与缓存键或路径区分对象 | 打开句柄持有稳定节点。没有稳定节点的后端在 unlink 时可保留独立内容，供旧句柄继续访问 |
| `GlobalFilePageCache` | `GLOBAL_CACHE: Mutex<Option<Arc<_>>>`；`FileCacheKey{mount_gen,stable,path}`、帧池、LRU、每文件脏页版本 | `files -> FileEntryInner -> state -> FS` 锁顺序；I/O 在 `state` 锁外执行；脏页版本匹配才标记 clean；挂载代次切换原地清空并复用帧池 |

## 关键链路

### 打开、读取与关闭

```mermaid
sequenceDiagram
    participant S as syscall
    participant R as resolve_open_path
    participant B as FsBridge::open
    participant F as VFS fd
    participant C as PagedFileHandle/page-cache
    S->>R: cwd + absolute path
    R->>B: resolve_route + symlink
    B-->>S: Box<dyn VfsIoHandle>
    S->>F: alloc_fd_with_flags
    F->>F: SharedIoHandle::new
    S->>F: prepare_current_read(fd,len)
    F->>C: prepare_read 预留偏移
    C-->>S: VfsPreparedRead
    S->>C: acquire 后复制并按进度 finish
    S->>F: close_fd
    F->>C: flush/释放最后 open ref
```

`resolve_symlink_absolute` 在最终组件是否跟随由 `FinalSymlink` 决定，并把超过 40 次展开转成
`TooManySymlinks`；桥接层把 FS 错误映射为 `VfsError`。读预约在用户复制失败时回滚，避免字节被
错误消费；`PagedFileHandle::Drop` 配合缓存的 `release_open_ref_key` 回收路径元数据。

### 写入、淘汰与持久化

```mermaid
flowchart TD
    A[write/truncate on PagedFileHandle] --> B[global_cache: mark dirty + version]
    B --> C{flush 或 LRU 淘汰}
    C -->|淘汰脏页| D[锁外 PageCacheIo::write_range]
    C -->|显式 flush_all| E[按连续页合并 flush_dirty_run]
    D --> F{版本仍匹配?}
    E --> F
    F -->|是| G[mark_clean / 清除 dirty_pages]
    F -->|否| H[保留新写入，下一轮重试]
    G --> I[FsBridge -> root_rw/辅助 RW FS -> block driver]
```

页缓存缺页时 `install_page` 先释放 cache 锁再读盘，第二次加锁检查避免重复装页；没有可用帧时
等待 LRU 状态变化。`flush_all` 是 `reset_global_cache` 前的持久化边界，不能在未写回时直接丢弃旧代次。

## 机制与正确性

- 路由顺序是 namespace 的最长前缀匹配；Root、AuxRw、AuxRo、proc/sys/security 伪挂载分别决定
  可写性，写入只允许 Root/AuxRw，否则返回 `ReadOnlyFs`。
- `FD_CLOEXEC` 属于槽位，`O_PATH` 属于打开文件描述。dup、fork、pidfd_getfd 共享打开文件描述，
  `CLONE_FILES` 还共享表本身。通过强租约访问原对象，用弱租约跟踪等待对象，不因编号复用改变目标。
  双端描述符预留、锁边界和清理规则见 [FD 会话手册](vfs-impl/impl-fd-session/README.md)。
- 页缓存的 `mount_gen` 使用 `AtomicU64` Release/Acquire 发布；旧代次请求被忽略，新代次清空索引但
  复用帧池。写回只在 key、页号和版本仍一致时清脏，避免写回覆盖并发新数据。
- FS/块设备调用不得在 page-cache `state` 锁内进行；读盘、写回和预取均在锁外完成。VFS 错误在
  bridge 边界统一为 `VfsError`，syscall 再负责 Linux errno。
- `user-graphics` 的 `initialize_user_graphics_devices` 必须在平台驱动探测后调用；输入 worker
  是低优先级任务。该组件没有在 VFS 内实现权限模型、块设备调度或完整 Linux mount 语义。

## 初始化、配置与可观测性

构建默认启用 `api-v0 + bridge-fs-api + impl-fd-session`；根卷和 devfs/procfs 的实际初始化属于
`wateros-fs`，VFS 只在其可用后通过 `FsBridge` 建立句柄和路由。页缓存容量和页大小来自
`wateros-base/base-config`（`FILE_PAGE_SIZE`、缓存帧容量及 `FLUSH_RUN_MAX_PAGES`），不是运行时由
VFS 自动扩容。`cache-layer-diagnostics` 提供 lookup/install/eviction 计数。

### 验证入口

- 在 `os/` 运行 `make rv_check`、`make la_check` 验证平台接线。`make test-host` 包含 API
  和页缓存单元测试，覆盖路径、就绪快照、LRU、并发写回和失败重试。
- 内核启用 `self_test` 时，[统一入口](src/lib.rs) 依次调用 API、桥接、fd、cwd
  和[文件读写用例](src/self_test.rs)。其中 fd 和 cwd 使用局部注册表。
  `dup` 与 fork 通过注册表创建别名，临时 `VfsIoHandle::duplicate` 另行测试。
- 文件用例只在 BSP 发布 initramfs 之前执行。每项安装空 ramfs 并准备自己的文件或目录，
  返回错误也会释放句柄、清理缓存、撤下根卷并检查卷引用。遇到已有根卷会失败并保留原卷。
  启动自检失败会停止启动，不能把未挂载导致的失败当成跳过。
- 在可见 Info 日志的构建中，`[vfs] self_test ramfs file and device checks passed`
  表示上述文件和设备用例完成。自检使用内存卷，ext4 写回和真实设备阻塞还需镜像回归。

## 限制与后续边界

- API 中部分默认实现仍返回 `Unsupported`；关闭 `bridge-fs-api` 时不会提供可用根卷。
- 页缓存的内核启动自检只检查代次切换，完整写回和淘汰用例在宿主测试中。
- 图形设备入口是 feature-gated 的内核句柄与输入 worker，不等于用户态图形协议或完整显示栈。
- mount propagation、权限检查和 Linux ABI 的最终 errno/重启语义分别由桥接、cred/task 和 syscall
  层负责，不能从本 README 的 VFS 契约推断为已完全兼容。
