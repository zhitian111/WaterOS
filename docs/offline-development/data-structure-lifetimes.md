# 资源归属、生命周期与锁顺序

[离线开发索引](README.md) · [调用链](architecture-and-call-chains.md) · [回归手册](testing-playbook.md)

新增字段时先确定谁持有它、谁只拿快照、什么事件释放最后一份引用。下表按当前实现列出交接点。
下文 `sys/` 相对 [syscall 实现](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/)，
`process/` 相对 [任务核心](../../os/components/wateros-task/task-impl/impl-core/src/)。
创建、运行、回收三阶段的跨组件操作统一看 [sys/task/resources.rs](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/resources.rs)。

## 1. 身份与资源表

`TaskId` 是内核调度实体和任务绑定的键，`ThreadId` 是用户可见 TID，`ProcessId` 是线程组 PID。
通过 `process_task_snapshot`、`task_id_for_thread`、`leader_task_for_process` 转换。即使首线程 TID 与 PID 数值相同，
也不能拿 PID 直接查以 TaskId 为键的表。`fd` 只在对应描述符表的某一时刻有效。

| 资源与权威实现 | 创建和共享 | 成功 exec | exit、回收或最后释放 |
| --- | --- | --- | --- |
| 调度实体与进程关系。`ProcessControlBlock`、`process/{creation,relations,exit,wait}.rs` | 新进程建立 PID 和父子关系，线程只增加同组成员和 TID 索引 | 当前实现要求组长提交，先收敛兄弟线程 | 成员各自退出，最后线程完成进程退出。父进程 wait 才消费僵尸，非组长退出成员可单独回收 |
| 用户地址空间。[AddressSpaceOwner](../../os/components/wateros-task/task-impl/impl-core/src/address_space.rs) | PCB 持有 `Arc<AddressSpaceOwner>`。普通 fork 建 COW 空间，`CLONE_VM` 克隆强引用。`AddressSpaceRef` 只是 token 与不可复用编号的快照 | 切换运行映像，替换 PCB 引用，锁外放下旧引用 | 撤销子进程、换映像、摘除 PCB 都可能是最后一次释放。退出到 wait 之间仍可有 owner |
| SysV SHM。`sys/ipc/shm.rs`、`ipc::shm` | attachment 归地址空间。独立 fork 由 `fork_attachments` 复制登记，共享空间不增加一份 | 只替换调用方的地址空间引用 | 显式 `shmdt` 或地址空间实际回收时调用 `release_attachments`。退出任一共享线程都不能批量 detach |
| cwd、root、umask 和挂载命名空间。`vfs::{cwd,mount_ns}` | `CLONE_FS` 共享 cwd 组，默认复制。挂载空间默认共享，`CLONE_NEWNS` 复制 | 当前任务保留 | `release_bindings` 解除 TaskId 绑定，别的共享者继续使用 |
| FD 表与打开文件。[fd_table.rs](../../os/components/wateros-vfs/vfs-impl/impl-fd-session/src/fd_table.rs)、[open_description.rs](../../os/components/wateros-vfs/vfs-impl/impl-fd-session/src/open_description.rs) | `CLONE_FILES` 共享表，默认复制槽，槽持有 `OpenFileDescription` 强引用。`FD_CLOEXEC` 属于槽，偏移和状态标志属于对象 | 先分离共享表再关闭 CLOEXEC 槽 | exit 解除任务绑定。最后一个槽和在途 I/O 租约都释放后 `close_once` 关闭实际句柄 |
| POSIX 文件锁与 `flock`。`impl-fd-session/src/file_lock.rs` | 前者按 PID 和 inode，后者按打开对象的 owner | CLOEXEC 实际摘除的文件走关闭语义 | 同进程关闭该 inode 的任何别名会释放对应 POSIX 记录，末线程退出再清 PID 锁。`flock` 随 OFD 最后释放 |
| Unix socket 与 epoll。`unix_sock.rs`、`epoll_fd.rs` | 端点或实例在具体句柄中，dup 与普通 fork 都可观察同一对象。Unix 地址绑定另有地址索引 | 随槽关闭或保留 | `EpollInterest` 以注册时 fd 和原 OFD 身份区分，持弱引用。旧对象过期后扫描或控制操作清理，复用数字不会改指向 |
| 凭证。[wateros-cred](../../os/components/wateros-cred/README.md) | TaskId 条目有独立 `no_new_privs`，引用含 UID/GID、附加组、能力和 keep_caps 的进程凭证。fork 复制，线程共享进程凭证并继承线程标志 | `cred::on_exec` 使用最终执行文件元数据，考虑 no_new_privs 和 set-id 规则 | 普通退出保留到 `resources::reap`。未发布回滚、exec 收敛的兄弟线程直接 `drop_task_cred` |
| 信号。`ipc-signal/signal-impl/impl-core/src/{state,registry}.rs` | 进程处置、进程待处理集与线程掩码、线程待处理集分别管理。`ForkSignalPolicy` 决定处置复制、共享或清理。`PendingSignals` 同时保存位和来源 | `resources::exec` 调用 `ipc::signal::exec_process` 更新处置和移除兄弟状态 | `exit_thread` 通知退出，`drop_thread_and_empty_process` 负责回收。取出和恢复待处理信号使用 `PendingSignal`、`TakenPendingSignal` 自带的 `source` |
| SysV 信号量。`sys/ipc/sysv_sem.rs` | `SEM_UNDO` 按撤销组、semid、semnum 记录。`CLONE_SYSVSEM` 调用 `share_undo`，普通 fork 不继承调整量 | 调用方保留，兄弟解除绑定 | `release_undo` 解除任务绑定，组的最后一个使用者离开才应用调整。`unshare` 也可能触发 |
| `clear_child_tid`、robust list、futex 等待 | 清零地址在任务记录，robust 状态按 TaskId，等待按 futex key 和任务登记 | 先在旧映像处理兄弟 robust list，再清被终止者的绑定 | exit 在用户映像仍可用时写零、栅栏、唤醒，再做 robust 清理和等待撤销。reap 只清残留记录 |
| timer slack。`sys/task/task.rs` | `copy_timer_slack` 复制到子任务 | 保留当前值 | 运行绑定解除时 `drop_timer_slack`。无需在 wait 重做 |

