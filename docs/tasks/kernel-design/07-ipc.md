# 第七阶段　IPC 等待、唤醒与 epoll 交付

[阶段索引](README.md) · [IPC 组件](../../../os/components/wateros-ipc/README.md) · [poll 手册](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/poll/README.md)

## 从一个管道看等待边界

读者看到空管道后释放对象锁。若写者在读者真正入队之前写入数据，单纯的“先检查，再睡眠”
会错过这次唤醒。读者现在通过 `wait_interruptible_while` 在调度器锁内重新检查管道。
条件已变化就直接重试 I/O，仍需等待时先检查可打断信号，再登记队列和超时。
发送方发布数据或 pending 后必须释放自己的锁，再去唤醒调度器。调度器内的条件闭包
禁止访问用户内存、再次调度或持有其他对象锁。

管道、eventfd、signalfd 与 futex 使用相同的登记顺序。futex 在调度器外检查用户字，
在临界区只比较队列和单个 waiter 的唤醒序号。被唤醒、信号打断和超时都走原有的
等待登记回收逻辑。信号发送和等待复查都使用 `pending_should_wake`，使默认忽略的
SIGCHLD 能留在 pending 中供同步等待者读取，同时避免普通等待被意外中断。

## 接手时如何选择接口

| 场景 | 入口和责任 |
| --- | --- |
| 对象有自己的等待队列 | 首先尝试操作。需要阻塞时释放对象锁，调用 `WaitQueue::wait_interruptible_while`。醒来重新检查。 |
| 网络 socket 或 SysV 对象 | 检查前观察 `ChangeEvent`，锁外按剩余时间等候。SysV 消息与信号量分开通知，套接字与多路复用共享 `IO_CHANGES`。 |
| poll、select、epoll | 先观察序号再全量扫描。`PollDeadline::wait_next` 释放所有临时租约后复查序号和信号，按最近期限等待。 |
| futex | WAIT 按相对时长创建单调截止时间，WAIT_BITSET 接收绝对时间并按标志选时钟。先检查值，再判超时。 |
| 后端需要记录两次扫描间的就绪变化 | 实现 `VfsIoHandle::poll_snapshot`，在更新状态时推进相应方向的通知序号。不得在 epoll 中根据设备种类或缓冲长度猜测。 |

超时进入调度器时统一向上取整为 tick，等待循环复查原截止时间，避免重复睡眠重置预算。
队列参数 `None` 表示无限，`Some(0)` 表示本次等待立即超时。poll 的零超时仍扫描一次。
先导入用户数组，最终返回时才写回结果。负 fd 的 revents 清零，select 按每个集合的就绪位计数。

## 边沿与交付

原来的单个 `edge_ready` 位无法区分管道持续可读和期间被读空又写入两种情况。
`VfsPollSnapshot` 同时携带就绪位、读通知序号和写通知序号。管道从空变为有数据时
推进读序号，满管道释放空间或缓冲耗尽时推进写序号。FIFO、流式 Unix socketpair
沿用管道快照。eventfd 按计数上下界的变化更新方向序号。

EPOLLET 关注新增就绪位或当前就绪方向的序号变化。初次注册时，即使管道内已有数据，
只要可写也会报告 EPOLLOUT。每个关注项在复制前按版本领取，复制成功后提交快照。
ONESHOT 在成功交付后禁用，MOD 重新武装。复制失败释放领取，保留未交付事件。
新注册、删除与重新武装不会被旧扫描覆盖。嵌套 epoll 的查询不消耗内层事件。

多 fd 共用变化通知，允许无关对象唤醒后重查。仅在后端尚未提供可靠通知时按 tick 回退，
timerfd 提供自身的下一次到期时间。
只有当前电平的后端使用默认快照，无法恢复两次扫描之间已经消失的状态变化。
网络协议栈和 Unix 数据报如要获得相同的边沿保证，需要由各自的状态所有者提供通知序号。

## 验证

从 `os/` 运行以下命令。前两项分别检查方向序号、掩码和默认忽略的信号。内核的
`self_test` 增加了管道部分读取、读空、重新写入的通知序号检查。
[用户回归](../../../os/scripts/testing/kernel_design/ipc.c) 覆盖 ET、ONESHOT、坏指针回滚、
嵌套轮询、socketpair、多 fd 唤醒、futex 超时、信号与临时掩码恢复。

```bash
cargo test --offline --manifest-path components/wateros-vfs/Cargo.toml -p wateros-vfs-api-v0 --lib
cargo test --offline --manifest-path components/wateros-ipc/Cargo.toml -p wateros-ipc-signal-impl-core --lib
python3 scripts/testing/kernel_design_smoke.py --arch rv --case ipc
python3 scripts/testing/kernel_design_smoke.py --arch la --case ipc
```
