# Per-task FD Session 离线开发手册

[VFS 总览](../../README.md) · [VFS API](../../vfs-api/api-v0/README.md) · [FS Bridge](../impl-fs-bridge/README.md) · [Pipe](../../../wateros-ipc/ipc-pipe/pipe-impl/impl-ringbuf/README.md) · [TTY](../../../wateros-tty/tty-impl/impl-console/README.md)

本 crate 实现“已经打开的资源如何成为 fd”：每任务 descriptor table、共享 open-file description、cwd/root/exec 元数据、POSIX record lock/flock，以及 console、字符设备、pipe/FIFO、socketpair、PTY 和可选用户图形设备的 `VfsIoHandle`。

路径查找和普通文件创建由 FS bridge 完成；syscall 层负责 Linux 参数、用户 copy 和 errno；底层 pipe/TTY/driver 负责缓冲状态机。这里的核心责任是共享关系、锁边界和最后引用释放。

## 1. 源码地图

| 文件 | 职责 |
|---|---|
| `registry.rs` | 任务绑定、表共享、编号预留、dup/fork/exec/exit |
| `fd_table.rs` | 单张表中的编号、槽位、CLOEXEC 和区间操作 |
| `open_description.rs` | 打开文件描述、强弱引用、临时 I/O 与最后一次关闭 |
| `console_device.rs` | 标准输入输出的设备选择、控制台输入轮询 |
| `cwd.rs` | cwd/root、exe path、argv/env/auxv 与 `CLONE_FS` 共享 |
| [file_lock.rs](src/file_lock.rs) | inode 锁表、flock、冲突重查、阻塞唤醒和最终回收 |
| [file_lock/records.rs](src/file_lock/records.rs) | POSIX 字节区间交集、加锁、裁剪与解锁 |
| [handles.rs](src/handles.rs) | 合成元数据和特殊句柄入口 |
| [handles/devices.rs](src/handles/devices.rs) | 标准流回退、null、zero、cpu_dma_latency |
| [handles/random.rs](src/handles/random.rs) | 随机设备读预留与并发写入 |
| [handles/pipe.rs](src/handles/pipe.rs) | 匿名管道、通用端点读租约与 poll 取样 |
| [handles/pipe/fifo.rs](src/handles/pipe/fifo.rs) | 命名管道打开配对与弱引用注册表 |
| [handles/pipe/stream.rs](src/handles/pipe/stream.rs) | 交叉管道和 Unix stream socketpair 方向关闭 |
| `char_dev_handle.rs` | driver character device、console TTY、RTC、prepared read |
| `pty.rs` | `/dev/ptmx`、`/dev/pts/N`、`/dev/tty` 句柄适配 |
| `user_graphics.rs` | feature-gated framebuffer/evdev 用户设备 |
| `interrupt_guard.rs` | 在 irq-disabled 临界区执行闭包的薄封装 |
| `lib.rs` | 特殊设备注册/探测和 self-test 聚合 |

## 2. 描述符、打开文件描述和租约

同一个文件名可以打开多次，每次打开有独立的打开文件描述（OFD）。`dup`、普通 fork、
`CLONE_FILES` 和 `pidfd_getfd` 保留原 OFD 的身份。即使设备不支持
`VfsIoHandle::duplicate`，这些操作也不需要重新打开或复制具体设备。

```text
TaskId → TableId → Files → Arc<FdTable> → fd → FdSlotSnapshot
                                                   ├─ cloexec
                                                   └─ SharedIoHandle → Arc<OpenFileDescription>
                                                                            ├─ O_PATH、资源类别、PTY ID
                                                                            └─ Mutex<Box<dyn VfsIoHandle>>
```

偏移和状态标志由具体句柄管理。描述符的 CLOEXEC 只影响该槽位，O_PATH 随 OFD 保留。
`FdIoLease::flags()` 为两者在查表时的快照，`fcntl(F_GETFD)` 只读取 CLOEXEC。

`fd::current_io_lease` 从表中取出强引用并立即释放注册表锁。调用者可根据用途选择下列入口。

