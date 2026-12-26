# 调试工作流

从 [AI 维护入口](../README.md) 选择子系统。工具参数查[调试流程](../../workflows/debugging.md)，
验证层级查[调试与回归](../../offline-development/debugging-and-regression.md)。

## 先固定失败

记录架构、核数、构建 feature、模式、内核与镜像版本、initrd 来源、guest 命令和复现频率。
先定位首个异常、前一个成功操作与对应线程，再串联后续事件。检查串口是否缺段，区分 QEMU 启动失败、内核异常、脚本退出码和用例断言。
相同 PC 或错误地址反复出现时，核查共享代码路径与参数来源。警告可能来自预期负例，也可能暴露真实故障，需用调用链和预期行为判定。

## 沿调用链核对

- **启动**　按[启动手册](../../offline-development/boot-and-bringup.md)区分 AP 上线、驱动、归档、`/init`、换根和用户脚本。确认该次运行的镜像内容及是否重新构建。
- **trap 与 ABI**　核对异常类别、特权级、PC、故障地址、用户 SP 和地址空间 token，再看参数寄存器与返回值。传统 [sys_clone](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/clone.rs) 的最后两项 RV 为 `tls, child_tid`，LA 为 `child_tid, tls`。`clone3` 另查参数结构。
- **线程和阻塞**　pthread 创建检查 TLS、子 TID 写回及发布顺序。join 检查 clear-child-tid、futex key、复查和唤醒。信号检查处置、掩码、来源、投递与失败恢复。按[资源表](../../offline-development/data-structure-lifetimes.md)核对锁顺序和退出清理。
- **日志与回归**　先形成可验证的假设，再选断点或最小日志。禁止通过吞异常、屏蔽告警、无界重试或跳过用例掩盖故障。复跑原始输入和受影响架构，报告证据、修复范围及未验证项。
