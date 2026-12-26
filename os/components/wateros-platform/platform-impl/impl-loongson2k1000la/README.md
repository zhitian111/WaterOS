# 龙芯 2K1000LA 平台

[平台总览](../../README.md) · [板级设备驱动](../../../wateros-driver/driver-impl/impl-loongson2k1000la/README.md)

由 U-Boot `go` 进入[汇编入口](src/asm/_start.S)。[启动参数](src/boot.rs) 兼容显式 DTB 地址与
U-Boot 传入的 `argc/argv`。平台提供早期串口、内存布局、时钟、外部中断和复位。
PCI 配置空间映射需要与 AHCI 驱动使用的内核地址一致。DTB 和设备映射应覆盖访问者的完整生命周期。

[SMP 入口](src/smp.rs) 目前只配置 BSP。次级 CPU 启动及远端通知存在平台限制，
调用者需要检查结果，不能假设采用了 QEMU 的多核启动协议。

在 `os/` 执行 `make la2k_check` 可做静态验证。实际启动参数、串口输出、时钟中断和复位仍需在板上核对。
