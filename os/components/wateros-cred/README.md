# wateros-cred

[内核工程](../../README.md) · [API v0](cred-api/api-v0/README.md) · [impl-root](cred-impl/impl-root/README.md) · [设计与扩展](../../../docs/guides/cred-module-design.md) · [迁移与回归](../../../docs/tasks/kernel-design/04-credentials.md)

`wateros-cred` 用内核 `TaskId` 查询身份和权限。首个用户进程以 root 启动。
`wateros-task` 负责解析 PID/TID 和调度任务，凭证组件负责身份、能力和授权。
聚合层只在需要当前任务 ID 时调用 task。两个架构使用相同的后端。

## 调用入口

| 需求 | 接口 | 适用场景 |
| --- | --- | --- |
| 读取当前进程 | `current_credentials()` | 已发布的用户任务，可据此检查权限 |
| 查询其他任务 | `try_credentials_for(tid)` | 目标可能已被回收，缺失时返回 `None` |
| 包含线程标志的快照 | `try_task_credentials_for(tid)` | procfs 的 UID/GID、Groups、Cap* 和 NoNewPrivs |
| 提交变更 | `apply_current(CredentialChange)` | 在同一临界区完成权限检查和提交 |
| 检查文件 | `may_access_inode`、`may_chown`、`has_cap` | 只读取传入的快照，调用时无需持有凭证锁 |
| 按真实身份检查 | `real_access_credentials(snapshot)` | 普通 access/faccessat，AT_EACCESS 使用原快照 |

默认 feature 为 `api-v0` 和 `impl-root`。关闭后端时只导出版本化契约。
开启 `self_test` 时，内核自检使用独立的局部表，覆盖身份、能力、访问和引用回收。

## 生命周期

| 时机 | 入口 | 行为 |
| --- | --- | --- |
| `src/user_init.rs` 创建第一个用户任务 | `on_user_task_spawned` | 八个 ID 为 0，附加组为 [0]，安装初始能力 |
| fork / 普通 clone | `fork_cred` | 复制整个快照，父子独立修改 |
| CLONE_THREAD | `share_cred` | 共享进程凭证，调用线程的 no_new_privs 按值继承 |
| 成功 exec | `on_exec(tid, file)` | 应用最终 ELF 的身份位，刷新 saved/fs ID、能力和 keep_caps |
| 回滚、清理同组线程或 reap | `drop_task_cred` | 仅释放指定任务的引用，最后一个引用释放进程凭证 |

当前任务退出收尾时仍可能被查询，门面会跳过当前任务的提前删除。调用方须在后续回收阶段释放它。
未发布或可能被回收的目标应走可失败查询。切勿为缺失记录创建默认 root 身份。

## 范围

本组件实现 WaterOS 的 Linux generic64 权限子集。能力只覆盖低 32 位，实际检查按
[能力枚举](cred-api/api-v0/src/capability.rs)和调用点确定。文件权限基于 UID/GID、
附加组、mode 和有效能力。尚无 POSIX ACL、用户命名空间、文件能力、ambient 能力和完整 securebits。
