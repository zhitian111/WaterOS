# 第四阶段　凭证、能力与权限

[阶段索引](README.md) · [权限规则与边界](../../guides/cred-module-design.md) · [组件手册](../../../os/components/wateros-cred/README.md)

## 设计

过去 UID/GID 由 cred 保存，capability 和 keep_caps 由 task PCB 保存。改变身份后再写第二张表，
并发读取可能拼出两个时刻的凭证。旧版 faccessat 对非 root 使用任意类别的 mode 位，可能与 open
对同一个 inode 的判断不同。现在 cred 接收一项变更，一次验证、一次提交，procfs 和 capget
从同一份凭证读取能力。文件访问按同一组 UID/GID、附加组、mode 和能力检查。

一个 TaskId 对应一个线程条目，包含独立的 no_new_privs 和对共享进程凭证的引用。
fork 复制，CLONE_THREAD 共享进程凭证并继承线程标志。回滚和回收释放对应引用，
原 TaskId 被复用也不影响其他线程。task 保持对 cred 零依赖。

## 旧入口如何迁移

| 旧调用 | 新入口 |
| --- | --- |
| `task::ProcessCaps`、`task::process_caps(pid)` | `cred::ProcessCaps`，解析 TaskId 后读取 `cred::try_credentials_for(tid)?.caps` |
| syscall 层先规划 set*id，再分别写 ID、能力与 keep_caps | 解码 `IdChange`，请求 `cred::apply_current`，把后端错误转为 errno |
| `cred::on_exec(tid)` 与 execve 中的分散 setid 处理 | 提交前读取最终 ELF 元数据，成功时调用 `cred::on_exec(tid, file)` |
| 到处比较 euid 0、扫描附加组、分支计算 mode | 文件操作使用 `sys/fs/permission.rs`，能力查询使用 `cred::has_cap`，组查询使用 `in_group` |
| procfs 分别读取身份、能力，固定输出 NoNewPrivs 0 | `cred::try_task_credentials_for` 一次取得线程和进程快照 |

原 `AccessCheck` 只有快照参数，无法从 UID 区分持有不同能力的两个任务。
原 `CredentialMutation` 没有错误返回，无法对共享凭证原子地拒绝非法请求。
因此同步调整了两个 v0 契约和所有在树调用方，未引入 task 与 cred 之间的依赖环。

新行为包括初始能力显式列出文件权限，丢弃能力后 UID 0 也受限，目录搜索与普通文件执行分开，
no_new_privs 可读且阻止 set-id 切换，securebits 只支持 KEEP_CAPS，其他位返回 EINVAL。
详细语义、已保留的简化规则和限制见[设计说明](../../guides/cred-module-design.md)。

## 验证

从 `os/` 运行。主机测试和内核 `self_test` 共用局部凭证表，覆盖 fork 隔离、共享线程、
原线程回收与 ID 复用、附加组长度、非特权拒绝、UID 暂时切换、setuid/setgid ELF、
能力上限以及 no_new_privs 继承。

```sh
cargo test --offline --manifest-path components/wateros-cred/Cargo.toml -p wateros-cred-impl-root --features self_test --lib
cargo check --offline --target riscv64gc-unknown-none-elf --no-default-features --features qemu-riscv64-opensbi,heap-tlsf
cargo check --offline --target loongarch64-unknown-none --no-default-features --features qemu-loongarch64-virt,heap-tlsf
python3 scripts/testing/kernel_design_smoke.py --arch rv --case credentials
python3 scripts/testing/kernel_design_smoke.py --arch la --case credentials
```

[用户态回归](../../../os/scripts/testing/kernel_design/credentials.c) 在独立子进程中收窄能力，
检查真实和有效身份的访问差异、附加组读权限、越权修改拒绝、保留能力后重新启用 CAP_SETGID，
再由父进程确认自身权限不变。脚本使用临时 ext4 快照，成功时应出现 `[smoke] credentials passed`。

扩展用例还核对 UID 0 丢弃 CAP_IPC_OWNER 后不能再越过信号量权限，以及普通用户降低资源硬上限后不能自行升回。
