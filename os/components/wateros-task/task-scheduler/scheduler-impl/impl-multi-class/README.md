# Multi-class Scheduler 实现手册

[调度器总览](../../readme.md) · [Scheduler API](../../scheduler-api/api-v0/README.md) · [Task Core](../../../task-impl/impl-core/README.md)

本实现以一把全局 `MultiprocessorSafeCell<MultiClassScheduler>` 锁保护 TaskRegistry、WaitQueues 和全部 CPUState。runqueue 按 CPU 分开，但状态迁移仍在同一锁内完成；IPI 发送和真实 `__switch` 在锁外进行。

## 源码地图

| 文件 | 职责 |
| --- | --- |
| [lib.rs](src/lib.rs) | 初始化、锁、当前任务原子镜像、就绪队列更新和锁外 IPI。 |
| [dispatch.rs](src/dispatch.rs) | 调度入口、上下文切换、切换后提交退出或延迟激活。 |
| [lifecycle.rs](src/lifecycle.rs) | TCB 创建、发布、回滚、exec 和按指定编号回收。 |
| [wait.rs](src/wait.rs) | 条件等待、超时、唤醒和 requeue 的公共入口。 |
| [control.rs](src/control.rs) | CPU、任务和 trap 现场查询，策略与亲和性变更。 |
| `src/scheduler.rs` | `MultiClassScheduler`、首次/普通切换和目标上下文校验。 |
| `scheduler/runqueue.rs` | 选核、入队/出队、pick 和可选任务迁移。 |
| `scheduler/policy.rs` | policy/priority/nice/ioprio/affinity 修改与抢占。 |
| `scheduler/tasks.rs` | 创建、fork/clone、exec、kill、reap。 |
| `scheduler/wait.rs` | wait queue、timeout、wake/requeue。 |
| `scheduler/cpu.rs`、`query.rs` | online/timekeeper/负载/诊断。 |

从进程表或调用者拿到的任务编号可能已经失效。读取快照、查询优先级或修改策略时，
用 [MultiClassScheduler::task_snapshot](src/scheduler/query.rs) 在调度锁内确认任务仍存在。
目标消失时，公开快照接口返回 `None`，策略接口返回 `SchedError::NoSuchTask`。
直接调用注册表的 `task_snapshot` 仅适用于持锁且已知 TCB 存在的内部路径。

## 调度顺序与切换边界

选择顺序为 FIFO/RR 实时类优先，然后 OTHER/BATCH 公平类，再用户 SCHED_IDLE，最后物理 idle TCB。物理 idle 是带真实内核栈的任务，并非 `None`。

```text
timer/yield/block/exit/reschedule
  -> 保存中断状态并关中断
  -> with_scheduler：同步 current cache，迁移旧状态，pick next
  -> set_current_task：MM aspace leave(old)/enter(new)
  -> 构造 SwitchPair，校验 next RA/SP
  -> 取出 pending_reschedule_cpus
  -> 释放 scheduler 锁
  -> 向远端发送 IPI
  -> __switch(current, next)
  -> 新栈中 finish_switch 提交退出或延迟激活
```

绝不能在上下文尚未保存时把运行中任务放入其它 CPU 队列，否则两个 CPU 可同时使用同一内核栈。`CURRENT_TASK_IDS`、`CURRENT_ASPACE_PTRS`、`CURRENT_TICK` 是供锁内 condition/诊断避免递归加锁的原子镜像，不允许用它们直接修改 scheduler 状态。

普通切换和等待切换在锁内通过 `begin_switch` 记录正在离开本核的任务。旧栈仍可能使用
TCB 内的 `task_cx`。远端此时不能强制终止旧任务，唤醒或改派只记录等待结果和延迟入队请求。
新栈上的 `finish_switch` 取走对应 CPU 的记录，再按最新 affinity 发布任务。退出任务则由
`complete_exit` 先取出等待者，再清理队列、标记 Exited，最后激活等待者。强制结束离线任务
也走此入口，避免丢失已经等待 `TaskExit` 的线程。首次切入用户、内核或 idle 任务时，
[runtime](../../../src/runtime.rs) 负责执行相同的收尾。

