# wateros-task

`wateros-task` 是 WaterOS 内核中连接“可执行任务”和“进程语义”的核心组件。它为每条执行流维护
TCB、内核栈、上下文、用户 trap 现场及调度属性，同时通过进程注册表维护 PID/TID、线程组、父子
关系、停止/退出状态和 zombie 等 wait 语义。任务创建采用先分配、登记和初始化侧表，最后发布到
就绪队列的两阶段流程；fork、clone、exec、exit 与 reap 则分别协调 MM、VFS、IPC、signal 和 cred
的资源生命周期。多级调度器在每个 CPU 上管理实时、公平和 idle 队列，结合 affinity、在线状态、
时间片、vruntime、等待队列和定向 IPI 完成阻塞、唤醒、迁移与上下文切换。本文以当前源码为准，
说明这些状态、锁和跨组件边界，不将尚未实现的 Linux 进程语义描述为已支持能力。

## 定位和边界

`wateros-task` 是任务生命周期、进程/线程关系和 CPU 调度的聚合层。它把
`task-api/api-v0` 的稳定类型、`task-impl/impl-core` 的 TCB/PCB 实现和
`task-scheduler` 的多类调度器接到 syscall、trap、MM、VFS、IPC 与 cred 的调用点。
任务系统拥有 TaskId 到 TCB、PID/TID 到 PCB/线程记录、每 CPU 运行队列及等待队列；
地址空间内容与 ELF 映像由 MM/装载器拥有，文件描述符、cwd、mount namespace、信号、
凭证和 futex 侧表由对应组件拥有，任务层只在 fork/clone/exec/exit 钩子处协调它们。

顶层 `Cargo.toml` 将 API、核心实现、调度器 API 和 `impl-multi-class` 组成一个 workspace；
`wateros-task` facade 通过 `default-features = false` 选择平台 arch 与实现。任务 API 对
RISC-V 和 LoongArch 只暴露架构无关的 `TaskTrapSnapshot`、`AddressSpaceHandle` 等语义，
真正的上下文布局和 `__switch`/用户态恢复由 `wateros-platform-arch` 提供。

## 代码地图

| 语义 | 代码位置 | 说明 |
| --- | --- | --- |
| 聚合入口与生命周期 | `src/lib.rs`, `src/spawn.rs`, `src/lifecycle.rs`, `src/process.rs` | 初始化两个全局状态，编排创建、fork/clone/exec、等待、退出和回收。 |
| 任务公共契约 | `task-api/api-v0/src/{task,process,snapshot,wait}.rs` | `TaskState`、进程状态、快照、等待目标和结果等跨实现类型。 |
| TCB 与进程表 | [Task Core 实现手册](task-impl/impl-core/README.md) | `tcb.rs` 保存任务现场，`process.rs` 管理 PCB 和反向索引，`process/` 下按创建、退出、亲缘关系和 wait 分工。 |
| 调度器入口 | [多类调度器实现手册](task-scheduler/scheduler-impl/impl-multi-class/README.md) | `lib.rs` 管理锁、CPU 镜像和通知。切换、等待、TCB 生命周期和控制操作各有独立入口。 |
| 多类策略与队列 | `task-scheduler/scheduler-impl/impl-multi-class/src/scheduler/{cpu,policy,runqueue,tasks,wait}.rs` | CPUState、FIFO/RR/CFS/Batch/Idle 队列、状态迁移和等待唤醒。 |
| 运行时/上下文边界 | `src/runtime.rs`, `src/trap.rs` | 首次切入内核/idle/用户任务，保存和恢复 trap frame，调用 arch 恢复例程。 |

## 核心状态与数据结构

