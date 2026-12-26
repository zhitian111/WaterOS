# 初始 root 凭证后端

[组件总览](../../README.md) · [API v0](../../cred-api/api-v0/README.md) · [设计与扩展](../../../../../docs/guides/cred-module-design.md)

[registry.rs](src/registry.rs) 静态初始化一张 `BTreeMap<TaskId, Entry>`。
每个条目独立保存 no_new_privs，并持有进程凭证的 `Arc`。共享线程直接克隆引用。
即使原线程先被回收、原 TaskId 被新任务复用，幸存线程也能继续访问原凭证。
回滚和回收只删除一项，重复删除无副作用。保留当前任务的规则由聚合层执行。

[hooks.rs](src/hooks.rs) 按 registry → process 顺序取得锁，返回按值复制的快照。
锁内只允许表操作和凭证计算。禁止在持锁时调度、访问用户地址、查询 VFS 或回调 task。
[access.rs](src/access.rs) 根据传入快照检查权限，无需重新加锁。

- [setid.rs](src/setid.rs) 先验证整个请求，再同步三元组、fs ID 和能力。
- [capability.rs](src/capability.rs) 处理 capset、裁剪 bounding 和成功 exec。
- [tests.rs](src/tests.rs) 用局部注册表覆盖 fork 隔离、线程共享、线程标志、回收复用、
  ID 和能力变换、目录及文件权限。主机测试与内核 `self_test` 复用同一组场景。

新增授权规则时，先在局部表覆盖允许、拒绝和失败不改变快照，再检查用户态的 errno 和 procfs 展示。
