# VirtIO-PCI Input 实现手册

[Input API](../../input-api/api-v0/README.md) · [LoongArch 探测](../../../driver-impl/impl-qemu-loongarch64-virt/README.md) · [MMIO Input](../impl-virtio-mmio/README.md)

`VirtioInputPciDevice::probe_all_from_ecam` 先收集 bus 0 的所有匹配项，
再逐个初始化 `VirtIOInput` 和元数据。单个 function 失败时整批返回错误，
此前已构造的局部设备随结果释放，不会发布部分输入设备。

## PCI 探测流程与 DMA

旧的 `*PciBarAllocator` 和 `*PciProbeInfo` 名称再导出
[公共 PCI 机制](../../../driver-impl/impl-common/src/virtio_pci.rs) 中的 `BarAllocator` 和 `ProbeInfo`。
调用方须保证配置窗口和 BAR 全部映射，并传入总线共用的分配器。`candidates` 只扫描 bus 0，
`configure` 校验整个 function 的布局后才写入新地址，开启 MEMORY_SPACE 和 BUS_MASTER 并构造 transport。
布局校验失败不推进游标。写入后的协商失败不会恢复 BAR、command 或游标。

[共享 VirtioHal](../../../driver-impl/impl-common/README.md) 使用链接器预留的 `.dma` 池。
队列内存来自已清零的物理连续页，普通缓冲区由 `share/unshare` 按方向暂存和回拷。
设备 DMA 地址必须覆盖该池，排空请求前不能复用对应缓冲区。

元数据判别与 MMIO 版相同：name + EV_REL/EV_ABS，查询失败降级，不中止设备。`pop_event` 非阻塞并原样保留 type/code/value。上层 worker 必须在释放设备锁后再写 evdev 队列和唤醒等待者。

## 扩展示例：容错枚举

若目标是“坏鼠标不影响键盘”，返回类型应携带逐 BDF 结果，例如成功列表加 `(ProbeInfo, DriverError)` 诊断列表。每个 function 使用独立 BAR transaction；失败 rollback 后继续。注册索引按 BDF 排序，避免一次失败令 `/dev/input/eventN` 全部漂移。

## 回归清单

- 0/1/多个 input function，设备顺序与 BDF 稳定；
- 非 bus 0 设备明确不可见；错误/畸形单 function 的整批失败现状；
- BAR 各类型、窗口耗尽、capability 失败后的配置/allocator 状态；
- 多页 DMA 并发、池耗尽与失败后的页回收；
- keyboard/mouse/tablet metadata 及每项查询失败；
- 多设备完整 SYN 事件序列、空队列和突发事件；
- worker 停止、registry 摘除、设备 Drop 的无 UAF 顺序。
