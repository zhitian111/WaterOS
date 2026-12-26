# 龙芯 2K1000LA 板级驱动

[驱动总览](../../README.md) · [共享初始化状态](../impl-common/src/bringup.rs) · [板级入口](src/lib.rs)

## 调用流程

LoongArch 目标上的 `MachineDriver::init_after_boot` 从平台保存的 DTB 取得串口和 GMAC 参数，
依次注册 UART、内建字符设备和 GMAC，最后调用 [AHCI](../../driver-block/block-impl/impl-ahci/README.md)
探测 SATA。串口或网卡探测失败时记录警告，AHCI 错误则传回启动层。RTC 经 `realtime_ns` 单独访问。

## 生命周期和回归

首次完成的启动结果由 `Bringup` 保存。即使后续 SATA 失败，先前已经发布的设备仍在注册表中，
因此不能直接重做整轮初始化。板级访问依赖常驻的配置空间和寄存器映射，移植时要同时核对 MM 与 DMA 地址转换。

从 `os/` 运行 `make la2k_check` 验证目标配置。本阶段没有实体板运行记录。
板上回归还应检查串口收发、RTC、GMAC 链路、SATA 控制器 BAR 和测试盘读写。
