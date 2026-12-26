# 凭证系统调用

[返回 impl-kernel](../../../README.md) · [凭证组件](../../../../../../wateros-cred/README.md) · [权限适配](../fs/permission.rs)

本目录处理 Linux generic64 的参数、用户复制和 errno。所有身份、能力和 keep_caps
均由 `wateros-cred` 持有。授权与提交在同一次 `cred::apply_current` 中完成。

| 文件 | ABI 边界 |
| --- | --- |
| [mod.rs](mod.rs) | 将 set*id 解析为 `IdChange`，将领域错误转为 ESRCH、EPERM 或 EINVAL |
| [groups.rs](groups.rs) | 区分 getgroups 的数量查询、复制和缓冲区不足 |
| [cap.rs](cap.rs) | 版本协商、PID/TID 到 TaskId 的解析、能力字的用户复制、bounding 操作 |

setre* 和 setres* 识别低 32 位的 -1。getres* 一次取得完整快照再复制到用户空间。
setgroups 先检查数量上限和授权，随后用固定长度缓冲探测用户数组，提交时重新检查
CAP_SETGID，避免拷贝期间身份变化。超过 32 个附加组的请求返回 EINVAL。

capget 支持 V1/V2/V3 和空 data 探测。V2/V3 的第二个字读作 0，capset 对非零高字返回
EPERM。capget 可读取目标任务，capset 只修改本线程组。不存在的目标返回 ESRCH。
PID 0 表示当前进程，成功时不向 header 写入内部 TaskId。

`sys/task/task.rs` 负责 prctl 参数，`sys/task/execve.rs` 在提交前准备可执行文件属性。
[凭证后端](../../../../../../wateros-cred/cred-impl/impl-root/README.md)处理 ID 与能力转换。
