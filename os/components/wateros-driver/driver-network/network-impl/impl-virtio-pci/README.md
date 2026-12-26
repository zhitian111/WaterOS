# VirtIO-PCI Network 实现手册

[Network API](../../network-api/api-v0/README.md) · [LoongArch 机器探测](../../../driver-impl/impl-qemu-loongarch64-virt/README.md) · [MMIO Network](../impl-virtio-mmio/README.md)

`VirtioPciNetDevice` 通过 `probe_first_from_ecam` 或 `probe_first_from_config`
取得 bus 0 上首块匹配网卡，创建 32 项队列和 2048 字节 RX 缓冲区。

## PCI 探测流程与 DMA

旧的 `*PciBarAllocator` 和 `*PciProbeInfo` 名称再导出
[公共 PCI 机制](../../../driver-impl/impl-common/src/virtio_pci.rs) 中的 `BarAllocator` 和 `ProbeInfo`。
调用方须保证配置窗口和 BAR 全部映射，并传入总线共用的分配器。`candidates` 只扫描 bus 0，
`configure` 校验整个 function 的布局后才写入新地址，开启 MEMORY_SPACE 和 BUS_MASTER 并构造 transport。
布局校验失败不推进游标。写入后的协商失败不会恢复 BAR、command 或游标。

[共享 VirtioHal](../../../driver-impl/impl-common/README.md) 使用链接器预留的 `.dma` 池。
队列内存来自已清零的物理连续页，普通缓冲区由 `share/unshare` 按方向暂存和回拷。
设备 DMA 地址必须覆盖该池，排空请求前不能复用对应缓冲区。

## 数据面现状与已知契约违例

PCI 版本的 send/receive、固定 MTU、link 判断与 MMIO 版本相同：

- 小 RX buffer 时已经消费并 recycle 帧，再返回 `InvalidParam`，因此无法按 API 重试；
- 成功返回混用 `packet_len()` 和实际复制长度；
- recycle 失败只 warning；
- `can_recv || can_send` 表示队列 readiness，不是真实 link status。

修复必须同时应用两个 transport 后端，最好把数据面抽为共享适配层，避免一种平台仍丢包。协议栈持设备 mutex 时，驱动不能反向获取 socket/网络全局锁。

## 生命周期与扩展

配置空间、BAR、DMA buffers 和 PciTransport capability 都必须活到 registry 最后一个 `Arc`/poll 引用释放。热拔插顺序：从网络 registry 标记下线、阻止新 poll、排空/取消 TX/RX（含 pending RX）、禁用 bus master、释放 DMA，再回收 BAR。

多网卡不能继续依赖 `probe_first`。新增 all-probe 时按稳定 BDF 枚举，每个 function 使用独立事务；接口名/MAC 对应关系必须稳定，单卡失败策略要可诊断。

## 回归清单

- ECAM/MmioCam、modern/transitional ID、空 bus、非 bus 0 设备；
- 32/64/Below1MiB/I/O/极大 BAR、窗口不足与失败回滚；
- capability/queue/DMA 各阶段失败后的 command、cursor、frame/heap 基线；
- MAC、MTU feature、真实 link status 与 queue readiness；
- 小 buffer 重试同一帧、最大帧、连续帧顺序、recycle 失败恢复；
- ARP/ICMP/UDP/TCP、长时间吞吐及 SMP poll，无丢锁/死锁；
- 多网卡按 BDF 稳定注册且各驱动 BAR 窗口不重叠。
