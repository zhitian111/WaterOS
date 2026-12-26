# task syscall

[返回 impl-kernel](../../../README.md) · [任务系统](../../../../../../wateros-task/README.md)

本目录负责把 Linux 进程/线程 ABI 映射到 `wateros-task` 的 PCB、TCB、scheduler
和各资源侧表。创建流程采用“先创建未发布 task，初始化全部资源，再入队”，防止
SMP 下子任务提前运行。

## 文件与职责

| 文件 | 作用 |
| --- | --- |
| `clone.rs` / `vfork.rs` | fork、clone、clone3、vfork 创建和失败回滚。 |
| `resources.rs` | 创建事务、继承、失败回滚、执行时清理、线程退出和回收。 |
| `execve.rs` | ELF 替换、线程组收敛、CLOEXEC 和地址空间切换。 |
| `task.rs` / `wait.rs` | exit、wait4/waitid、资源回收与 SIGCHLD。 |
| `seccomp.rs` | WaterOS 私有进程调用限制。`0x100` 启用限制，`0x101` 返回 EOPNOTSUPP。没有 Linux BPF 过滤能力。 |
| `process.rs` | PID/TID、进程组、会话和 set_tid_address。 |
| `sched.rs` / `priority.rs` / `ioprio.rs` | policy、affinity、nice、I/O priority。 |
| `rlimit.rs` | rlimit/umask 读写及目标进程权限。 |
| `pidfd.rs` | pidfd open/signal/getfd、poll 以及 waitid(P_PIDFD)。 |
| `personality.rs` / `unshare.rs` / `rseq.rs` | 执行域、命名空间探测和运行时兼容。 |

## 当前能力

- fork/clone/clone3、线程 TLS/TID/clear-child-tid、vfork 父等待、execve 和多线程 exec。
- exit/exit_group、wait4/waitid，支持 exited/stopped/continued、WNOWAIT 和 P_PIDFD。
- PID/TID、PGID/SID、job-control 相关查询和修改。
- 五类调度策略、参数/属性、affinity、getcpu、RR interval、nice 与 I/O priority。
- rlimit、umask、personality、prctl 常用项及 parent-death signal。
- pidfd_open、pidfd_send_signal(NULL siginfo)、pidfd_getfd、退出 poll。

## 生命周期与锁

`clone.rs::create_child` 先创建尚未入队的调度实体。`resources::PendingChild` 从此处接管失败回滚。
成功继承资源和写入 TID 后，父任务可预留一个 pidfd 编号。编号回写与 cgroup 更新都成功后，
VFS 才一次发布句柄和 CLOEXEC。任一步失败均撤销原表中的预留，随后回滚未发布子任务。
最后由 `publish` 让子任务入队。
vfork 父任务在发布后等待子任务 exec 或退出。

| 标志 | 共享范围 |
| --- | --- |
| `CLONE_VM` | 进程持有同一个地址空间对象，SysV SHM 映射只计一次 |
| `CLONE_FILES` | 共享描述符表。普通 fork 只共享打开文件对象 |
| `CLONE_FS` | 共享根目录、cwd、umask。执行路径、argv、env 和 auxv 保持独立快照 |
| `CLONE_NEWNS` | 新建挂载命名空间，与 `CLONE_FS` 互斥 |
| `CLONE_SIGHAND` | 跨进程共享处理器，需同时指定 `CLONE_VM` |
| `CLONE_SYSVSEM` | 共享 SEM_UNDO 列表，最后一个成员离开时回放 |
| `CLONE_THREAD` | 同一进程中的线程，要求共享 VM 和处理器。TLS、信号 mask、clear_child_tid 由线程持有 |

`unshare` 使用两架构的 generic64 编号 97，可分离 FILES、FS、NEWNS 和 SYSVSEM。
分离挂载命名空间时同时复制文件系统上下文。exec 自动分离文件描述符表和信号处理器表。

### wait4/waitid 的事件语义