| 场景 | 入口 | 持锁约束 |
|---|---|---|
| 获取 Unix socket、epoll 等对象 | `current_handle_state` 或 `lease.handle_state` | 闭包内只取自有值或克隆 Arc。类型不符返回 Ok(None)，坏 fd 返回 BadFd |
| 短操作 | `lease.with_io` | 持有 OFD 锁，不能递归进入同一 OFD 或等待设备 |
| 阻塞写、poll 等待 | `lease.with_io_detached` | 锁内获取临时句柄，锁外操作并关闭副本 |
| 用户空间读取 | `lease.prepare_read` | 锁内捕获读状态，锁外等待和复制 |

等待集合用 `FdIoLease::downgrade` 生成弱租约。可以用原始 fd 号和
`WeakFdIoLease::identity()` 一起区分重复注册、别名和 fd 复用。身份值只供内核比较，
弱引用存在时不会重用。清理过期项可调用 `is_expired`，真正使用前仍需检查
`upgrade` 的返回值。不要在集合锁内释放可能触发最后一次关闭的强租约。

## 3. 描述符表的分配与发布

`PerTaskFdRegistry` 只维护任务到表 ID、表 ID 到 `Files` 的映射。每张表记录成员数、
已发布槽位和创建期间预留的编号。表 ID 独立于 TID，创建者先退出时不必迁移其它任务。
全局注册表由 `MultiprocessorSafeCell::new` 静态初始化，访问入口集中在 VFS 的 `src/fd.rs`。

新任务首次创建表时安装 0、1、2 三个标准描述符。跨任务查询只查看已存在的表，不能为已退出
任务重建 stdio。`FdTable` 用有序映射保存已打开编号，`next_free` 指示搜索可用编号的
下界。查找跳过已安装和预留的编号，结果必须小于当前任务的 RLIMIT_NOFILE。缩小限制不关闭
已有的高编号，稀疏 `dup3` 不需要为中间所有空洞分配存储。

无需回写的单个对象使用 `alloc_fd_with_flags` 一次发布句柄与标志。创建过程中还可能失败时，
`alloc_fds_with` 按编号升序一次预留需要的槽位，再释放锁执行回调。clone 的 pidfd 预留一项，
pipe2、socketpair 经 `alloc_fd_pair_with` 预留两项。成功后一次发布，失败时只撤销原表的预留。
期间读、关闭和 fork 看不到预留中的描述符，普通分配会绕开它们，指定编号的 `dup3` 返回 Busy。

## 4. fork、CLONE_FILES、unshare、exec 与退出

| 操作 | 描述符表 | 打开文件描述 |
|---|---|---|
| fork | 新表 ID，已发布槽位通过 Arc 写时复制 | 共享原 OFD |
| CLONE_FILES | 同一个表 ID，修改立即可见 | 共享原 OFD |
| CLOSE_RANGE_UNSHARE | 共享时先创建私有表，再处理指定区间 | 未关闭的描述符保留原 OFD |
| exec 成功 | 先分离共享表，再摘除 CLOEXEC 槽位 | 其它成员原有的引用继续有效 |
| 退出 | 解除绑定，最终成员释放该表 | 其它表或在途 I/O 仍可使用原 OFD |

`CLONE_FS` 控制 cwd 和 root 的共享，与 `CLONE_FILES` 相互独立。

## 5. 关闭与并发 I/O

单个关闭、批量关闭和 `dup3` 替换在注册表锁内摘除槽位，在锁外清理锁状态、处理 PTY ID
并释放引用。进程关闭任意别名时清理该 inode 上的 POSIX 记录锁，flock 在 OFD 最后一次释放
时清理。最后一个强引用执行 `OpenFileDescription::close_once`，即使后端关闭失败也不会
重复调用。显式 close 只有在同步执行关闭时才能返回后端错误。区间关闭和 exec 会继续清理
全部已摘下的句柄，并由上层分发终端事件。

`VfsFdSession::get_io` 要求独占访问具体对象，共享时可能返回 Busy。通用 syscall 通过
`current_io_lease` 获得稳定租约，避免在注册表互斥期间执行 I/O。

## 6. prepared read 两阶段协议

