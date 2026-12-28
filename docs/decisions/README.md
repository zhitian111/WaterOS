# 仍在生效的内核设计决策

[AI 源码索引](../agents/README.md) · [资源生命周期](../offline-development/data-structure-lifetimes.md) · [实现记录](../tasks/kernel-design/README.md)

下列决策说明维护时需要保留的约束。修改决策时写清要解决的具体问题、由谁持有状态、失败怎么处理和哪条回归能识别变化。
原始实验和当时的验证结果保留在任务记录中。

## 1. 契约与实现分别选择

板卡、文件系统后端和调度器可能独立变化。`api-v0` 保存调用双方都需要的类型和最小契约，
`impl-*` 保存状态，聚合 crate 负责选型。依赖跨层时先找已有的 trait、回调或持有者接口。
多个独立 workspace 的代价是单次 `cargo test` 覆盖不到整棵树，所以[宿主测试](../workflows/host-tests.md)
按包名运行，裸机构建另查默认配置、显式平台和可选 feature。
若改公开结构体，列出旧调用者如何迁移。例子见[信号来源变更](../../os/components/wateros-ipc/ipc-signal/signal-api/api-v0/README.md)。

### 组件依赖检查

[检查脚本](../../os/scripts/maintenance/check_dependencies.py)读取各组件清单里的本地 `path`，
包括目标平台、可选、构建、开发依赖与 workspace 表。它按实际路径识别对象，别名不会改变归属。
它检查一级组件的直接依赖方向，禁止跨组件绑定具体 `impl-*`，下层只能引用 syscall 契约。
这些规则不分析 Rust 调用关系、第三方库或运行时回调。两个组件分别依赖对方的窄契约时，
是否构成包循环仍由 Cargo 检查。

`api-v0` 可以复用其他契约、基础类型、容量常量和日志。调度器契约中的
[TaskRegistry](../../os/components/wateros-task/task-scheduler/scheduler-api/api-v0/src/registry.rs)
仍持有具体 TCB 并使用架构能力，所以仅该包允许这两条额外路径。
新增跨组件依赖前先确认谁负责维护状态。确需改变方向时同步本页和脚本中的 `ALLOWED`，
在 `os/` 用 `python3 -B scripts/maintenance/check_dependencies.py` 验证，再到仓库根目录运行 `./wos test host`。

## 2. 启动机制与比赛策略分离

内核准备 ramfs 和归档，启动用户态 `/init`。磁盘是否存在、换根还是运行比赛队列，由
[早期脚本](../../user/initramfs/etc/init.sh)及其调用的脚本判断。这样更换题目或根目录布局无需重写内核分支。
自建系统盘提供 [wateros-console](../../user/rootfs/base/etc/init.d/wateros-console)，让 `shell`、`run`
和 `auto` 都能换根并保留盘内 init 为 PID 1。诊断模式和内存根共用[分发脚本](../../user/initramfs/lib/wateros/dispatch.sh)，
避免在 chroot 下重复解释路径或找不到设备。没有该入口的旧系统盘仍用 chroot 处理诊断模式。
代价是默认构建需要 Linux 交叉工具链生成静态 BusyBox，离线可传预制归档。
修改后验证[无盘、外部归档、换根与队列顺序](../workflows/initramfs.md)。不能根据 `pre/final` 猜磁盘内容。

## 3. 文件编号不代表对象身份

FD 表只保存槽位与描述符属性。偏移、状态标志和端点属于打开文件描述（OFD）。
在可能睡眠的读写前取得租约，完成后向同一对象发送通知。并发关闭可以立即复用编号，
旧操作依旧指向原对象。epoll 用弱引用观察，不能保活已经关闭的端点。
文件锁按 inode 查表，最后一份外部引用消失且没有锁记录才能回收。
挂载更新在锁外构造候选快照，发布时核对原快照，冲突返回 Busy，禁止部分发布。
详见 [VFS](../../os/components/wateros-vfs/README.md)。验证 `fd ipc`、`self_test` 和换根。