## 2. 创建事务与失败出口

用户初始进程由 [user_init.rs](../../os/src/user_init.rs) 的 `start_init_process` 装载 ELF、准备栈和任务上下文，
初始化凭证、挂载空间、cwd、程序元数据、前台进程组，最后 `start_user_task`。常规创建走
[sys/task/clone.rs](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/clone.rs) 的 `create_child`。

1. 验证 flags 和用户参数。`CLONE_THREAD` 要求 `CLONE_SIGHAND`，后者要求 `CLONE_VM`。
   `CLONE_FS` 与 `CLONE_NEWNS` 互斥。线程创建前的 `reap_members` 只收已经退出的非组长成员。
2. 新建地址空间先申请 `MappingGuard::snapshot`，再复制页表和 VMA。与 SHM 映射修改冲突返回 `EAGAIN`。
   `CLONE_VM` 走共享路径。PCB 接管前失败，由创建者释放新空间；共享路径不能销毁父空间。
3. `fork_current_parented` 或 `clone_current_thread` 成功后得到尚未发布的任务。
   `PendingChild::inherit` 执行上表继承策略，释放 SHM 快照保护后才写用户参数。
4. 检查 TID 写回、pidfd 安装及 cgroup 回调。pidfd 在继承 FD 表之后预留，失败不得留下悬空槽。
   已经写给用户的字节不能回滚。失败注入应核对内核资源和调度可见性。
5. 注册 vfork 等待后 `PendingChild::publish` 才让子任务可调度。退出创建临界区后父任务才能等待子任务完成 exec 或 exit。
   发布前返回错误由 `PendingChild::drop` 解除绑定、释放凭证，撤销任务和信号登记。

## 3. 换映像、退出与回收

| 节点 | 顺序和失败边界 |
| --- | --- |
| [do_execve](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/execve.rs) 准备 | 先检查路径、目录搜索及文件执行权限，再读 argv 和 envp，装载程序和解释器，准备新栈及信号状态。提交前失败释放尚未发布的新空间，保留旧映像 |
| exec 提交 | 先处理旧地址空间中兄弟线程的 robust list，`terminate_other_threads_for_exec` 收敛线程。`resources::exec` 清兄弟绑定、分离并关闭 CLOEXEC，更新凭证和进程信息。`execve_current` 先换调度上下文，再替换 PCB 地址空间，锁外释放旧引用，通知 vfork |
| [finish_exit](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/task.rs) | `exit_group` 先标记 `Exiting` 并中断或请求兄弟重新调度。阻塞 syscall 必须能在本线程栈上退出，直接远程改为 Exited 会跳过租约和 guard 析构 |
| 每个退出线程 | `resources::exit` 处理 clear-child-tid，写零失败仍唤醒。robust 清理后 `release_bindings` 按 timer slack、撤销组、futex 等待、cwd、挂载空间、FD 表和终端事件的顺序收尾。随后 `record_current_task_exit` 记录退出、通知信号层 |
| 最后一个线程 | 完成进程级文件锁、控制终端、记账、SIGCHLD 及父进程等待通知。退出路径完成 vfork 通知后进入 `exit_current`。父进程无需先 wait 才能看到管道 EOF |
| 停止和继续事件 | 进程表锁内原子领取最新通知，`WNOWAIT` 只读。用户写回失败只能恢复原代次并重新通知。期间发生的新事件优先 |
| [wait4 / waitid](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/wait.rs) | `WNOWAIT` 只读 `exited_child_ticks`，不消费、不记账。消费走 `select_child_event` → [reap_waited_child](../../os/components/wateros-task/src/process.rs)，成功摘除时向父进程累计一次子树 ticks，逐个成员 `resources::reap`，再拷贝结果。此时 `EFAULT` 也已消费 |