目标：用户目标页 fault 或只复制一部分时，不能永久吞掉 pipe/TTY/device 输入，也不能错误推进文件 offset/random 状态。

```text
fd lookup -> SharedIoHandle::prepare_read(max_len)
  -> concrete PreparedRead
  -> acquire()：等待并取得 reservation/暂存 bytes
  -> copy_to_user
  -> lease.finish(VfsCopyProgress { copied, complete })
       ├─ Bytes(copied)
       └─ Fault（0 copied 且 copy 未完成）
  -> lease 提前 Drop：取消 reservation，数据重新可读
```

具体实现：

- pipe/FIFO/socketpair：包装 `IpcPipeReadLease`；
- console TTY：`TtyReadReservation`；
- character driver：`CharacterReadReservation`，finish 时短持 device lock；
- PTY：`PtyReadReservation`，处理 canonical/VMIN/VTIME；
- urandom：预留 PRNG state，partial copy 只推进 copied bytes，写入 entropy 在 active read 期间累积 mix；
- `/dev/zero/null`：生成型/空 lease；
- framebuffer/evdev：feature-gated reservation。

任何新增可消费设备必须实现 prepared read；只实现 `read(&mut user_buffer)` 容易在 user-copy fault 时丢数据。

## 7. 管道、FIFO 与 socketpair

### 7.1 anonymous pipe

`pipe_handle_pair_with_flags(nonblocking, direct)` 创建一对共享 `PipeEndpoint` 和合成 inode。读写、poll、容量查询/设置、O_NONBLOCK/O_DIRECT 都下传 ipc-pipe。

`handles/pipe.rs` 的 `pipe_snapshot` 将匿名管道、FIFO 与流式 socketpair 的就绪位和方向序号
合成 `VfsPollSnapshot`。每个方向的数据从对应端点一次读取。一个等待轮次只选择一个
可等待的方向，避免双向端点把同一份超时花两遍。无法等待该方向时交还外层选择其他对象。

VFS 只做错误映射：WouldBlock、BrokenPipe、Interrupted、NoMemory 等。PIPE_BUF 原子性、段队列、wait queue 和容量限制以 pipe 实现手册为准。

### 7.2 named FIFO

全局 `NAMED_PIPES` key 为 `(mount_id,inode)`，值为 `Weak<NamedPipe>`。同一 inode 的 open 共享管道对象；最后强引用 Drop 清 registry weak entry。

open 规则由底层 `NamedPipe::open_read/open_write` 实现：blocking reader/writer 配对，nonblocking writer 无 reader 时 BrokenPipe 映射 `NoDevice`。RDWR 同时打开两个 endpoint，并避免自阻塞 open。

### 7.3 Unix stream pair

每一端由两条交叉 pipe 组成：A.write→B.read，B.write→A.read。resource kind 为 Unix，accmode=RDWR。`shutdown(how)` 关闭共享 endpoint 的方向，因此 dup/fork 所有描述符都观察到 shutdown。

它只是 socketpair 数据通道，不是完整 AF_UNIX namespace/socket state；bind/listen/connect、credentials 和 ancillary data 在 syscall/network glue 中另行维护。

## 8. TTY、PTY 与字符设备

### 8.1 控制台字符设备

若 driver registry 有 Serial，stdin/out/err 使用 `CharDevHandle`；否则用最小 ConsoleIn/Out。唯一 console input worker 从硬件最多读一个字节，释放 device lock 后交给 `tty::feed_input`，再处理 echo/控制事件。禁止多个 worker 同时消费同一 serial 输入。

TTY output 先经 line discipline `transform_output` 再写 console。input prepared-read 根据 canonical、VMIN、VTIME 和 O_NONBLOCK 选择 wait；signal 打断映射 Interrupted。

非 TTY character device 若 driver `prepare_read` 暂无数据：nonblock 返回 WouldBlock，blocking
以一个调度 tick 的睡眠回退等待，并传播 Interrupted。不能仅 yield：关中断的 syscall
可能反复选中自身，使设备 IRQ 和 timer 永远无法处理。