`wait4`（内部与 `waitpid` 共用入口）支持任意子进程、指定 PID、当前进程组和指定进程组筛选。
退出事件会 reap zombie 并累计 child rusage；`WUNTRACED` 返回尚未消费的停止事件，`WCONTINUED`
返回继续事件，二者只消费事件标志而不回收进程。status 分别使用 Linux 的退出高 8 位、
`(stopsig << 8) | 0x7f` 和 `0xffff` 编码。`WNOHANG` 在有匹配子进程但没有匹配事件时返回 0。
`select_child_event` 由 wait4 和 waitid 共用。一个 PCB 已退出但最后的 TCB 尚未切栈时，继续寻找其它可报告事件。
没有可报告事件时，阻塞调用等待具体线程完成退出，高优先级等待者不会反复抢回 CPU。
`waitid` 的非阻塞空结果会清空 siginfo，避免调用者把旧 PID 当成新事件。

`waitid` 额外支持 `P_PIDFD`、`WNOWAIT` 和 `siginfo_t` 结果。`WNOWAIT` 对退出、停止和继续事件都只读取
状态：退出进程仍保留为 zombie，CPU 时间不计入父进程，后续 `waitid`/`wait4` 可以再次观察并完成回收。
其 `si_status` 使用原始退出码或信号号，`si_code` 区分
`CLD_EXITED/KILLED/DUMPED/STOPPED/CONTINUED`，不能复用 wait4 的 status 位编码。
`wait4` 和普通 `waitid` 消费退出事件后，先累计子进程 CPU 时间并释放所有线程的残留状态，
再复制 status、siginfo 和 rusage。此时复制失败会返回 `EFAULT`，同一退出事件不能再次消费。
`WNOWAIT` 不消费退出事件，停止和继续事件也只在用户写入完成后消费，复制失败时可重试。
默认处置的 SIGCHLD 不打断等待。捕获信号时按 handler 的 `SA_RESTART` 与 syscall restart 表
决定重启或返回 `EINTR`。

### exit 与 reap 的资源边界

线程在自己的退出路径上处理 clear_child_tid、robust futex 和运行期绑定。组退出请求其他线程解除等待，
使它们有机会释放栈上的 I/O 租约。最后一个线程统一释放进程记录锁、处理控制终端、记账并通知父进程。
凭证保留到 reap。wait 只执行最终清理，回收时不会再次按旧地址空间句柄解除共享映射。
exec 终止的同组线程由 `resources::exec` 统一收尾。

## 增加 task syscall 的落点

- 纯查询（getpid/getcpu）：读取 task/platform snapshot，最后复制输出。
- 调度属性：先做目标任务权限检查，再调用 scheduler API；不直接修改 TCB 私有字段。
- clone flag：更新 flag 白名单、组合约束、继承、失败回滚、exec 和退出五处。
- prctl/rlimit side table：明确 fork 复制规则、线程共享规则、exec 重置规则和 drop 函数。
- wait 选项：同时维护 stopped/continued/exited 选择、`WNOWAIT`、status/siginfo 用户复制和 reap 时机。

## 定向回归

1. fork 后父子返回值、COW、共享 offset 与独立 fd flag；
2. clone 线程 TLS、parent/child TID、clear-child-tid futex wake；
3. 任一用户输出指针 `EFAULT` 时无不可见 child 和 side-table 泄漏；
4. 多线程 exec 后只剩调用线程，CLOEXEC 生效，旧地址空间释放；
5. exit/wait/pidfd 的 stopped/continued/exited 与 `WNOWAIT`；
6. forkheavy 重复运行，任务、fd、pipe、地址空间和内存回到稳定基线。

## 已知边界

- `CLONE_PIDFD` 已接入 clone/clone3 创建事务和失败回滚；`CLONE_INTO_CGROUP` 目前只接受当前已支持的
  cgroup 目录句柄，不具备 Linux cgroup v2 的完整控制器迁移语义。
- pidfd_send_signal 的非空 siginfo 尚无 queued payload 语义，返回 `EOPNOTSUPP`。
- rseq 保持 `ENOSYS`：完整实现必须在每次迁移/抢占时更新用户 rseq area 并处理 abort IP。
- setns 和完整 namespace 尚无 namespace fd/引用生命周期。
- 部分 rlimit（AS、MEMLOCK、NPROC）仍需在每一条资源分配路径统一计费。

## 扩展方向

优先把 `CLONE_PIDFD` 纳入 fork 的可回滚 fd 安装事务；随后实现 rseq 上下文切换
hook、namespace fd/setns、精确 rusage 和 capability 驱动的跨进程权限。所有新增
功能都应同时覆盖 fork/clone/exec/exit/reap 五个生命周期节点。
