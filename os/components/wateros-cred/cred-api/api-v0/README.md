# Credential API v0

[组件总览](../../README.md) · [后端手册](../../cred-impl/impl-root/README.md) · [系统调用适配](../../../wateros-syscall/syscall-impl/impl-kernel/src/sys/cred/README.md)

本契约只使用值类型和内核 `TaskId`，不依赖具体 task、VFS 或 Linux errno。

- [types.rs](src/types.rs) 的 `ProcessCredentials` 保存 real/effective/saved/fs UID/GID、
  最多 32 个附加组、`caps` 和 `keep_caps`。`TaskCredentials` 另含线程私有的 `no_new_privs`。
  `in_group` 仅检查 fs GID 与附加组数组中的有效部分。
- [capability.rs](src/capability.rs) 定义 `Capability` 的 Linux 位号和从 task API 迁入的
  `ProcessCaps`。能力有效集必须包含于许可集，许可集和可继承集均受 bounding 限制。
- [change.rs](src/change.rs) 用 `CredentialChange` 描述一次操作，`IdChange` 区分
  set、setre 和 setres。`None` 表示用户传入的 32 位 -1 哨兵。`ExecFile` 描述最终 ELF 的属主、
  属组与 mode。
- [traits.rs](src/traits.rs) 中 `CredentialBackend` 处理 spawn、复制、共享、exec 和回收。
  `CredentialMutation::apply` 将授权和修改合并为一次提交，失败时返回
  `MissingTask`、`InvalidArgument` 或 `PermissionDenied`，保持原状态。
  `AccessCheck` 根据已取得的快照判断权限。

调用者应将旧的 `set_resuid` 等无条件写接口迁移到 `apply_current`，并显式处理结果。
以前的 `on_exec(tid)` 需要补充文件属性。新增字段时同时定义首任务值、fork 与线程继承、
exec 转换、查询、回收和自检。

生命周期回归应分别验证 fork 后的凭证副本、线程共享的进程字段、线程私有字段和最后一个成员的回收。
拒绝变更后还要比较操作前后的完整快照，确认未提交部分修改。