字符设备 `poll_wait_for_ticks` 对控制台 TTY 使用输入 waitqueue，按 poll 可读条件原子复查；
其它字符设备使用一个 tick 的睡眠回退。没有 POLLIN 请求时返回 Unsupported，由上层采用
通用等待策略。多路复用统一读 `poll_rescan_ticks`，在释放临时租约后等待共享 I/O 通知。
摘除或覆盖 fd 槽时，即使其它别名仍持有 OFD，也要通知扫描者。睡眠不能持 OFD、
registry 或底层设备锁。UART IRQ 只通知输入任务，行规程和唤醒 reader 在任务上下文执行。

RTC 仅将 ioctl 下传 driver；read Unsupported/EOF 由当前兼容逻辑处理。设备 `stat` 与 `fstat` 都用 path hash 合成 inode，避免工具误判节点被替换。

### 8.2 PTY

- `/dev/ptmx`：分配新 master/slave pair；
- `/dev/pts/N`：打开已存在且未锁定的 slave；
- `/dev/tty`：按当前 process SID 找 controlling terminal；必要时回退系统 console；
- slave metadata：major 136、minor=N、mode 0620、gid=5；
- master：major 5、minor 2。

PTY read 支持 canonical、VMIN/VTIME、nonblock、EOF、hangup 和 signal interruption。poll 返回 POLLIN/POLLOUT/POLLHUP。`SharedIoHandle` 安装时缓存 terminal id，使 CLOEXEC/close 不必等待正在阻塞的 PTY read。

### 8.3 用户图形 feature

`user-graphics` 暴露 framebuffer 和 evdev，不能与内核 GUI 同时拥有硬件。evdev 每 client 队列容量 256，溢出通过 `SYN_DROPPED` 通知；Linux input event 固定 24 字节。worker 从 driver poll 事件并广播，read lease 失败必须归还未提交事件。

关闭该 feature 后不导出图形初始化或输入 worker，特殊设备查询也不暴露图形路径。

## 9. cwd/root/exec 元数据

`PerTaskCwdRegistry` 将可共享的文件系统上下文与进程映像信息分开保存。

```text
TaskId → Binding
          ├─ ContextId → (引用数, FsContext { cwd, root, umask })
          └─ Arc<ExecInfo> { path, argv, env, auxv }
```

`CLONE_FS` 共享 ContextId。普通复制为子任务建立独立的 FsContext，父任务退出不改变其它
成员的上下文。两种方式都先共享只读 ExecInfo 快照，修改执行路径或参数时通过
`Arc::make_mut` 分离。子任务不会跟着父任务之后的 exec 改变映像信息。
`PATH_MAX` 当前为 256，路径长度检查在 [cwd 聚合层](../../src/cwd.rs) 进行。

root 与 cwd 都是字符串，真正 dirfd/root confinement 和 symlink escape 防护在 VFS 路径解析层；本 registry 不验证目录是否仍存在，也不持 inode lease。

## 10. 文件锁数据结构

全局 key：

```text
InodeKey { mount_id, inode }
  -> Arc<InodeLocks>
       data: Mutex<InodeLockData>
         posix: Vec<PosixLock { pid,type,start,len }>
         flock: { shared_holders: Vec<owner_id>, exclusive }
       wait: WaitQueue
```

只允许 `VfsNodeType::File` 上锁。key 必须包含 mount id，不能只用 inode。

POSIX range：`len=0` 表示直到 EOF/无限；end 用 saturating 运算。对同 pid 新锁先切掉重叠旧区域再插入；unlock 能把旧锁拆成左右两段。F_GETLK 忽略自己的锁，返回最早冲突交集；无冲突只把 `l_type=F_UNLCK`，保留其它字段。

### 10.1 owner 语义

- POSIX record lock owner 是 `ProcessId`，线程共享；
- flock 使用原句柄的 `flock_owner_id`，dup 和 fork 共享同一 OFD，临时 I/O 副本也保留该 id；
- 读锁之间兼容，写锁与任何其它 owner 锁冲突；
- 当前实现让 POSIX lock 与 flock 也互相冲突，比部分 Linux 文件系统的独立语义更强。

