# Task Core 实现手册

[Task 总览](../../README.md) · [Task API](../../task-api/api-v0/README.md)

`impl-core` 落实两个核心所有者：`TaskControlBlock` 持有单条执行流的栈、上下文、trap frame 和调度属性；`ProcessRegistry` 持有 PID/TID、线程组、父子关系和 wait 可见状态。调度器拥有 TCB registry，进程 registry 单独全局保存 PCB；跨两者的事务由上层 `wateros-task` 编排。

## 从修改目标定位代码

| 修改目标 | 起点 | 必须保持的约束 |
| --- | --- | --- |
| 增减成员、查询身份 | [process.rs](src/process.rs) | PCB 成员与 TaskId、TID 两个反查索引同时更新。 |
| 创建、失败回滚、exec | [creation.rs](src/process/creation.rs) | 未入队才能回滚。exec 清理时拒绝新成员加入。 |
| 发布退出、提前回收成员 | [exit.rs](src/process/exit.rs) | 只在第一次报告退出时累计线程用量。远端线程尚未退出时保留整个进程。 |
| 进程组、会话、托孤 | [relations.rs](src/process/relations.rs) | 父死亡通知跟随创建线程，托孤后改为跟随收养进程。 |
| 查询和消费子进程事件 | [wait.rs](src/process/wait.rs) | 退出时复查父子关系。停止与继续事件在锁内取走，用户写回失败按代次恢复。 |
| 验证上述路径 | [tests.rs](src/process/tests.rs) | 从 `os/` 执行 `python3 scripts/testing/host_tests.py --case process`。 |

## TCB 数据与生命周期

`TaskControlBlock` 的 `TaskInner` 分为 Idle、Kernel、User。Idle 也必须持有 `KernelResources`，否则初始上下文中的 SP/bootstrap 指针会在构造后悬空。User 持有独立内核栈、架构 trap frame 和 `UserTask` 映像描述。

关键不变量：

- `task_cx` 是内核上下文切换现场，`trap_frame` 是返回用户态现场，两者不能相互替代。
- fork 创建独立 TCB、内核栈、trap frame 和地址空间句柄，子返回值为 0；clone thread 创建独立执行上下文，但进程资源按 flags 共享。
- `ready_cpu_id` 仅在已发布 Ready 时存在；`running_cpu_id` 是 Running 状态 CPU 的唯一真相；`last_cpu_id` 可跨阻塞保留。
- affinity 是允许集合，实际目标还必须与 configured/online CPU 相交。
- `execve_from` 替换用户映像/trap/token，但当前执行流和调度身份继续存在。

## PCB 与索引

`address_space.rs` 管理共享页表的最后释放。`ProcessControlBlock` 保存 pid、parent、leader、地址空间引用、PGID/SID、线程表、rlimit、PDEATHSIG、subreaper、stop/continue wait 标志等。`ProcessRegistry` 同时维护：

```text
processes: PID -> PCB
pid_for_task: TaskId -> PID
task_for_thread: TID -> TaskId
```

创建 leader 与同组成员共用 `insert_task_indexes`。撤销 clone、exec 清理和提前回收已退出成员
都走 `remove_member`，直接使用 PCB 中的 TID 删除反查记录。整个 PCB 摘除时也逐一清理两张反查表。

停止和继续沿用只保留最近一次变化的语义。PCB 的 `state` 决定事件类型，`job_wait_pending`
表示是否可领取，`job_wait_generation` 在真实状态变化时递增。普通等待者在选择时清除待领标志，
取得不可复制的 `JobEvent`。失败时 `restore_job_event` 核对代次和状态，返回成功才需要在锁外
唤醒父进程。只读观察不携带代次，不能让已被别的线程消费的事件重新出现。

非 leader 线程退出后先登记到 `exited_member_task_ids`。提前回收时按调度器锁、进程表锁的顺序
获取两把锁，用调度器提供的只读谓词检查 TCB。尚未切完内核栈的成员仍留在队列里，下次继续检查。
整个进程退出后 PCB 作为 zombie
留给父进程 wait，只有 `detach_waited_child` 可消费。它在锁内合并子树 CPU 用量，并返回持有 PCB 的
`RetiredProcess`。`into_task_ids` 在锁外取出剩余 TCB 编号并释放 PCB。未发布的 fork 子进程
回滚时直接在锁外丢弃 `RetiredProcess`，不会给父进程记账。最后一个地址空间强引用释放时
才由 [AddressSpaceOwner](src/address_space.rs) 注销 MM 句柄。MM 在所有 CPU 和在途访问离开后清理 SHM 附件并拆除页表。

`exec_in_progress` 阻止 exec 清理线程组时注册新 member。进程 I/O 计数使用 PCB 内 `Arc<ProcessIoCounters>`，fork 新建、线程共享；每 CPU cache 只减少热路径 registry 查找，不能成为计数所有者。

## 创建与回滚链

```text
上层 create/fork/clone
  -> scheduler registry 创建未入队 TCB
  -> ProcessRegistry 创建 PCB 或加入线程
  -> 初始化 fd/cred/signal/futex 等外部侧表
  -> 成功：activate/start，发布到 ready queue
  -> 失败：撤销外部侧表 + abort PCB 记录 + discard_unstarted_task
```

未入队 TCB 是关键事务边界。新增侧表继承时必须放在发布之前，并提供反向清理；任务一旦可运行，失败回滚就会与用户态并发。

## 锁规则

全局 process registry 经 `MultiprocessorSafeCell` 访问，先用 RAII 保存并关闭本地中断，退出时恢复原状态。锁内只做 map/index/state 变更；地址空间销毁、可能阻塞的写回、IPI 和复杂外部 hook 放到锁外。不要在 `with_process_registry` 闭包内再次调用获取同一 registry 的门面函数。

## 增加 PCB 字段的检查表

1. 决定 init 默认值、fork 继承、clone 共享、exec 保留/清零、exit/drop 行为。
2. 如需用户查询，加入最小快照字段或专用 getter；不要把可变 PCB 引用泄露出去。
3. 更新 create、fork、snapshot 和测试构造中的所有初始化点。
4. 若字段引用外部资源，设计 `RetiredProcess` 锁外清理路径。
5. 测试 PID/TID 复用、并发退出/wait、leader 先退出、exec 多线程屏障和子收养。

