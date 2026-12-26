# 第三阶段 · 任务和共享资源

[总计划](README.md) · [标志与生命周期](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/README.md) · [回归](../../workflows/kernel-design.md)

## 设计与迁移

1. 普通 fork、vfork 和线程创建共用一个未发布事务。继承完成后才发布，用户回写或绑定失败时撤销资源和调度实体。
2. 将页表所有权放入 PCB。进程快照只供观察。最后一个地址空间引用离开时释放 SysV SHM 登记及页表。线程退出不会误拆同一映像的共享段。
3. 将创建掩码与 cwd、root 一起放入 VFS 文件系统上下文。参数和执行路径从中分离。描述符、处理器、信号量调整和挂载命名空间各自服从 clone 标志。
4. exit 与 exit_group 共用收尾。退出线程处理运行期绑定，最后一个线程处理进程锁、终端、记账与通知。父进程回收只释放残留状态和凭证。

## 失败路径

`CLONE_PIDFD` 在子任务完成文件表继承后才预留父表中的一个编号。VFS 通过与 pipe2 和
socketpair 相同的预留机制保护编号。用户回写或 cgroup 更新失败会取消原表的预留，
不会按 fd 号关闭已发布的对象。共享表的任务只能在发布后看到带 CLOEXEC 的 pidfd。

`wait4` 和 `waitid` 统一从进程退出状态取得退出码。普通等待成功摘下 zombie 后先记账，
再释放所有线程的凭证、信号和 robust 状态，最后回写用户输出。此时坏指针会得到
`EFAULT`，同一退出事件随后已不可用。`WNOWAIT` 只观察，坏指针不影响重试，也不会重复记账。

## CPU 用量随进程回收

[进程控制块](../../../os/components/wateros-task/task-impl/impl-core/src/process.rs) 分开保存
已退出线程的调度 tick 和本进程通过 wait 收到的子树 tick。fork 时两项清零，同一进程的线程共享计数，
exec 保留已累计的用量。线程第一次发布退出时计入自己的用量，提前清理非主线程或重复发送退出通知
都不会改变已累计的值。调度快照在进入进程表锁之前取得。

普通 wait 在进程表锁内重新检查父子关系和退出状态，成功摘下子进程后，把这两项的和一次性计入父进程。
因此已经由子进程回收的孙进程也能向上汇总。`WNOWAIT` 读取同一份退出快照，
并发等待失败、内核主动清理或重复 wait 均不会额外记账。进程资源在解锁后释放。
`times` 和 `getrusage(RUSAGE_CHILDREN)` 都从当前进程读取累计值，系统调用层不再保留以 PID 为键的表。

当前调度器只有一份运行 tick，按 100 Hz 换算，统一填入用户时间，系统时间为零。
这是一份近似的总 CPU 用量，尚无法区分用户态与内核态。这里没有改变调度器的计时方式。

## 回归和限制

在 os/ 执行以下命令，另以双核重跑同组用例。RISC-V 的 musl 通过旧 clone 传入已废弃的 DETACHED 位，旧入口忽略该位，clone3 仍拒绝它。
unshare 编号用两套交叉编译器的 sys/syscall.h 确认为 97。信号组件测试覆盖共享和 exec 分离。

[lifecycle.c](../../../os/scripts/testing/kernel_design/lifecycle.c) 同时检查 pidfd 回写失败后
编号可重用、共享表与复制表对 pidfd 的可见性、等待结果与 rusage 的错误回写、`WNOWAIT`
重试及回收后的 CPU 记账。三级进程用例比较两次 `WNOWAIT` 与最终 `wait4` 的用量，
并用 `times` 和 `getrusage` 验证孙进程用量向上合并一次，坏指针回写也遵循相同的消费边界。
VFS 自检检查预留期间的 close、dup3、fork 和并行分配。

```sh
for arch in rv la; do
    python3 scripts/testing/kernel_design_smoke.py --arch "$arch" --case lifecycle --case fd --smp 8
done
cargo test --offline --manifest-path components/wateros-ipc/ipc-signal/signal-impl/impl-core/Cargo.toml
```

仍只允许线程组主线程提交 exec。SysV SHM 映射变更与 fork 快照冲突会返回 EAGAIN。
失败时撤销内核持有的资源，无法撤回已经成功写入用户内存的字节。
