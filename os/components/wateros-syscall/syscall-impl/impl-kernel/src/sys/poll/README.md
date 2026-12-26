# poll/select/epoll 开发手册

[返回 impl-kernel](../../../README.md)

generic64 的 libc 通过 `ppoll` 和 `pselect6` 进入 `poll_multiplex.rs`。`poll_engine.rs` 负责扫描，所有接口与 epoll 共用 `PollDeadline::wait_next`。本目录的 `epoll.rs` 处理 ABI，
长期 epoll interest 状态在 impl-kernel 根目录 `epoll_fd.rs`。所有对象最终通过 `VfsIoHandle::poll_snapshot`、`poll_revents`
或 socket snapshot 给出 readiness。

## 核心结构

| 结构 | 位置 | 不变量 |
| --- | --- | --- |
| `PollSet/PollFd` | `poll_engine.rs` | 最多 1024 项；负 fd 忽略，坏正 fd 报 `POLLNVAL` |
| `PollDeadline` | `poll_engine.rs` | 绝对 monotonic deadline；纳秒向上取整到 scheduler tick |
| `PollSigmaskGuard` | `poll_engine.rs` | ppoll/pselect 临时替换 mask，任何返回路径都恢复 |
| `EpollInstance` | `epoll_fd.rs` | interest map、LT/ET/ONESHOT delivered 状态和用户 data |
| `EpollHandle` | `epoll_fd.rs` | VFS 持有实例。兴趣项用 `WeakFdIoLease` 观察原对象，最后一个强引用释放后自动失效 |

## poll 阻塞链

```mermaid
flowchart TD
    A[导入 pollfd/fd_set 和 timeout] --> B[观察 I/O 序号并驱动网络栈]
    B --> C[逐 fd 调 poll_revents]
    C --> D{ready > 0?}
    D -->|是| E[回写用户数组并返回数量]
    D -->|否| F{deadline 到期或 signal?}
    F -->|到期| G[返回 0]
    F -->|signal| H[返回 EINTR]
    F -->|否| I[锁内复查序号与信号并按最近期限等待]
    I --> B
```

每轮在扫描前观察 `IO_CHANGES`，扫描结束后计算调用截止时间和各后端 `poll_rescan_ticks`
的最小值，释放所有临时租约后才等待。序号已变化时直接重扫。适用于多 fd 和空列表。
epoll 增删改关注项、取消预留和提交交付也发布变化。管道、Unix 与网络套接字、eventfd、
inotify 依赖通知，timerfd 加入到期时间。仅支持电平查询的旧后端默认每 tick 复查。
就绪扫描和用户复制都在调度器锁外。零超时也会完成一次扫描并
清除无事件的输出位。select 按 read/write/except 三个集合中的就绪位总数返回结果。

## epoll 语义

`epoll_ctl` 在 instance 锁内增删改 interest，但不能持锁调用可能睡眠的对象操作。wait 扫描目标 fd 后
按 LT/ET/ONESHOT 更新交付状态。ET 比较新增就绪位与就绪方向的通知序号。管道、FIFO、
流式 Unix socketpair 与 eventfd 能识别扫描间的清空重写。网络协议栈等只有电平快照的后端，
仍要求至少观察到一次下降沿。嵌套查询只观察，不领取事件。

一次交付先在实例锁内按注册版本领取，锁外复制，成功才提交新快照并按 ONESHOT 禁用。
失败时撤销领取。MOD 重新武装，并发 MOD、DEL 或 fd 复用都不能被旧交付覆盖。

## 用户复制与 signal mask

输入数组先完整导入并限制数量；输出先在内核形成结果，再复制。pselect6 的第六参数是指向
`{sigmask,sigsetsize}` 的结构而非直接 mask。临时 mask 必须覆盖“检查 pending → 睡眠”的竞态窗口，
正常返回、超时和错误路径由 guard 恢复旧 mask。因可交付信号中断时，恢复延迟到信号帧和 sigreturn 路径。

## 回归

覆盖零 timeout、无限 timeout、坏 fd、关闭 pipe 两端、TTY/eventfd/timerfd/signalfd/inotify/pidfd、TCP
connect/listen、signal EINTR、临时 mask 恢复、epoll LT/ET/ONESHOT、重复 ADD/MOD/DEL、fork 后 epoll 和
目标 fd close。高并发性能优化不能以丢失 wakeup 为代价。
