# 内核维护清单

[设计决策](../../decisions/README.md) · [源码与验证入口](../../agents/README.md) · [回归用例](../../workflows/kernel-design.md)

## 本轮收敛的技术债

| 原先的维护障碍 | 当前责任位置 | 如何发现回退 |
| --- | --- | --- |
| Rust 版本随机器变化，老安装器在调用目录清理 Cargo 文件 | [版本清单](../../../os/rust-toolchain.toml)与[环境检查](../../../os/scripts/setup/environment.py) | 从空缓存预取，再离线执行 `test-host` |
| 原 crate 无法直接在宿主编译，组件依赖版本各自解析 | [临时宿主测试工程](../../workflows/host-tests.md) | CI 只读已跟踪源码，检查宿主测试及 feature 树 |
| 进程索引维护重复、调度恢复点沿用旧 CPU、高优先级父进程抢占退出者 | [任务组件](../../../os/components/wateros-task/README.md)和 [wait](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/wait.rs) | `process`、`lifecycle`，双核及八核 |
| VFS 自检在根尚未挂载时跳过、锁表提前回收、挂载局部发布 | [VFS](../../../os/components/wateros-vfs/README.md) | 带 `self_test` 启动，另跑磁盘换根 |
| 已打开文件按编号多次查询、网络轮询散落多份 | [文件 I/O](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/fs/README.md)和 [网络](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/net/README.md) | `fd net ipc` |
| 信号来源与 pending 分表，读取时发生二次查找 | [IPC 信号状态](../../../os/components/wateros-ipc/ipc-signal/readme.md) | 宿主及 QEMU `ipc`，包括用户拷贝失败后重读 |
| MMC 注册测试并发修改同一张全局设备表，结束后留有测试设备 | [MMC 测试](../../../os/components/wateros-driver/driver-impl/impl-jh7110-visionfive2/src/mmc.rs) | 宿主 `vf2` 组，注册前后设备数必须回到基线 |
| ext4 测试只构造未挂载的后端 | [another-ext4](../../../os/components/wateros-fs/fs-impl/impl-another-ext4/README.md) | 宿主临时卷真实打开、删除、关闭与重挂载 |

## 需要独立证据的后续工作

按资源泄漏、错误恢复、行为变更的风险排列。每项都有停止条件，避免接手时直接扩大重写范围。

| 先看什么 | 当前限制及改动风险 | 可以关闭该项的证据 |
| --- | --- | --- |
| [地址空间控制块](../../../os/components/wateros-mm/mm-impl/common/src/user_aspace.rs) | 销毁后仍保留裸句柄的控制块。直接释放可能使并发读取使用悬空地址 | 列清所有裸句柄的借用期，覆盖 fork、exec、最后引用和跨核读者退出，重复运行后控制块计数回到基线 |
| [MAP_FIXED](05-mm.md) | 替换旧映射后中途失败缺少完整回滚。页表、VMA、页缓存和 SHM 登记要保持一致 | 加入可控分配失败，验证失败后的原映射内容、权限和引用计数，两个架构都跑 |
| [内核写触发 COW](05-mm.md) | 现有用户态 COW 用例未单独证明远端 TLB 失效时序 | 两核固定亲和性，在另一核持有旧翻译时触发内核拷贝并核对数据可见性与隔离 |
| [停止与继续事件](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/wait.rs) | 并发等待者在用户写回后才消费标志，需防止同一事件被两次报告或误清后续事件 | 两个等待者竞争同一事件，加入坏指针、WNOWAIT 和后续同类事件，验证仅消费一次且失败可重试 |
| [等待与网络](07-ipc.md) | 无可订阅队列的对象仍按 tick 复查。改成事件唤醒必须定义注册和复查顺序 | 同时验证登记前后到达、信号打断、超时、关闭与 fd 复用，保留双架构网络收发 |

线程组非主线程 exec、实时信号多实例队列等属于尚未实现的语义，见[任务边界](03-lifecycle.md)
和[信号限制](../../../os/components/wateros-ipc/ipc-signal/signal-impl/impl-core/README.md)。这些不计作本轮维护已完成的能力。
