# 阶段 7 · 驱动注册与设备生命周期

旧实现的两份 QEMU 启动流程分别维护设备发布、已绑定设备列表和自检。设备注册成功后没有注销入口，
但旧的布尔标记在探测进行中就能返回成功，失败后又可能重新注册。LoongArch 四类 PCI 驱动
还各自推进 BAR 地址，起点不同但共享上界，无法保证设备间的窗口不重叠。

## 接手入口

|要做的事|现在的入口|迁移说明|
|---|---|---|
|修改启动顺序或错误处理|[Bringup](../../../os/components/wateros-driver/driver-impl/impl-common/src/bringup.rs) 和 [QEMU 启动入口](../../../os/components/wateros-driver/driver-impl/qemu-virt/mod.rs)|调用 `driver::machine().init_after_boot()` 并处理结果。删除无人使用且丢弃错误的顶层同名函数。|
|调整某类设备的包装、缓存和注册|[publish.rs](../../../os/components/wateros-driver/driver-impl/qemu-virt/publish.rs)|由板级完成 transport 和 IRQ 接线，再发布到唯一的子系统注册表。硬件位置进入日志。|
|新增设备匹配或修改中断路由|[RISC-V](../../../os/components/wateros-driver/driver-impl/impl-qemu-riscv64-virt/README.md)、[LoongArch](../../../os/components/wateros-driver/driver-impl/impl-qemu-loongarch64-virt/README.md)|保留 DTB 与 PCI 枚举差异。RISC-V 的发现快照仍用于 RTC 和设备识别。|
|增加 VirtIO-PCI 后端|[virtio_pci.rs](../../../os/components/wateros-driver/driver-impl/impl-common/src/virtio_pci.rs)|从板级接收同一份可变 BAR 分配器，使用 `candidates` 和 `configure`。旧类型名仍可用。|
|排查 DMA 或块完成等待|[公共机制](../../../os/components/wateros-driver/driver-impl/impl-common/README.md)|八个后端复用现有 `.dma` 池。删除编译排除的逐帧 HAL 和针对单个负载的大块写跟踪。|
|增加设备自检|[QEMU 自检](../../../os/components/wateros-driver/driver-impl/qemu-virt/test.rs)|从已注册设备取句柄，不重新协商。无盘启动跳过首盘读取，有盘时只读块 0 并核对注册数量。|

[驱动总览](../../../os/components/wateros-driver/README.md) 描述完整调用顺序。
共用的 QEMU 源码由两个 profile 分别编译，设备依赖沿用各自 feature。
VisionFive 2 与龙芯 2K1000LA 复用启动状态机，继续使用原有板级设备路径。

## 错误和资源边界

- 启动状态锁只覆盖状态转换。探测中的调用返回 `IoError`，结束后缓存首次成功或失败结果。
  设备缺失时应查询注册表，不能把枚举完成理解为所有可选设备均存在。
- 同一 PCI function 的完整布局校验失败不消耗 BAR 窗口。新地址一旦写入硬件就不再重用，
  即使后续 transport 初始化失败。当前没有硬件配置回滚或热拔插路径。
- LA 默认串口的初始化结果由 `Once` 复用。RV 仅在本轮找不到有效串口时使用 UART0，
  读取 VirtIO MMIO 头前检查映射范围、寄存器宽度和对齐。
- 新增诊断应说明设备和实际错误。无盘是有效配置，不应因此触发额外探测。

## 验证

以下命令在 `os/` 下执行，使用独立构建目录。两种 QEMU release 内核均链接成功，
`readelf -h` 分别确认 RISC-V 和 LoongArch。两架构开启图形及自检的检查和两块实体板检查均通过。
实体板仅做静态检查，未进行硬件启动验证。

```bash
export CARGO_TARGET_DIR=/tmp/wateros-design-drivers
cargo build --offline --release --target riscv64gc-unknown-none-elf --no-default-features --features qemu-riscv64-opensbi,heap-tlsf
cargo build --offline --release --target loongarch64-unknown-none --no-default-features --features qemu-loongarch64-virt,heap-tlsf
cargo check --offline --target riscv64gc-unknown-none-elf --no-default-features --features qemu-riscv64-opensbi,heap-tlsf,self_test,user-graphics
cargo check --offline --target loongarch64-unknown-none --no-default-features --features qemu-loongarch64-virt,heap-tlsf,self_test,user-graphics
make jh7110_check
make la2k_check
```

公共机制的 7 个主机测试通过，覆盖探测重入、成功与错误复用、共享 BAR 对齐和耗尽、失败不移动游标、
DTB 读取溢出及匹配等。使用顶层锁文件的临时副本，防止独立组件解析到本机未缓存的包版本。

```bash
cd components/wateros-driver
cp ../../Cargo.lock /tmp/wateros-design-drivers/Cargo.lock
cargo -Zlockfile-path --config 'resolver.lockfile-path="/tmp/wateros-design-drivers/Cargo.lock"' test --offline -p wateros-driver-impl-common
```

运行回归时使用快照或临时盘，分别检查无盘、磁盘换根和网络实际收发。
纯布局单测不能代替对真实 PCI BAR、IRQ 和 DMA 完成路径的验证。

### 运行验证

RISC-V 的 virtio-mmio 和 LoongArch 的 virtio-pci 均使用 QEMU 快照和临时 ext4 盘。
[net.c](../../../os/scripts/testing/kernel_design/net.c) 通过虚拟网卡与宿主回环口完成 UDP 往返，
两种架构双核执行 `python3 scripts/testing/kernel_design_smoke.py --arch "$a" --case net` 均通过。
详见[内核接口回归](../../workflows/kernel-design.md)。此检查覆盖网卡和块设备，
实体板、图形输入输出与热拔插未在这里验证。