| 结构/所有者 | 关键字段与存储 | 生命周期、并发与不变量 |
| --- | --- | --- |
| `TaskControlBlock`（`impl-core/tcb.rs`） | `id/parent_id`；`TaskState`；policy、priority、nice、`vruntime`、统计；`task_cx`；`TaskInner::{Idle,Kernel,User}` 中的内核栈、用户栈、用户映像、地址空间 token 和 trap frame；`ready_cpu_id/running_cpu_id/last_cpu_id/affinity`。 | 由 scheduler registry 持有；新建为 `Ready` 但 `ready_cpu_id=None`，资源初始化完成后才发布。一个任务至多在一个 ready queue，`Running` 时不在 ready queue；`Exited` 不得再次入队。fork 建立独立 TCB/栈/现场，clone 建立独立执行流但可共享进程地址空间，exec 替换当前用户资源。 |
| `ProcessControlBlock` / `ProcessTask`（`impl-core/process.rs`） | PID、父 PID、leader、`state`、地址空间引用、PGID/SID、rlimit、`exec_in_progress`；线程表记录 TID、`ProcessTaskState`、TLS、`clear_child_tid`、comm。 | `ProcessRegistry` 的 `BTreeMap<ProcessId, ...>` 加 `pid_for_task`、`task_for_thread` 三张索引表；访问经关中断后的 `MultiprocessorSafeCell`。leader/member 分别记录；所有线程退出后 PCB 变为 `Exited` 并保留为 zombie，父 wait/reap 后才删除索引，地址空间在锁外释放。 |
| `MultiClassScheduler` / `CPUState` | 每 CPU current/idle、online、affinity 可选任务、五类 ready queue、timer/context-switch 统计、`need_resched`；全局 `TaskRegistry`、`WaitQueues`、timekeeper CPU 和迁移/IPI 状态。 | 调度器由 `SCHEDULER_READY: AtomicBool` Release 发布、Acquire 检查；主体由 `MultiprocessorSafeCell` 保护，通常在关中断临界区访问。`CURRENT_TASK_IDS`、`CURRENT_ASPACE_PTRS`、`CURRENT_TICK` 用 Release 写/Relaxed 或 Acquire 读供条件回调和诊断读取，不能替代主体锁。 |
| ready 队列 | FIFO/RR 按 priority 1..99 分桶；Other/Batch 按 `BTreeMap<VRunTime, VecDeque<TaskId>>`；Idle fair queue；每 CPU 另有物理 idle task。 | `pick_next_runnable` 先实时类，再 Other/Batch 最小 vruntime，最后 Idle/物理 idle。FIFO 不因普通时间片轮转；RR 到期重调度；fair 类 tick 按 nice 增加 vruntime。任务迁移须符合 affinity 且目标 CPU online。 |
| `WaitQueues` 与等待目标 | `TaskWaitTarget::{WaitQueue,TaskExit,ChildExit,Manual}`，可选 `wake_tick`，`TaskWaitResult::{Woken,TimedOut,Interrupted}`。 | `schedule_wait` 在同一调度临界区复查 `wait_target_ready`、摘除当前任务、入阻塞/超时队列再切换，避免检查与入队之间丢唤醒。timekeeper CPU 推进全局 tick 和超时，其它 CPU 只推进本地统计/时间片；唤醒后重新选择合法 CPU。 |

## 关键链路

### 用户任务创建、ELF 交接与首次返回用户态

```mermaid
sequenceDiagram
    participant Boot as 启动/用户装载器
    participant T as wateros-task::spawn
    participant S as scheduler::TaskRegistry
    participant R as impl-core::ProcessRegistry
    participant A as arch runtime
    Boot->>T: create_user_task(UserTask)
    T->>S: create_user_task_spec
    S-->>T: TaskId (Ready, 未入队)
    T->>R: create_process_for_task
    T->>Boot: 初始化 cred/fd/cwd/signal 等侧表
    Boot->>T: start_user_task(TaskId)
    T->>S: enqueue_ready_task
    S->>S: 选择 affinity/online CPU，必要时 need_resched + 定向 IPI
    S->>A: __switch -> __wateros_task_runtime_enter_current_user_task
    A->>S: restore_current_trap_frame
    S->>A: __wateros_arch_restore_user_task(frame, kernel_stack_top)
```