`set_current_task` 与 `execve_current` 在地址空间变化时先暂存本 CPU 的旧句柄，并在调度锁内通知 MM enter 新句柄。
切栈后的 `publish_deferred` 或 exec 更新后，由当前 CPU 在调度锁外、恢复中断前调用
`finish_aspace_leave`。该路径可能切回内核页表、拆除最后一份用户映射并重新访问调度器。
新切换路径须维持每 CPU 一次登记、一次交还，参见[句柄生命周期](../../../../wateros-mm/mm-impl/common/README.md#地址空间句柄的生命周期)。

### 为什么切换后要重读 CPU 编号

任务在 CPU A 上阻塞，唤醒后可能在 CPU B 上恢复。它从 `__switch` 返回时，栈里保存的
`cpu_id` 仍然是 A。此刻需要处理的是 B 刚刚切出的任务。RISC-V 切换恢复 ra、sp 和
s0–s11，内核 tp 留在当前 hart。LoongArch 恢复 r1、r3 和 r22–r31，CSR.CPUID 仍指向当前核心。
因此首次进入和切换恢复都进入 `publish_deferred`，在恢复本地中断前重读当前 CPU，取走
对应的 `deferred_ready`。用旧编号可能留下一个未清空的迁移槽，或过早发布另一核的任务。

[生命周期回归](../../../../../scripts/testing/kernel_design/lifecycle.c) 将子进程安排在 A 上阻塞，
让父进程在 B 上唤醒子进程并立即请求迁回 A。子进程从 B 上的切换点恢复，检查实际 CPU 后也
请求迁往 A。第二次迁移要求第一次迁移已经完成发布。运行命令见[任务总览](../../../README.md#验证入口)。

## 锁、中断和 IPI

公开入口用 RAII 保存并关闭本 CPU 中断后加 scheduler 锁，退出恢复原状态。锁内累计 `pending_reschedule_cpus`，锁外发送定向 IPI，避免 IPI handler 反向等待同一锁。远端 IPI 只设置/消费重调度请求，不推进全局 tick。

创建、普通唤醒和亲和性设置经过 `with_ready_queues`，在同一临界区更新队列并取出通知目标。
切栈路径需要更长的中断保护。调度决策已经覆盖本地请求时，`take_remote_reschedules`
只留下远端通知，避免在旧栈保存前递归切换。timer 路径仍单独复查本地请求，以处理延迟 IPI。

带条件与带超时的等待共用 `wait_if`。零超时直接返回 `TimedOut`，不会执行条件闭包。
条件为假返回 `Woken`。条件成立才在同一锁内登记 waiter。条件闭包不得递归获取调度器锁。

普通 wake 入口可能在锁外同步执行本核重调度。设备 IRQ 和通知回调使用
`wake_one_in_wait_queue_deferred`：唤醒单个等待者后，把本核也纳入 Reschedule IPI，
不在通知调用栈上执行 `__switch`。调用者若持有其它自旋锁，仍须关闭本地中断直到释放锁。
IPI 发送失败时保留 `need_resched`，由 timer 重查。此入口避免 wake-all 的临时任务列表，
但 runqueue 入队仍可能分配；它不是无分配 API，依赖现有中断安全堆分配器。

目标上下文的返回地址若落入 kernel heap，`validate_switch_target` 会 panic，因为这通常表示 TCB/栈已释放或上下文被覆盖。遇到该错误应追查任务发布/回收时序和内核栈所有权，不要扩大允许地址范围。

## 多核 timeout 时间基准

只有 timekeeper CPU 推进全局 sleep/wait timeout。各 CPU 的 timer handler 都要取得 scheduler 锁，
所以 8/12 核同时中断时，timekeeper 实际取得锁的间隔可能大于配置的 10ms。实现保存上次折算过的
单调时钟基准，每次由 `elapsed / period` 补推进一个或多个全局 tick，并保留不足一个周期的余量。
这保证 futex、poll、sleep 等 deadline 跟随实际经过时间，而不是跟随“成功取得锁的 timer 次数”；
每 CPU 时间片和 vruntime 仍只按本 CPU 的真实 timer 事件推进，不因全局补 tick 被重复计费。

## 修改状态迁移的检查表

1. 在一个 scheduler 临界区内摘除旧容器、更新 TCB、设置 CPU cache、加入新容器。
2. 确认 current/ready/running CPU 三个字段同步，异常路径不会重复入队。
3. 需要远端抢占时只记录目标，锁外发 IPI。
4. 若切换地址空间，经过统一 `set_current_task`。
5. 若回收 TCB，先从全部 run/wait/timeout 索引移除，并确保不再 current/deferred。
6. 压力验证 SMP=1 与 SMP=8、频繁 fork/exit、wait timeout、affinity 改动和远端 wake。

运行期应联合观察 CPU snapshot 的 runnable 分项、current、need_resched、timer/context-switch 计数，以及 debug 的 scheduler lock wait。长期 ready 但从不运行通常检查 affinity/online/queue ownership；上下文损坏则检查 premature reap/deferred publish；超时速度异常则检查 timekeeper 唯一性。