## 4. 锁顺序与锁外动作

以下是特定路径上的约束，不能据此推出所有组件共享一把全局锁。
“先取得快照再进下一把锁”要求上一个 guard 已经释放。RAII 析构可能关闭设备、唤醒等待者或销毁地址空间，
因此还需核对最后一份强引用的释放位置。

| 路径与源码锚点 | 锁内允许的工作 | 必须分开或解锁后执行 |
| --- | --- | --- |
| [切栈](../../os/components/wateros-task/task-scheduler/scheduler-impl/impl-multi-class/src/dispatch.rs)与[退出发布](../../os/components/wateros-task/task-scheduler/scheduler-impl/impl-multi-class/src/scheduler/runqueue.rs) | 源 CPU 标记正在切出，关闭本地中断，释放调度器锁后调用 `__switch` | 首次进入或恢复时重新读取本地 CPU，在新栈上调用 `finish_switch`。此后才可把旧任务发布到远核或允许回收其 TCB |
| `record_current_task_exit`、`reap_waited_child` | 先在进程表外取调度 tick 或检查各 TCB 已 Exited。进程表内复核父子关系、摘除和合并记账 | 不持进程表锁调用调度器回收 TCB。被摘除的 PCB 和旧地址空间引用在进程表锁外析构 |
| `vfs::fd::current_io_lease`、`alloc_fds_with` | 注册表内取得 OFD 强引用或在原表预留编号，关闭/替换时摘下实际槽 | 用户写回、具体句柄 I/O、最后关闭和 PTY 通知均放在注册表外。发布失败向原表归还预留，不能重新查同号 fd |
| `SharedIoHandle::with_io`、`with_io_detached`、`prepare_read` | OFD 锁内短时访问句柄，或取得临时副本、读取预留 | 不持 OFD 锁调度、等待设备、拷贝用户页或重入同一对象。锁外使用并关闭副本，按成功拷贝字节数提交读取 |
| [页缓存](../../os/components/wateros-vfs/vfs-impl/impl-page-cache/src/file_cache.rs) | 遵循 `files` → 单文件 `RwLock` → `state`。缓存锁内选槽、复制写回数据和期望版本 | 解 `state` 后执行下层 I/O。回来复查重复装页和版本，不能清除并发写入产生的脏标记。下探根卷后禁止反向等待文件锁 |
| `EpollInstance::{snapshot,claim,cancel,commit}` | 复制 interest、检查弱引用是否过期、核对版本和认领状态 | 在兴趣集合锁外升级引用、探测目标、拷贝事件和释放强引用。失败取消认领，成功才更新 ET 观察状态和 ONESHOT，旧快照不能改写新 MOD |
| `WaitQueue::wait_interruptible_while`、`PollDeadline::wait_next` | 在调度临界区复查对象就绪和待处理信号，谓词只能短时访问必要状态 | 生产方先更新对象并释放对象锁，再唤醒调度器。反向持对象锁进入调度器会与等待谓词冲突。谓词不能再次调度或拷贝用户页 |
| [PendingSignals](../../os/components/wateros-ipc/ipc-signal/signal-impl/impl-core/src/state.rs) 与 `sys/ipc/signalfd.rs` | 同一 registry 操作更新位和来源。普通同号信号合并时保留第一份来源，强制同步异常可替换为当前故障地址 | 先取走记录再在锁外写用户内存。`restore_pending_record` 恢复未提交记录及其来源，不在 syscall 层平行保存发送者 |
| `sys/ipc/futex.rs`、`ipc::futex::wait_while` | 调度器锁外读取用户字，锁内用等待序列确认是否错过唤醒 | 锁内不做用户地址翻译。超时、信号、正常唤醒和退出都要检查等待记录是否解除 |
| `sys_shmat`、`sys_shmdt`、`fork_attachments` | `MappingGuard::change` 与快照保护互斥。SHM registry 分段查询、预留、提交或回滚 | 进入 MM 前释放 SHM 表锁。在地址空间独占期间先准备映射，登记成功后才提交页表替换。失败时先释放相关锁再取消登记 |
| `sysv_sem::release_undo` | 进入 `SEMAPHORES` 前取得任务快照和时间，锁内检查组成员与调整量 | 不在信号量表内回查任务信息。阻塞操作先导入用户参数，等待前退出表锁 |
| [UserAddressSpaceCell](../../os/components/wateros-mm/mm-impl/common/src/user_aspace.rs) | 按非复用编号查表，普通读者借 `SpaceSlot`，需要刷新的操作持有控制块至同步结束。页表、VMA 和帧引用由槽位锁串行化 | 释放地址空间锁后做本地失效和远端 shootdown。销毁时确认失败则隔离 ASID，不能提前复用 |