`TaskControlBlock::new_user_task` 分配独立内核栈并准备用户入口上下文；`spawn.rs` 先完成
TCB 和 PCB 登记，调用方随后建立其它侧表，最后才调用 `start_user_task` 发布。首次进入
`runtime.rs` 时先提交上一任务的退出或延迟激活，再从 TCB 恢复 trap frame 和地址空间 token；返回用户态
的寄存器布局由 arch 实现决定，任务层不直接解释 RISC-V/LoongArch 寄存器。

### fork、clone 与 exec

```mermaid
flowchart TD
    C[syscall/调用者] --> F{fork 还是 clone}
    F -->|fork| FT[TaskControlBlock::fork_from<br/>复制 trap frame/调度属性，子返回值=0]
    FT --> FA[新地址空间句柄与独立栈]
    F -->|CLONE_THREAD| CT[create_clone_thread<br/>独立 TCB/栈/上下文]
    CT --> CS[ProcessRegistry::add_task_to_process<br/>登记 TID/TLS/clear_child_tid]
    FA --> PR[ProcessRegistry::create_process_like_fork_with_parent]
    CS --> X[调用者继承 signal/cred/VFS 等侧表]
    PR --> X
    X -->|成功| Q[start_fork_child/start_clone_thread -> ready queue]
    X -->|失败| RB[discard_unstarted_task + abort registry]
    E[execve_current] --> EB[begin_process_exec 阻止并发 clone]
    EB --> ER[结束同组其它线程并替换当前 TCB 的入口、栈、trap、地址空间]
    ER --> EQ[保留当前调度实体，重新发布/返回用户态]
```

PCB 以 `Arc<AddressSpaceOwner>` 持有映像。普通 fork 新建页表，`CLONE_VM` 和 vfork 共享原对象。
exec 替换当前进程的引用，最后一个引用在注册表锁外释放。`AddressSpaceRef` 只提供快照。
每个子任务有自己的 trap frame，子 syscall 返回 0。clone 线程共享进程级语义
（包括地址空间边界），但有自己的内核栈、上下文和可选 TLS。两者都采用“创建但不入队”
的回滚点：侧表继承失败时 `discard_unstarted_task` 和对应 registry abort 不会留下可运行
半初始化任务。`execve_current` 通过 `exec_in_progress` 形成线程组屏障，替换当前用户映像
并清理其它线程；实现不把 exec 的 ELF 装载本身移入任务组件。

### 阻塞、唤醒、退出、wait/reap

```mermaid
sequenceDiagram
    participant K as 当前任务
    participant S as 调度器
    participant W as WaitQueues/timekeeper
    participant P as ProcessRegistry
    K->>S: wait_current_while 或带超时的变体
    S->>S: 锁内复查条件与等待目标
    S->>W: 加入 Blocking/Sleeping 与超时索引
    S-->>K: __switch 到下一个 runnable/idle
    W->>S: wake_one/all 或 timeout tick
    S->>S: Blocking/Sleeping -> Ready，按 affinity 重新入队
    K->>P: mark_task_exited 记录退出和 CPU 用量
    K->>S: exit_current 记录旧任务，切换到新栈
    S->>S: finish_switch 标记 TCB 退出并唤醒等待者
    participant F as 父进程 wait
    F->>P: 查询退出事件，WNOWAIT 到此返回
    F->>S: 确认所属 TCB 均已退出
    F->>P: detach_waited_child 复查亲缘关系、摘除 PCB 与索引、记账
    P-->>F: 锁外释放 PCB，返回需要回收的 TaskId
    F->>S: 按 TaskId 回收 TCB
    S-->>F: 返回 ExitedTask，交给 syscall 层清理外部资源
```

`ScheduleReason::Block/Sleep/Exit` 决定当前任务进入阻塞、睡眠或退出容器；`schedule` 在
状态转换后才 pick next，避免退出任务仍被选中。`wake_task`、wait queue wake-one/all 和
timekeeper 超时只把可唤醒任务重新放入 ready queue；`TaskWaitResult::Interrupted` 表示
信号或异步事件打断，具体信号投递由 IPC/signal 组件完成。进程层先把非 leader 线程放入
`exited_member_task_ids`，允许提前回收这些成员。全组退出后保留 zombie，
由 [`reap_waited_child(parent, pid)`](src/process.rs) 消费退出事件。
用户进程的正式回收必须提供父进程 PID。未发布子任务的回滚和 exec 清理旧成员走
[`lifecycle.rs`](src/lifecycle.rs)，不会消费子进程退出事件。

