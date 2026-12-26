# QEMU RISC-V virt 机器驱动

[Driver 总览](../../README.md) · [公共机制](../impl-common/README.md) · [QEMU 启动顺序](../qemu-virt/mod.rs)

## DTB 解析与设备注册流程

[enumerate.rs](src/enumerate.rs) 读取平台保存的 DTB，在本地构造 `DeviceInfo`，
完成后替换 `Arc<[DeviceInfo]>` 快照。[register.rs](src/register.rs) 取快照后释放锁，
再进行 UART 初始化、VirtIO 协商和 IRQ 注册。快照记录发现的节点，查询已经投入使用的设备请用各子系统注册表。

- `virtio,mmio` 节点的首段 `reg` 必须位于平台已映射的外设窗口内。读取 magic 和设备 ID 前，
  还要检查基址按 4 字节对齐、地址加法未溢出且至少覆盖 12 字节。transport 构造时继续校验完整布局。
- ID 1、2、16、18 分别归网络、块、显示、输入。硬件类型、compatible 与启用的 feature 共同决定绑定。
  未绑定节点通过 `set_dt_unsupported_paths` 交给 devfs。DTB 解析失败向启动层返回错误。
- 本轮没有可用的 DTB 串口时使用固定 UART0。内建字符设备由两种 QEMU 共用的启动代码在串口之后注册。
- Goldfish RTC 使用独立映射。必须先扫描 DTB，再访问至少 8 字节的窗口，依次读低位和锁存的高位。
  数值为零时报告 `IoError`。

## IRQ 和发布

UART 使用 DTB 中的 PLIC source。VirtIO 仅在寄存器区覆盖到偏移 `0x64` 的 ACK 字时登记 MMIO 中断。
块设备在成功注册 IRQ 后才启用中断等待，否则保留 used-ring 轮询。端点和映射必须存活至本次内核结束。
[共用发布逻辑](../qemu-virt/publish.rs) 负责缓存包装和设备索引。设备缺失时可以继续无盘启动。

## 回归要点

同时检查有盘和无盘启动、非法或短窗口、无有效 UART 时的回退、带 IRQ 和轮询的块读写、
RTC 时序与可选图形配置。自检应使用已发布的首盘，重复执行不能增加设备数量或重置 transport。
