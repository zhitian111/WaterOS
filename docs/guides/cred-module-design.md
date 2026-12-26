# WaterOS 凭证与文件授权

[组件入口](../../os/components/wateros-cred/README.md) · [API v0](../../os/components/wateros-cred/cred-api/api-v0/README.md) · [迁移与测试](../tasks/kernel-design/04-credentials.md)

## 从一个系统调用出发

以 `setresuid(-1, 1000, -1)` 为例。调用者希望暂时改变有效身份，并保留原真实和保存的 UID。

1. [sys/cred](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/cred/mod.rs) 解码低 32 位哨兵，生成 `User(SetRes(None, Some(Uid(1000)), None))`。
2. 聚合层查当前 TaskId，[registry](../../os/components/wateros-cred/cred-impl/impl-root/src/registry.rs) 定位共享的进程凭证。
3. [setid](../../os/components/wateros-cred/cred-impl/impl-root/src/setid.rs) 检查 effective 中的 CAP_SETUID。缺少该位时，setresuid 的每个新值都须是当前三元组中的一个值。拒绝时原状态保持不变。
4. 如果此次调用令 euid 从 0 变为非 0，清空 effective。只要真实或保存的 UID 仍为 0，就保留 permitted。随后恢复 euid 0 时，effective 从 permitted 恢复。
5. 文件操作读取更新后的 fs UID。另一个共享线程能看到整体变化，先前 fork 的子进程仍使用自己的凭证。

`setuid`、`setreuid` 与 `setresuid` 允许的转换不同，不能在入口统一展开为三个参数。GID 采用对应的转换和 CAP_SETGID。附加组修改也要求 CAP_SETGID。

## 能力与 exec

| 操作 | WaterOS 规则 |
| --- | --- |
| 从保留 root 身份变为三个 UID 均非 0 | 清 effective。只有 keep_caps 置位时才保留 permitted |
| capset | effective 必须包含于请求的 permitted。permitted 和 inheritable 不得超出 bounding。没有 CAP_SETPCAP 时二者只能缩小 |
| PR_CAPBSET_DROP | 要求 CAP_SETPCAP，立即从四个集合移除该位 |
| PR_SET_KEEPCAPS / PR_SET_SECUREBITS | 两个接口读写同一 keep_caps。securebits 写入另需 CAP_SETPCAP，只接受 KEEP_CAPS 位 |
| PR_SET_NO_NEW_PRIVS | 对调用线程单向置位，新任务继承。已有同组线程保持原值 |
| 成功 exec | 按最终 ELF 的 S_ISUID、S_ISGID 计算有效身份，SGID 还要求组执行位。no_new_privs 阻止文件身份切换。saved 和 fs 跟随有效身份，清 keep_caps |
| exec 后的能力 | 非 root 清 permitted/effective，普通 root 保留已有裁剪，setuid-root 仅取得初始能力与原 bounding 的交集 |

[execve](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/execve.rs) 在提交点之前检查文件搜索和执行权限。脚本需要检查最终解释器。失败时释放已准备的新地址空间，原凭证不变。成功后把提前取得的 `ExecFile` 交给后端，无需持凭证锁访问 VFS。

WaterOS 仅实现低 32 位能力。上表中的 bounding 即时裁剪、CAP_SETPCAP 可在 bounding 内调整集合和线程组共享凭证是当前项目的兼容规则。尚未实现文件能力、ambient、完整 securebits、用户命名空间和 nosuid 挂载策略。MM 装载器与元数据仍通过路径分别查询，不能保证并发替换可执行文件时取得同一 inode。

## 如何接入文件权限

1. 在 syscall 层处理用户参数、路径、符号链接和挂载只读约束。
2. 获取一次凭证快照。普通 access/faccessat 通过 `real_access_credentials` 选用真实 UID/GID。真实 UID 为 0 时取 permitted，否则清空用于本次检查的 effective。AT_EACCESS、open 和 exec 使用常规快照。
3. [permission.rs](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/fs/permission.rs) 适配 VfsMetadata 的类型与 mode，检查目录搜索、父目录写入、sticky 或属主约束。
4. [access.rs](../../os/components/wateros-cred/cred-impl/impl-root/src/access.rs) 按 owner、匹配的 fs/附加组、other 依次选择一组权限位。不得跨组拼接读写位。CAP_DAC_OVERRIDE 也不能使缺少所有执行位的普通文件可执行。CAP_DAC_READ_SEARCH 允许读取文件、读取和搜索目录。
5. 调用方根据操作返回 EACCES 或 EPERM。新增消费者应测试普通用户、保留单项能力的非 root、已主动丢弃能力的 root 和已回收的目标。

当前检查覆盖已接入的 syscall。它们在路径解析后检查父目录，尚未把每次符号链接跳转的访问控制合入 VFS 路径遍历。

## 非文件操作的权限

SysV 信号量、消息队列和共享内存用 [同一套权限检查](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/ipc/permission.rs)。
先读取调用者快照，再进入对象锁。属主或创建者使用 owner 位，匹配有效组或附加组时使用 group 位。
CAP_IPC_OWNER 仅允许越过访问位，修改元数据还需要是属主、创建者或具有 CAP_SYS_ADMIN。

挂载、卸载和主机名使用 CAP_SYS_ADMIN，重启使用 CAP_SYS_BOOT，记账使用 CAP_SYS_PACCT。
发送信号、绑定低端口、调整其他任务调度属性和提高资源硬上限分别使用 CAP_KILL、
CAP_NET_BIND_SERVICE、CAP_SYS_NICE 和 CAP_SYS_RESOURCE。跨进程 pidfd_getfd 检查真实身份、
目标 dumpable 和能力集合，或要求 CAP_SYS_PTRACE。这里没有实现完整的 Linux 安全模块或用户命名空间。