退出有两个可见时点。进程表先公布退出状态并唤醒 `ChildExit` 等待者，最后一个线程可能
仍在执行退出清理。此时 `WNOWAIT` 可以读快照。[wait4 和 waitid](../wateros-syscall/syscall-impl/impl-kernel/src/sys/task/wait.rs)
普通消费遇到 `ChildReapError::Pending(task_id)` 时按 PID 游标继续检查其它匹配子进程，
再查请求的停止和继续事件。没有可报告的事件时，`WNOHANG` 返回零，
`waitid` 同时清空用户态 siginfo，写入失败返回 `EFAULT`。阻塞调用等待指定的 `TaskExit`。
直接 yield 可能反复选中优先级更高的 FIFO 父任务，导致子线程始终没有机会完成退出。

源 CPU 切换到新栈后，调度器在同一临界区发布 TCB 退出并唤醒所有 `TaskExit` 等待者。
这时才允许回收保存旧上下文及内核栈的 TCB。唤醒后重新选择子进程。
如果其它线程已消费事件，`Gone` 要求重新匹配原来的 PID 或进程组条件，无符合条件的子进程
才返回 `ECHILD`。等待被信号打断且目标仍未退出时返回 `EINTR`，若目标已经退出则优先处理结果。
只有成功摘除 PCB 的线程能完成记账和外部清理，之后才写用户态结果。

### 停止和继续事件的消费

停止和继续使用同一条[进程表选择路径](task-impl/impl-core/src/process/wait.rs)。
普通 `wait4` 和 `waitid` 在进程表锁内取走事件，同一次状态变化只有一个消费者。
`WNOWAIT` 和登记等待前的条件复查只读当前可领取的事件。多个子进程同时有通知时先查停止，
再查继续，同类按 PID 递增匹配。

调用者通过 [ChildJobEvent::report](src/process.rs) 在锁外一次写完状态及可选的资源用量。
任一写入失败都返回 `EFAULT`。只有本次取走的通知仍是最近一次状态变化，才会恢复通知并
唤醒父进程的等待者。成功路径不再改写 PCB，因而旧调用不会清除复制期间新到达的同类事件。
[生命周期回归](../../scripts/testing/kernel_design/lifecycle.c) 使用两轮 `SIGSTOP` 和 `SIGCONT`
检查并发消费、只读观察和两个输出地址分别失败后的重试。

## 机制与正确性

- **两套状态机。** scheduler 的 `Ready -> Running -> Blocking/Sleeping -> Ready` 或
  `Exited` 描述是否可被 CPU 执行；registry 的 `Running -> Stopped/Exiting -> Exited`
  描述进程组和 wait 可见性。`ProcessTaskState::Runnable/Exited` 是进程视角，不能替代
  TCB 的阻塞原因。
- **锁与中断。** `impl-core::with_process_registry` 和 scheduler 的 `with_scheduler` 都
  先保存并关闭全局中断，再取得 `MultiprocessorSafeCell` 独占访问；锁内只做状态/队列变更，
  IPI、上下文切换、地址空间释放以及侧表回调在锁外完成。跨 registry/scheduler 的创建与
  回滚使用“未发布对象”降低锁交叉和半初始化风险。
- **上下文边界。** `__switch` 只交换 arch `TaskContext`；用户 trap frame 由 TCB 保存，
  `runtime.rs` 将其交给 `__wateros_arch_restore_user_task`。内核任务/idle 通过同一运行时入口，
  idle 开中断后在每次 `wait_for_interrupt` 前执行已注册的有界维护工作。
