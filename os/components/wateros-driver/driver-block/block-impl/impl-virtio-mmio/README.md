# VirtIO-MMIO Block 实现手册

[Block API](../../block-api/api-v0/README.md) · [Block 总览](../../README.md) · [RISC-V 机器探测](../../../driver-impl/impl-qemu-riscv64-virt/README.md)

本 crate 把一个已经由平台枚举出的 `virtio,mmio` 寄存器窗口包装成同步 `BlockDevice`。它不负责扫描 DTB、分区、缓存或文件系统。

## 对外对象与调用链

唯一设备对象是 `VirtioBlkDevice`，内部持有：

```text
MmioRegion
  -> VirtioBlkDevice::from_mmio
  -> NonNull<VirtIOHeader>
  -> MmioTransport::new
  -> VirtIOBlk::new（feature negotiation + virtqueue）
  -> machine::publish::block（可选缓存）
  -> register_block_device
  -> VFS / block cache 调 read_blocks、write_blocks、flush
```

`MmioRegion.base` 为零时报 `InvalidDtb`；transport 头、magic、版本、设备类型或握手失败统一变成 `Unsupported`。调用构造器前必须完成 DMA 映射，并保证整个 MMIO 窗口已在内核页表中按设备内存属性映射且永久有效。

`total_blocks()` 直接返回 VirtIO capacity。读写先调用 API 默认的 `check_request_range`，再把 `u64` LBA 转为 `usize`；越界、字节数非块整数倍或转换失败不得触碰设备。vendor I/O 错误统一映射为 `IoError`。`flush()` 是显式持久化屏障；文件系统不能用“写请求返回”替代它。

所有读写统一交给 `common::block_io`。板级成功接线后用 `enable_irq_wait()` 允许中断等待，
否则轮询 used ring。只有真实完成并回收请求后才能重用缓冲区。

## DMA HAL

[共享 VirtioHal](../../../driver-impl/impl-common/README.md) 使用链接器预留的 `.dma` 池。
队列内存来自已清零的物理连续页，普通缓冲区由 `share/unshare` 按方向暂存和回拷。
设备 DMA 地址必须覆盖该池，排空请求前不能复用对应缓冲区。

## 锁、生命周期与销毁

设备方法需要 `&mut self`，注册层通常用一个 spin mutex 串行化所有队列操作。持锁期间不得睡眠、等待另一个持同锁任务或回调 VFS。对外读写接口在请求完成后返回。

`MmioTransport<'static>` 的 `'static` 来源是裸 MMIO 指针，不代表硬件窗口由 Rust 拥有。平台映射必须活得比设备久。只有完整构造成功后才能注册；若 registry 永久持有 `Arc`，正常运行中设备不会 Drop。新增热拔插前必须先停止新 I/O、等待在途队列、从 registry 摘除，最后释放 transport DMA。

## 修改和扩展示例

新增 discard/write-zeroes 时：先在 Block API 增加能力查询和方法，再确认 vendor feature 位，构造器只在双方支持时公布能力。请求必须沿用 `check_request_range`，不能把 sector 与 WaterOS 的逻辑 block 混算。错误至少区分参数错误、未支持和设备 I/O。

## 回归清单

- 零 base、过小窗口、错 magic/version/type、feature negotiation 失败；
- 0 页、1 页、多页、池耗尽及各失败路径的 DMA 页回收；
- 首尾合法 LBA、末尾越界、非整块长度、`u64 -> usize` 溢出；
- 已知图样 write → flush → read，比对全部字节；
- 并发读写由 registry mutex 串行且无锁序反转；
- 反复构造/销毁后 DMA 池与 heap 基线恢复；
- 真实 QEMU 上跑文件系统一致性、iozone，并确认错误日志中无 queue/DMA 泄漏。