## 4. 资源跟随实际共享单位

[PendingChild](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/resources.rs)
在子任务发布前负责失败回滚。SHM 的有效期由地址空间决定，SEM_UNDO 由共享组决定。
fork、线程 clone、exec、退出、回收各自处理哪些资源，查[生命周期表](../offline-development/data-structure-lifetimes.md)。
等待者可能比退出者优先级高，进程退出通知后还要等线程完成最后的切换。以循环让出 CPU 代替等待事件可能让退出者永远无法运行。
调度器在释放调度锁前记录正在切出的任务。汇编保存旧任务的栈指针后，由新栈处理待激活任务或发布退出，
此前其它 CPU 不可重用或回收旧上下文。首次进入任务和恢复旧任务都要走这个收尾步骤。
验证 `lifecycle` 的双核和八核配置，单核不会执行迁移分支。
地址空间按非复用编号查表。最后一个进程引用注销编号，活动 CPU 和在途操作决定何时可以拆表。
需要刷新翻译的写者将借用保持到 TLB 事务结束，普通读者不会代替其他线程执行最后写回。

## 5. 预留、复制、提交必须能回滚

会改变内核状态的读取可能在跨页用户拷贝时失败。锁内预留完整记录，锁外复制，按已交付的完整单位提交。
例如信号 pending 位和来源在同一处维护，`signalfd` 直接持有取出的记录，批量回滚按逆序放回，
同号普通信号保留最早来源。这样复制期间新信号的来源不会被旧读取误删。
[普通 wait](../tasks/kernel-design/03-lifecycle.md) 的消费点不同，写回失败不能让已经回收的子进程再出现。
停止与继续通知按代次恢复，`MAP_FIXED` 在提交前准备新页和装载数据，失败保留旧映射。
新增接口应先明确其消费点，回归同时覆盖错误返回与下一次操作。

## 6. 平台差异止于真实硬件差异

两端共享 [MM 装载与缺页策略](../tasks/kernel-design/05-mm.md)，页表位、TLB 指令和 trap 寄存器留在 ISA 实现。
板级总线、设备枚举和 IRQ 由平台及驱动组装。QEMU 两端共用[设备发布规则](../tasks/kernel-design/07-drivers.md)，
保留不同的 transport。网络 syscall 的协议栈推进集中在 [socket_block.rs](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/socket_block.rs)。
验证 `mm compat net`。涉及真机时，构建通过只能证明配置和链接可用。

## 7. 多对象等待先观察，再检查

[ChangeEvent](../../os/components/wateros-ipc/ipc-waitqueue/readme.md)把先检查后睡眠的竞态
收敛到一次调度锁内的序号复查。状态和事件掩码归各对象，序号只说明值得重试。
对象锁外通知。多路复用复查所有监视项，按原截止时间决定是否继续挂起。
代价是共享事件源会唤醒无关观察者。旧后端未承诺可靠通知时，`poll_rescan_ticks` 保留有限复查，
避免因一个未接入的设备而无限睡眠。回归用 `ipc net lifecycle`。

## 8. 开发构建与比赛交付共用内核参数

[wos](../tools/wos.md) 的菜单和命令行使用同一份[构建计划](../../os/scripts/wos_build/plan.py)。
[平台清单](../../configs/platforms/)关联裸机目标和用户 ABI，Cargo 管内核依赖，用户包工具管编译依赖与安装顺序。
开发产物分配置放在 `out/`。比赛入口保留根 `make all` 和固定文件名，不读取开发者的 `configs/local.toml`。
两条路径通过 [kernel.py](../../os/scripts/wos_build/kernel.py) 生成 Cargo 参数。
修改平台或特性时，先运行[宿主测试](../workflows/host-tests.md)检查参数一致性，
再按[交付 CI](../../.github/workflows/kernel.yml) 核对两份 ELF。只看计划无法验证工具链和最终产物。