## 5. 销毁与泄漏排查

`AddressSpaceOwner::drop` 关闭句柄入口，之后的新访问失败。调度器在切栈后或 exec 完成后、
调度锁外交还活动 CPU 引用。LoongArch 先切离旧 PGDL。最后的使用者离开后，
[控制块](../../os/components/wateros-mm/mm-impl/common/src/user_aspace.rs)从槽中取走页表，
与已进入临界区的读者互斥。未进入临界区的旧借用只能看到空槽。
锁外依次清理 SHM 附件、共享页写回及表帧。历史 CPU 掩码用于远端失效确认，
成功才归还 ASID。排查时分开统计已注销但仍有 CPU 使用的空间、尚在同步 TLB 的写者和空槽。

`MAP_FIXED` 的准备阶段保留旧叶，先准备 VMA、目录页、数据帧和装载内容。
检查失败时由预留对象释放新资源。写回到文件的内容不随内存映射回滚。
`MREMAP_FIXED` 是另一条移动路径，详见[地址空间事务](../../os/components/wateros-mm/mm-impl/common/README.md)。

### 压力测试泄漏定位

`forkheavy` 中内核 heap 单调上涨时，每轮或固定间隔采样：

- task/process 数：running、blocked、exited、zombie、reaped；
- 地址空间/VMA/PTE/物理帧对象数；
- fd table、OFD、pipe endpoint、epoll watch 数；
- signal/robust/futex waiter/SHM attachment/SEM_UNDO 表项数；
- heap used/free 与最大单次 allocation。

判断方法：

- task 数回落但 heap 不回落：优先查 task 外部侧表或 allocator 碎片。
- zombie 数增长：查 parent wait、SIGCHLD 与 reap 条件。
- task 数回落但 aspace 增长：查 abort/exec/reap 的地址空间 owner。
- fd/OFD 增长：查 clone 回滚、exit-time 清表和共享表 owner refcount。
- futex waiter 增长：查 timeout/signal/exit 三个取消出口。
- used 上升后稳定：可能是缓存/高水位，不等同泄漏；继续跑多轮观察平台期。

## 6. 新增任务状态的检查表

在设计说明中记录以下决定。

| 问题 | 必填答案 |
| --- | --- |
| registry key | TaskId、TID、PID、地址空间、共享表、OFD 或撤销组，为什么 |
| initial spawn | 默认值和失败语义 |
| fork | copy/share/reset |
| pthread clone | copy/share/reset |
| exec | preserve/reset/drop |
| thread exit | 哪些副作用必须立即发生 |
| process last-thread exit | 哪些进程级资源释放 |
| reap | 哪些 zombie 状态最终删除 |
| abort before publish | 如何完整回滚 |
| lock order | 与 task/MM/VFS/IPC 锁的顺序 |
| regression | 哪个测试覆盖成功、失败、并发和重复清理 |

至少编写一个“创建到一半失败”的回归，以及一个“父进程不立即 wait”的回归；只测正常 fork/wait 无法证明生命周期完整。

先从 `os/` 执行 `python3 scripts/testing/host_tests.py --case process --case cred --case ipc --case vfs`，
再按[用户态回归流程](../workflows/kernel-design.md)选择 `lifecycle`、`fd`、`ipc` 等用例，在两架构复查真实 syscall 和并发路径。
