# OpenSBI 共享平台操作

[平台总览](../../README.md) · [QEMU RISC-V](../impl-qemu-riscv64-opensbi/README.md) · [VisionFive 2](../impl-jh7110-visionfive2/README.md)

本组件封装 [HSM、IPI 和远端 fence 调用](src/smp.rs)、[定时器](src/timer.rs) 和
[系统复位](src/reset.rs)。板级实现选择有效 CPU 掩码，并管理入口地址、串口、物理内存和 DTB 的生命周期。

启动次级核前要验证 CPU 编号在内核容量内且入口非零。SBI 返回的错误会映射到
`PlatformSmpError`，上层需要区分不支持、参数无效、已有资源和其它固件错误。
并发启动时，还需要由上层确认对应处理器已完成内核初始化。

从 `os/` 运行 `make rv_check` 与 `make jh7110_check` 可核对两组配置。
运行回归要检查不同 hart 掩码下的启动、IPI、远端 TLB 刷新和定时中断。
