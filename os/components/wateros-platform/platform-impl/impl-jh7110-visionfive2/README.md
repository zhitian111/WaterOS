# VisionFive 2 平台

[平台总览](../../README.md) · [OpenSBI 机制](../impl-opensbi-common/README.md) · [设备驱动](../../../wateros-driver/driver-impl/impl-jh7110-visionfive2/README.md)

[汇编入口](src/asm/_start.S) 与板级链接布局配套。[平台实现](src/lib.rs) 负责早期串口、
DTB、内存边界和中断控制，复用 OpenSBI 的定时器与复位操作。
设备枚举及 MMC、GMAC 的生命周期由板级驱动管理。

[SMP 实现](src/smp.rs) 仅将 hart 1 至 4 的 U74 核纳入配置掩码，排除 hart 0 的 S7 核。
配置掩码描述可参与启动的处理器，启动失败时不能把对应 hart 标记为在线。

在 `os/` 执行 `make jh7110_check` 可做静态验证。板上仍需检查早期控制台、DTB 保留区、
可用 RAM、次级核启动与跨核中断。本阶段未在硬件上运行。