- **SMP 与迁移。** 每 CPU 维护 current/idle 和本地队列；新任务选择 online 且满足 affinity
  的较空 CPU，唤醒优先 `last_cpu_id`。远端入队只设置目标 CPU 的 `need_resched` 并发送定向
  IPI；IPI 触发重调度检查，不推进全局时间。timekeeper CPU 独占 wait timeout 的推进。
- **子进程 CPU 记账。** 调度器提供线程运行 tick。[进程控制块](task-impl/impl-core/src/process.rs)
  记录首次退出的线程用量和已回收的子树用量。线程共享该状态，fork 清零，exec 保留。
  `WNOWAIT` 只能观察退出快照。普通 wait 在进程表锁内再次核对父子关系、摘除僵尸并向父进程
  累加一次。提前清理线程不会丢失用量。释放资源及写用户结果均在锁外。
- **失败和清理。** registry 操作返回 `ProcessResult`/`Option` 区分不存在、参数错误和正常
  缺省；fork/clone 在发布前失败可撤销。退出时写入退出码、统计和可选 `clear_child_tid`，
  父等待者由任务层唤醒，但用户地址写回、信号、凭证、文件和地址空间具体清理由相应组件
  的生命周期 hook 负责。

## 初始化、配置与可观测性

`wateros_task::init` 先调用 `scheduler::init` 建立 `TaskRegistry`、CPUState 和每 CPU idle
任务，再调用 `init_process_registry`。BSP 先通过 `SCHEDULER_READY` 发布调度器，
再通过 `BootOnceCell` 发布进程表，之后其它 CPU 才能查询。`run_first_task` 进入第一批 runnable 任务。容量和 CPU 数来自
`wateros-base/base-config` 的 `MAX_CPUS` 等编译期配置，逻辑 tick 是 `u64`；真实 CPU online
状态和 affinity 是运行时状态。平台差异隐藏在 `wateros-platform-arch` 的上下文/陷阱实现和
地址空间 token 中，任务 API 不假定某一 ISA。

调度器公开 `task_snapshot`、`cpu_snapshot`、`online_cpu_mask`、`current_task_snapshot`，
可供 dashboard/GDB 与 `stall-debug` 观察当前任务、队列长度、tick、context switch、
`need_resched`、policy/vruntime 和等待目标。启用 `self_test` 时，`wateros-task::self_test`
确认 boot CPU 在线，验证零超时和条件为假的等待均不切走当前任务（`src/lib.rs`）。

## 限制与后续边界

- 这是内核内部任务/进程实现，不是完整 Linux process ABI；API 注释明确为 generic64 兼容的
  语义子集，未实现的 clone、signal、ptrace、资源限制和 exec 细节不能由本 README 推断为已支持。
- `ProcessRegistry` 当前是单一全局 registry，虽以多处理器安全 cell 保护，进程语义并未按 NUMA
  或每 CPU 分片；调度器的 ready queue 则是每 CPU 的。
- timekeeper 设计要求一个 CPU 推进全局 wait tick；代码没有显示的多 timekeeper 共识机制。
- 调度器和任务层没有拥有 MM/VFS/IPC/cred 的资源本体；若调用方未在 `start_fork_child` 或
  `start_clone_thread` 前完成侧表继承，任务层只能通过未发布回滚避免任务运行，不能修复外部
  侧表不一致。
- 任务 API 的 `TaskTrapSnapshot` 只保留架构无关语义字段；完整寄存器现场、页表刷新和 TLB
  细节仍属于架构/MM 实现，不能通过任务快照进行调试或迁移。

## 验证入口

从 `os/` 运行以下检查。宿主测试覆盖进程表，真实的调度切换和等待由双架构 QEMU 回归验证。

```sh
python3 scripts/testing/host_tests.py --case process
python3 scripts/testing/kernel_design_smoke.py --arch rv --smp 2 --case lifecycle
python3 scripts/testing/kernel_design_smoke.py --arch la --smp 2 --case lifecycle
```

迁移用例从当前 affinity 中选取两个可用 CPU。只有一个可用 CPU 时会提示跳过迁移，
其它生命周期检查继续执行。时序与断言见[调度器手册](task-scheduler/scheduler-impl/impl-multi-class/README.md)。