阻塞 SETLKW/flock 使用 `wait_current_while`，条件在 data mutex 下重查，避免丢唤醒；Interrupted 返回给 syscall 映射 EINTR。unlock/成功改变/cleanup 后 `wake_all`。

### 10.2 close/exit 释放

关闭任意别名后，VFS 按进程和 inode 释放 POSIX 记录锁。进程最后线程退出时还要调用
`release_process_all_locks`。flock 的释放由 `OpenFileDescription::close_once` 执行，
其它描述符或强租约仍在时不会提前解锁。

`InodeLocks::update` 在获取锁和加入等待队列时使用同一个冲突谓词，状态更新后释放
data 锁再唤醒。所有正在访问或等待的调用都持有该 inode 的 Arc。`finish_access`
在全局表锁内交还调用者的引用，只有表独占对象且两类锁都为空时才摘除条目。
因此刚被唤醒的等待者和新到达者仍在同一个队列上竞争。摘下的对象在表锁外析构。
进程退出遍历按全局表、inode data 的顺序取锁。

## 11. 新增 fd syscall 实例

新增 `fcntl` 类操作时，先取得 `fd::current_io_lease`，检查 O_PATH 和资源分类，
再通过租约访问句柄，将 VfsError 映射到对应 errno。需要安装或替换描述符时，
用 `dup_fd_with_cloexec`、`dup3_fd`、`dup_fd_from_task` 等入口在同一临界区取得源、
发布目标并取出被覆盖的旧句柄。VFS 在锁外清理旧句柄。

不要持 registry 锁做 user copy、FS writeback、pipe wait、driver ioctl 或调度。

例：新增一种设备 handle：

1. 定义 resource kind、accmode、metadata identity；
2. 明确 duplicate 后共享哪些状态；
3. 实现 prepared read reservation/rollback；
4. nonblock 返回 WouldBlock，blocking 使用 waitqueue 并支持 signal；
5. 状态改变后先更新状态再 wake，poll 与 read 条件一致；
6. close 幂等，最后引用才关闭底层对象；
7. 注册 special path、metadata 和 open 三个入口；
8. 测试 dup/fork/CLOEXEC/O_PATH/close-race/poll/EFAULT。

## 12. 常见故障定位

| 症状 | 优先检查 |
|---|---|
| fork 后 close 影响父 slot | table 是否 COW；是否误用 CLONE_FILES share |
| fork 后 offset 不共享 | 父子租约是否指向同一 OFD |
| dup3 时偶发 Busy | 目标编号是否正由 clone、pipe2 或 socketpair 预留 |
| close 卡死全系统 fd 操作 | 是否持 registry 锁进入 handle.close/writeback |
| fd 数越来越大不复用 | 移除槽位时是否更新 next_free，下界是否跳过空洞 |
| 低于 RLIMIT 仍 EMFILE | minfd 和预留编号是否已覆盖上限以内的所有空位 |
| exec 后 CLOEXEC 仍在 | take/close 两阶段或 shared table owner |
| close_range unshare 后 fd 消失 | unshare 是否只复制已发布槽位，是否先分离再修改 |
| pipe/TTY EFAULT 后数据丢失 | prepared read Drop/cancel/partial commit |
| blocking device 无进展 | 检查等待是否真正阻塞；仅 yield 可能让关中断 syscall 不断选回自身 |
| dup 一个 fd 后 close 另一个导致 flock 消失 | 检查是否绕过 close_once 提前清理 flock |
| 文件锁永久阻塞 | process exit cleanup、inode key、wake_all |
| 同 inode 出现互不冲突的两套锁 | empty-entry remove 与并发 get 的竞态 |
| `/dev/tty` ENXIO | 当前 SID 没有 controlling terminal且无 console fallback |
| PTY read 永不返回 | canonical/VMIN/VTIME/nonblock/hangup 条件 |
| 设备 stat/fstat inode 不同 | special path hash 与 opened handle metadata |

调试 fd 泄漏至少记录：task、TableId、members、table count、槽位数、fd、slot flags、resource kind、inner Arc count、terminal id。只统计整数 fd 数无法区分共享表和共享 OFD。

## 13. 锁序与禁止事项

推荐顺序：

