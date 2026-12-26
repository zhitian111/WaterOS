# 第二阶段 · 文件描述符与打开文件对象

[总计划](README.md) · [FD 会话手册](../../../os/components/wateros-vfs/vfs-impl/impl-fd-session/README.md) · [用户态回归](../../workflows/kernel-design.md)

## 设计和迁移

1. 由 VFS 管理任务到描述符表的绑定。每个槽只保存打开文件对象的强引用和本地 CLOEXEC。复制表共享对象，CLONE_FILES 则直接共享表。exec 先分离表再关闭带标志的槽。
2. 新建对象时一起发布句柄和标志。成对创建先预留两个编号，在锁外写用户内存，失败归还两个编号。关闭或替换时从同一次摘除操作取得实际 PTY，在锁外处理释放和控制事件。
3. 从 Unix socket 和 epoll 删除按任务登记 fd 的旁表。给新文件类型增加操作时，直接从打开文件对象取得端点。只有地址绑定保留独立索引。
4. epoll 的键包含注册时的 fd 和原对象身份。等待集合只持弱引用，最后的描述符和在途 I/O 释放后，后续扫描或控制操作清除过期项。并发 MOD 后，旧快照不能写回新注册的投递状态。

## 回归和边界

在 RISC-V 与 LoongArch 双核 QEMU 运行 `--case fd`，覆盖创建失败归还编号、流和数据报、地址释放、嵌套环路、
fd 复用、跨 fork 事件、一次性事件复制失败及 exec 关闭。VFS 的 `self_test` 另行检查共享、分离和预留期间的可见性。
弱引用过期清理由后续访问触发。这里没有实现 Linux 全部 epoll 标志或 SCM_RIGHTS。
