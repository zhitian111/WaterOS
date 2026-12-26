# QEMU LoongArch64 virt 机器驱动

[Driver 总览](../../README.md) · [公共机制](../impl-common/README.md) · [LoongArch 平台](../../../wateros-platform/platform-impl/impl-qemu-loongarch64-virt/README.md)

## PCI 探测流程与资源生命周期

[enumerate.rs](src/enumerate.rs) 使用 QEMU virt 的 ECAM 基址 `0x2000_0000`。
DTB 缺少对应节点或声明了其它地址时仍使用该默认值。扫描范围限于 bus 0，
按块、网络、可选 GPU、可选输入顺序探测，前三类各取首个匹配的 function，输入遍历全部匹配项。

[register.rs](src/register.rs) 为所有 PCI function 传递同一个 `BarAllocator`，
使用半开区间 `[0x4000_0000, 0x8000_0000)`。ECAM 和 BAR 窗口在设备存活期间必须保持映射。
单个 function 的内存 BAR 通过完整布局校验后才写入新地址。写入后的 transport 初始化失败仍保留分配，
不能用另一份游标重试。输入保持整批构造的语义，任一输入 function 失败会放弃整批发布。

PCI INTx 使用 ISR capability 找到状态寄存器，将 INTA 至 INTD 路由到
`16 + ((device + pin - 1) & 3)`。先发布 ISR 地址，再启用该 function 的 INTx。
只有成功接线的块设备启用 IRQ 等待。缺少可选设备可继续启动，协商失败会记录对应设备类别和错误。
已发布设备从各子系统注册表查询，启动日志记录 BDF 和设备索引。

## UART 和时钟

[uart.rs](src/uart.rs) 用 `Once` 初始化基址 `0x1fe0_01e0` 的 Byte16550 串口。
字符设备复用端口配置，注册时不再清零 IER。UART IRQ 线路为 2，早期控制台仍由平台提供。
[两架构共用的启动代码](../qemu-virt/mod.rs) 负责内建字符设备和 devfs 刷新。

LS7A RTC 通过 DTB 中的 `loongson,ls7a-rtc` 定位。窗口要覆盖控制寄存器。
保留控制寄存器其它位并启用 TOY 输出，按年份、日历、年份的顺序采样，最多尝试三次以避免读到跨年组合。

## 回归要点

验证空总线、共享 INTx、块读写、网卡、GPU 和多输入配置。检查所有 BAR 范围两两不重叠、
失败路径不重复发布设备、启用自检前后设备数量一致。实际写入仅使用测试镜像或快照。
