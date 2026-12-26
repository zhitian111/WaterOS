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

## 回归和限制

在 os/ 执行以下命令，另以双核重跑同组用例。RISC-V 的 musl 通过旧 clone 传入已废弃的 DETACHED 位，旧入口忽略该位，clone3 仍拒绝它。
unshare 编号用两套交叉编译器的 sys/syscall.h 确认为 97。信号组件测试覆盖共享和 exec 分离。

[lifecycle.c](../../../os/scripts/testing/kernel_design/lifecycle.c) 同时检查 pidfd 回写失败后
编号可重用、共享表与复制表对 pidfd 的可见性、等待结果与 rusage 的错误回写、`WNOWAIT`
重试及回收后的 CPU 记账。VFS 自检检查预留期间的 close、dup3、fork 和并行分配。

```sh
for arch in rv la; do
    python3 scripts/testing/kernel_design_smoke.py --arch "$arch" --case lifecycle --case fd --smp 8
done
cargo test --offline --manifest-path components/wateros-ipc/ipc-signal/signal-impl/impl-core/Cargo.toml
```

仍只允许线程组主线程提交 exec。SysV SHM 映射变更与 fork 快照冲突会返回 EAGAIN。
失败时撤销内核持有的资源，无法撤回已经成功写入用户内存的字节。
