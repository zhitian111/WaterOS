# VFS API v0 开发手册

[VFS 总览](../../README.md) · [离线开发手册](../../../../../docs/offline-development/README.md)

本 crate 是 syscall/task/MM 与具体 VFS/FS 实现之间的稳定契约。它定义路径、元数据、打开句柄、fd 会话、挂载和错误，但不依赖 `wateros-fs`，也不返回 Linux `-errno`。

## 文件与边界

| 文件 | 主要契约 |
| --- | --- |
| `backend.rs` | `VfsBackend`：根卷能力、打开与元数据操作入口。 |
| `handle.rs` | `VfsIoHandle`、prepared read、OFD state、文件内容身份、设备映射。 |
| `fd.rs` | `VfsFdSession` 和标准 fd 编号。 |
| `path.rs`、`resolve.rs` | 绝对路径规范化、cwd 合成、symlink 跟随规则。 |
| `mount.rs`、`namespace.rs` | mount 操作和只读 mount table 视图。 |
| `meta.rs`、`kind.rs`、`dev.rs` | 节点类型、元数据、能力和设备清单。 |
| `rw_session.rs`、`root_read.rs` | bring-up 等受限根卷读写视图。 |

## 三种不能混淆的对象

1. 路径名是 namespace 中的目录项，可 rename/unlink，也可经 symlink 指向别处。
2. 稳定节点身份是 `(mount_generation, mount_id, node_id, content version)`；打开后即使路径删除，句柄仍可持有节点。
3. open file description（OFD）保存共享 offset/status flags。一次 `open` 新建 OFD，`dup` 与普通 fork 共享它；`FD_CLOEXEC` 属于 fd slot，不属于 OFD。

`VfsIoHandle::duplicate` 用于需要独立临时句柄的 I/O 或映射。描述符别名直接共享原 OFD，
无需后端支持 duplicate。等待集合可通过 [fd 会话](../../vfs-impl/impl-fd-session/README.md)
提供的弱租约区分同一 fd 号的不同打开实例。

## prepared read 契约

顺序读先通过 `VfsOpenDescriptionState::begin_read` 预留当前 offset；句柄把数据准备到内核对象，用户拷贝结束后才以实际 copied 字节调用 finish。复制一部分后发生故障时仍按已复制字节提交。零进度故障或放弃租约时，offset 保持不变。同一 OFD 同时只允许一个 active reservation，其它读返回 `Busy`。

```text
prepare_read(max_len)
  -> begin_read: 捕获 offset + reservation id
  -> 后端读取/等待，fd 表锁不应长时间持有
  -> copy_to_user 可能部分成功
  -> finish(copied <= staged) 或 cancel
  -> 仅 committed 字节推进共享 offset
```

新增流式句柄时必须实现相同的“消费提交”语义，否则 pipe/tty/socket 在 EFAULT 后会丢数据。

## 就绪快照与等待

`VfsIoHandle::poll_snapshot` 返回 `VfsPollSnapshot`。默认实现调用 `poll_revents`，
两个通知序号保持零，现有句柄无需实现额外方法。需要识别两次扫描间的读写变化时，
后端在同一方向的锁内读取就绪位和对应序号。若重写 `poll_revents` 使它转调
`poll_snapshot`，必须同时提供独立的快照实现，避免循环调用。

对同一监听项、同一事件掩码，`has_new_events` 检查新增就绪位或仍就绪方向的序号变化。
序号允许回绕，只判断是否改变。查询无副作用。`poll_rescan_ticks(events)` 给出无通知时最晚重扫间隔。
旧句柄默认 `Some(1)`，可保持原实现。只有所有就绪变化都能在对象锁外发布到
[共享 I/O 队列](../../../wateros-ipc/ipc-waitqueue/readme.md)时才返回 `None`。定时器还应报告下次
到期的 tick 数。`poll_wait_for_ticks` 仍可用于单对象兼容调用，不能串行等待多个对象。

## 路径与设备映射

所有公共绝对路径先 `normalize_absolute_path`；解析相对 symlink 时以链接所在目录为基准，展开上限 40，最终组件是否跟随由 `FinalSymlink` 决定。进程 root 限制由实现层保证，`..` 不能逃出虚拟 root。

`VfsDeviceMapping` 只携带物理范围和保活 lease，MM 映射期间 lease 必须存在；解除用户映射时不能把设备页交给普通帧分配器。framebuffer 区域先用 `fits` 检查非空、边界和坐标溢出。

## 扩展一个新句柄操作

1. 在 `VfsIoHandle` 添加可安全默认 `Unsupported` 的方法，并说明 offset、阻塞、部分成功和所有权。
2. 更新普通文件、目录、pipe/tty/字符设备、proc/sys、O_PATH 等相关实现；不支持者明确返回错误。
3. 若操作会改变内容，推进 `VfsFileContentIdentity` version 并维护页缓存一致性。
4. syscall 层完成用户结构和 errno 转换，VFS API 不引用 Linux ABI 常量。
5. 测试 close/dup/fork/exec、并发 I/O、unlink-open、用户拷贝部分失败和非阻塞行为。


## 契约验证

`self_test` 由 [VFS 聚合层](../../README.md) 透传，内核统一入口调用 `api_v0::test()`。
宿主单元测试通过 `cfg(test)` 复用同一批路径和打开状态断言。正常生产配置不导出自检函数。
测试新句柄时分别验证 fd 表别名和临时副本，前者要覆盖后端未实现 `duplicate` 的情况。
