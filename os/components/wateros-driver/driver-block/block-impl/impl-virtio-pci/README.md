# VirtIO-PCI Block 实现手册

[Block API](../../block-api/api-v0/README.md) · [LoongArch 机器探测](../../../driver-impl/impl-qemu-loongarch64-virt/README.md) · [MMIO 后端](../impl-virtio-mmio/README.md)

`VirtioPciBlkDevice` 支持 `probe_first_from_ecam` 和 `probe_first_from_mmio_cam`，
通过所选配置窗口构造 `PciRoot`，绑定 bus 0 上首个匹配的块设备。
`VirtIOBlk` 完成协商后由板级决定 IRQ 和可选缓存。读写沿用 MMIO 版本的范围检查与
`common::block_io` 完成路径，`flush` 显式转发。

## PCI 探测流程与 DMA

旧的 `*PciBarAllocator` 和 `*PciProbeInfo` 名称再导出
[公共 PCI 机制](../../../driver-impl/impl-common/src/virtio_pci.rs) 中的 `BarAllocator` 和 `ProbeInfo`。
调用方须保证配置窗口和 BAR 全部映射，并传入总线共用的分配器。`candidates` 只扫描 bus 0，
`configure` 校验整个 function 的布局后才写入新地址，开启 MEMORY_SPACE 和 BUS_MASTER 并构造 transport。
布局校验失败不推进游标。写入后的协商失败不会恢复 BAR、command 或游标。

[共享 VirtioHal](../../../driver-impl/impl-common/README.md) 使用链接器预留的 `.dma` 池。
队列内存来自已清零的物理连续页，普通缓冲区由 `share/unshare` 按方向暂存和回拷。
设备 DMA 地址必须覆盖该池，排空请求前不能复用对应缓冲区。

## 锁和生命周期

`PciRoot` 只在探测期间存在；设备中的 `PciTransport` 保存运行所需 capability 映射。配置空间、BAR 映射和 DMA 内存都必须覆盖设备寿命。注册层 mutex 串行所有 `&mut self` 操作，持锁期间禁止睡眠和反向进入 VFS。

`VirtioPciProbeInfo` 可复制，不能拿它判断设备仍存活。若实现 remove/hot-unplug，顺序应为摘除 registry、阻止新 I/O、排空队列、禁用 bus master、释放 DMA/BAR，不能直接 Drop 正在服务请求的对象。

## 扩展示例

支持多块盘时，不应继续使用 `probe_first_*`。新增 `probe_all_from_config`，先收集所有 `(DeviceFunction, IDs)`，再逐个事务初始化；单个 function 的失败策略需明确是跳过还是整批失败。设备节点顺序应由稳定 BDF 排序，而非 BAR 分配成功的偶然顺序。

## 回归清单

- ECAM 与 MmioCam、无设备、错误 ID、modern/transitional VirtIO；
- bus 0 以外设备明确不被当前实现发现；
- 32/64 位、Below1MiB、I/O、零 size、极大 size、窗口耗尽 BAR；
- 畸形/循环/越界 capability，初始化失败后检查 BAR、command 和 allocator 状态；
- DMA 池耗尽、DMA mask、请求完成后的池占用；
- 首尾 LBA、越界、非整块 buffer、读写 flush 数据一致性；
- 多 function 时第一个选择稳定，多个驱动 BAR 区间绝不重叠。
