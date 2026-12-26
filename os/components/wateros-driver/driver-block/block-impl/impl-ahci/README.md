# 2K1000LA AHCI 块设备

[板级入口](../../../driver-impl/impl-loongson2k1000la/README.md) · [实现](src/lib.rs)

`dma` feature 启用后，`init` 调用 `find_ahci_bar` 扫描内存映射的 PCI 配置空间。
选择 SATA 类别且 BAR0 为非零内存窗口的控制器，找不到时返回 `NotFound`。
`SataBlock::new` 成功后才把共享句柄传入块注册表。配置空间的内核虚拟地址取决于平台页表。

控制器锁串行化 AHCI 操作。请求长度无效返回 `InvalidParam`，底层读写失败返回 `IoError`。
轮询 DMA 写请求完成后返回，当前 `flush` 不另发磁盘缓存刷新命令。
控制器和 DMA 内存在请求完成前必须有效。

静态验证用 `make la2k_check`。板上回归应先确认 BAR、DMA 地址转换和已知扇区内容，
再在可丢弃测试盘上做跨块写入、读取和重启后校验。静态检查无法确认实际介质持久性。