```text
短持 fd/cwd registry
  -> 克隆 SharedIoHandle/slot snapshot
release registry
  -> OFD mutex
  -> concrete handle 内部锁（page cache/pipe/TTY/device）
```

文件锁表：短持 `LOCK_TABLE` 只取得 `Arc<InodeLocks>`，随后释放，再持 per-inode data；等待时不持 data mutex，由 WaitQueue 原子重查条件。

禁止：

- registry 锁内等待 pipe/TTY/driver；
- registry 锁内 user copy 或分配不受限大 buffer；
- device lock 内投递 terminal signal或调用 scheduler；
- OFD mutex 与 fd registry 反向嵌套；
- close 后继续从 slot 裸引用访问 handle；
- 以 `Arc::strong_count` 作为跨线程长期不变量，只能用于紧邻的生命周期决定。

## 14. 修改检查清单

### fd table/clone

- 普通 fork、CLONE_FILES、spawn、clone rollback；
- 创建者先 exit/unshare 后的表成员数及 TID 复用；
- Arc table COW 后的 next_free 和预留编号；
- RLIMIT、最低空洞、dup2/dup3 displaced close；
- CLOEXEC 与 exec 失败/成功边界；
- 所有 close 在 registry 锁外。

### concrete handle

- `duplicate` 是否共享正确的 offset/status/backend；
- `close` 幂等且最后引用语义正确；
- read/write/read_at/seek/poll/ioctl 能力；
- O_PATH/accmode 入口校验；
- prepared-read fault/partial/drop；
- metadata inode/mount id 和 file-lock key；
- O_NONBLOCK 状态在 dup/fork 间是否共享。

### file locks

- len=0、溢出和负 offset 由 syscall 规范化；
- 同 pid 合并/覆盖/拆分；
- read/write 冲突矩阵；
- F_GETLK 返回交集和 pid；
- blocking wait signal interrupt；
- close-any-fd 的 POSIX cleanup；
- last-OFD 的 flock cleanup；
- process exit 与 PID reuse。

## 15. 回归矩阵

静态门禁：

```bash
cd os
python3 scripts/maintenance/check_offline_docs.py
make check ARCH=rv PROFILE=pre
make check ARCH=la PROFILE=pre
```

功能回归：

| 类别 | 必测场景 |
|---|---|
| fd alloc | close/reuse、minfd、RLIMIT、稀疏大 newfd |
| dup | offset/status共享、CLOEXEC 独立、dup2 replacement |
| fork | table COW、OFD 共享、父子不同 close 顺序 |
| clone | CLONE_FILES 实时共享、owner 先退出 |
| exec | CLOEXEC 普通/pipe/PTY/dirty file，失败回滚 |
| close_range | range、CLOEXEC、UNSHARE、预留槽不可见 |
| read lease | full/partial/EFAULT/Drop、两 reader 竞争 |
| pipe/FIFO | EOF/EPIPE/nonblock/open配对/poll/capacity/direct |
| socketpair | 双向、shutdown、dup 后方向关闭 |
| TTY/PTY | canonical/raw、VMIN/VTIME、signal、hangup、poll |
| device | serial/RTC/null/zero/random，stat=fstat |
| locks | GETLK/SETLK/SETLKW、split、flock、dup close、exit |
| cwd/root | CLONE_FS/copy、chdir/chroot、exec proc 数据 |
| concurrency | I/O 阻塞期间 dup/close/exec、fd registry 压力 |
| long run | forkheavy + pipe/PTY + open/close，heap/object计数回落 |

`self_test` 启用后，组件检查管道和字符设备 API、TTY 与随机设备读租约、管道就绪和 socketpair 双向读写。
[文件锁自检](src/file_lock/tests.rs) 持有额外引用模拟尚未退出的访问者，检查后来者
仍取到同一队列、最后访问者回收空条目，并检查 flock 升降级、POSIX 区间裁剪与两类锁的释放边界。
[VFS 聚合层自检](../../src/fd/tests.rs) 另外验证复制和共享 fd 表、OFD 生命周期和预留回滚。
真实任务阻塞、信号打断和 SMP 交错仍需用户态回归。
