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

## 2. 启动机制与比赛策略分离

内核准备 ramfs 和归档，启动用户态 `/init`。磁盘是否存在、换根还是运行比赛队列，由
[早期脚本](../../user/initramfs/etc/init.sh)及其调用的脚本判断。这样更换题目或根目录布局无需重写内核分支。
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

## 5. 预留、复制、提交必须能回滚

会改变内核状态的读取可能在跨页用户拷贝时失败。锁内预留完整记录，锁外复制，按已交付的完整单位提交。
例如信号 pending 位和来源在同一处维护，`signalfd` 直接持有取出的记录，批量回滚按逆序放回，
同号普通信号保留最早来源。这样复制期间新信号的来源不会被旧读取误删。
[普通 wait](../tasks/kernel-design/03-lifecycle.md) 的消费点不同，写回失败不能让已经回收的子进程再出现。
新增接口应先明确其消费点，回归同时覆盖错误返回与下一次操作。

## 6. 平台差异止于真实硬件差异

两端共享 [MM 装载与缺页策略](../tasks/kernel-design/05-mm.md)，页表位、TLB 指令和 trap 寄存器留在 ISA 实现。
板级总线、设备枚举和 IRQ 由平台及驱动组装。QEMU 两端共用[设备发布规则](../tasks/kernel-design/07-drivers.md)，
保留不同的 transport。网络 syscall 的协议栈推进集中在 [socket_block.rs](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/socket_block.rs)。
验证 `mm compat net`。涉及真机时，构建通过只能证明配置和链接可用。
