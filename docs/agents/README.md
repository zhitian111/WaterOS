# AI 维护入口

[内核工作约定](../../os/AGENTS.md) · [设计决策及代价](../decisions/README.md) · [锁与生命周期](../offline-development/data-structure-lifetimes.md) · [维护基线、保证范围与复测命令](../tasks/kernel-design/maintenance.md)

先核对 `os/Cargo.toml`、`os/Makefile` 和 `make show-config ARCH=rv PROFILE=pre`。
按问题选择下表一行，沿调用者找到实际生效的实现，再看该组件手册。涉及共享资源时同时追踪
创建失败、复制或共享、解除绑定、最后释放四条路径。历史任务和日志只说明记录时发生过什么。

## 从代码开始

| 改动 | 首先读的定义 | 需要维持的行为 | 最小回归 |
| --- | --- | --- | --- |
| 内核入口、换根、比赛队列 | [`wateros_kernel_main`](../../os/src/main.rs)、[init.sh](../../user/initramfs/etc/init.sh)、[competition.sh](../../user/initramfs/lib/wateros/competition.sh) | PID 1 处理磁盘布局，内核只装载初始根 | `test-boot`、`compat` |
| 进程创建和回滚 | [`PendingChild`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/resources.rs)、[`AddressSpaceOwner`](../../os/components/wateros-task/task-impl/impl-core/src/address_space.rs) | 成功继承后才能发布。共享地址空间的线程退出不应提前销毁映射 | `lifecycle`、宿主 `process` |
| 退出与等待 | [`select_child_event`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/wait.rs)、[`reap_waited_child`](../../os/components/wateros-task/src/process.rs)、[`wait_for_task_exit`](../../os/components/wateros-task/task-scheduler/scheduler-impl/impl-multi-class/src/wait.rs) | 区分进程退出通知与线程完成切换，普通 wait 只消费一次，WNOWAIT 不消费 | `lifecycle abi` |
| SMP 调度 | [`publish_deferred`](../../os/components/wateros-task/task-scheduler/scheduler-impl/impl-multi-class/src/dispatch.rs)、[`finish_switch`](../../os/components/wateros-task/task-scheduler/scheduler-impl/impl-multi-class/src/scheduler/runqueue.rs) | 切栈后重新确认当前 CPU，原 CPU 上的局部变量可能已失效 | `lifecycle`，至少两核 |
| 普通文件、管道、socket | [`OpenFileDescription`](../../os/components/wateros-vfs/vfs-impl/impl-fd-session/src/open_description.rs)、[`acquire_write_lease`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/fs/io.rs) | dup 共享偏移。校验、等待、写入与通知指向同一对象 | `fd ipc` |
| 文件锁与挂载 | [`finish_access`](../../os/components/wateros-vfs/vfs-impl/impl-fd-session/src/file_lock.rs)、[`publish`](../../os/components/wateros-vfs/vfs-impl/impl-fs-bridge/src/mount_table.rs) | 仍有访问者时保留锁表。挂载快照过期时不能覆盖新状态 | `self_test` 启动、`test-boot` |
| 信号与 signalfd | [`PendingSignals`](../../os/components/wateros-ipc/ipc-signal/signal-impl/impl-core/src/state.rs)、[`restore_pending_record`](../../os/components/wateros-ipc/ipc-signal/signal-impl/impl-core/src/registry/delivery.rs) | 位图和来源一起消费。失败尾部回滚，保留最早的来源 | `ipc`、宿主 `ipc` |
| SysV 资源 | [`release_attachments`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/ipc/shm.rs)、[`release_undo`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/ipc/sysv_sem.rs) | SHM 随地址空间释放，SEM_UNDO 在共享组最后一个成员离开时补偿 | `lifecycle` |
| 系统调用和权限 | [`dispatch_syscall_by_nr`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/syscall_nr_dispatch.rs)、[`may_access_inode`](../../os/components/wateros-cred/cred-impl/impl-root/src/access.rs) | 审查编号、布局、errno 及真实和有效身份，见[新增 syscall](../offline-development/adding-a-syscall.md) | `abi credentials` |
| 虚拟内存与装载 | [`fill_page`](../../os/components/wateros-mm/mm-impl/common/src/elf.rs)、[共用地址空间](../../os/components/wateros-mm/mm-impl/common/src/user_aspace.rs) | 共同策略在 common，架构实现负责页表细节。检查跨段页面和 COW | `mm compat`、宿主 `elf` |
| 网络与 poll | [`drive_network_stack`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/socket_block.rs)、[`EpollInterest`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/epoll_fd.rs) | 推进协议栈时释放对象锁。先观察变化序号再检查，睡前复查。epoll 观察者不延长目标寿命 | `net fd ipc` |

表中的 Rust 符号链接由 [文档检查](../../os/scripts/maintenance/check_offline_docs.py) 核对。
重命名定义时同步链接文字和路径。检查只证明文件里存在同名声明，跨层调用和行为仍要读源码并跑回归。

## 选择验证范围

所有命令在 `os/` 执行。按 [宿主测试](../workflows/host-tests.md) 的 `--list` 选组。
QEMU 的 `CASE` 为以空格分隔的[用例名](../workflows/kernel-design.md)，留空运行全部。
共享逻辑在 `rv` 和 `la` 都跑一遍。调整调度或资源回收时同时覆盖 `SMP=2` 和 `SMP=8`。

```sh
python3 scripts/testing/host_tests.py --case process --case ipc
make test-qemu ARCH=rv SMP=2 CASE='fd ipc'
make test-qemu ARCH=la SMP=2 CASE='fd ipc'
make test-qemu ARCH=rv SMP=2 EXTRA_FEATURES=self_test
```

遇到故障记录首个失败断言、架构、核数和构建配置。修改代码后重新构建。
构建及调试参数见 [Makefile](../tools/makefile.md)。完整路径索引见[离线指南](../offline-development/README.md)。
[提示词](prompts/)、[专项任务](tasks/README.md)和[技能](skills/README.md)仅在对应任务需要时读取。
早期模板里引用的旧目录、比赛 feature 和内核测试队列可能已撤销。
