# 内核设计整理与交接

[任务索引](../README.md) · [接手指南](07-handoff.md) · [启动手册](../../workflows/initramfs.md) · [内核接口回归](../../workflows/kernel-design.md)

当前维护先看 [AI 源码索引](../../agents/README.md)、[设计决策](../../decisions/README.md)与[技术债清单](maintenance.md)。
各阶段记录迁移前后的职责、失败时的行为、回归命令和仍然存在的限制。

| 阶段 | 范围 | 验收重点 |
| --- | --- | --- |
| [1. 早期用户空间](01-initramfs.md) | 初始内存根、PID 1、磁盘换根与启动策略 | 无盘、外部归档、磁盘、终端和队列 |
| [2. 文件描述符](02-vfs.md) | 统一文件对象与描述符，消除 Unix socket 和 epoll 的旁表 | dup、关闭、继承、共享与执行时关闭 |
| [3. 资源生命周期](03-lifecycle.md) | 区分进程与线程资源，统一创建、回滚、执行、退出与回收 | 失败不残留，回收一次，共享资源仍可用 |
| [4. 凭证](04-credentials.md) | 统一身份、能力与权限决策 | fork、线程、exec 与非特权行为 |
| [5. 内存管理](05-mm.md) | 两架构共享策略，保留独立页表操作 | 两架构 ELF、映射、缺页与用户访问 |
| [6. 比赛兼容](06-compatibility.md) | 让用户空间准备运行环境，清除内核中涉及测试目录和数据的分支 | 普通系统与比赛布局均可执行 |
| [7. 接口与交接](07-handoff.md) | IPC 等待、系统调用参数、设备、配置、测试和开发文档 | 从构建到定位、回归的路径可重复 |

本轮维护覆盖 [工具链与构建](../../tools/makefile.md)、[资源生存期和锁](../../offline-development/data-structure-lifetimes.md)、
[宿主检验](../../workflows/host-tests.md)与[真实故障回归](../../workflows/kernel-design.md)。
本轮的[验证记录及覆盖范围](maintenance.md#本轮验证记录)与早期七阶段分开记录。
早期阶段中的文件名和命令保留当时语境。

第七阶段按改动范围查阅 [IPC 等待](07-ipc.md)、[系统调用与 ABI](07-abi.md)、
[驱动注册](07-drivers.md)、[平台与配置](07-config.md) 和 [文档检查](07-docs.md)。
[验证记录](07-validation.md)单独列出整合后的测试和未覆盖环境。
