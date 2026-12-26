# wateros-driver

## 定位和边界

`wateros-driver` 是 WaterOS 的设备发现和设备 I/O 聚合层。它把通用的
[`driver-api/api-v0`](driver-api/api-v0/src/lib.rs) 数据模型、块/字符/网络/显示/输入子系统，
以及由 feature 选择的板级实现组合起来。顶层
[`src/lib.rs`](src/lib.rs) 通过 `machine()` 只暴露 `MachineDriver`，使内核启动代码不直接依赖
具体板级 crate。

它拥有 DTB 或 PCI 枚举后的设备绑定、各类设备的内核注册表、VirtIO transport 的构造和
devfs 刷新触发；不拥有 VFS 的文件描述符与路径语义、文件系统块格式、网络协议栈、GUI
合成或用户态设备映射。这些消费者从本组件取得共享设备句柄后，在各自层处理策略。

顶层默认 feature 仅为 `api-v0`。`impl-qemu-riscv64-virt` 选择 RISC-V/OpenSBI QEMU virt 的
DTB + VirtIO-MMIO 路径；`impl-qemu-loongarch64-virt` 选择 LoongArch64 QEMU virt 的 PCIe ECAM
+ VirtIO-PCI 路径（见 [`Cargo.toml`](Cargo.toml)）。显示与输入还需要相应的 `display`、`input`
feature；`impl-block-cache` 是可选的块设备装饰器。

实体板有独立的 [VisionFive 2](driver-impl/impl-jh7110-visionfive2/src/lib.rs) 和
[龙芯 2K1000LA](driver-impl/impl-loongson2k1000la/src/lib.rs) 初始化路径。
它们和 QEMU 共用启动状态机，时钟、总线、存储和网卡策略由板级实现决定。

## 代码地图

|职责|源码位置|当前职责边界|
|---|---|---|
|聚合 facade 和 feature 选择|[`src/lib.rs`](src/lib.rs)|再导出子系统 API，选择当前 `MachineDriver`，汇总可声明绑定的设备表。|
|跨子系统契约|[`driver-api/api-v0/src/lib.rs`](driver-api/api-v0/src/lib.rs)|`DeviceInfo`、MMIO/IRQ 描述、`DriverError` 与 `MachineDriver`；不包含具体 I/O trait。|
|通用机制|[impl-common](driver-impl/impl-common/README.md)|初始化状态、DTB、VirtIO HAL、PCI BAR 布局、IRQ 端点与块 I/O。|
|QEMU 启动和设备发布|[入口](driver-impl/qemu-virt/mod.rs)、[注册](driver-impl/qemu-virt/publish.rs)、[自检](driver-impl/qemu-virt/test.rs)|统一设备包装、内建字符设备、devfs 刷新、统计与首盘只读验证。|
|QEMU RISC-V|[RV 板级说明](driver-impl/impl-qemu-riscv64-virt/README.md)|读取 DTB、识别 MMIO 类型、绑定 PLIC source 和 Goldfish RTC。|
|QEMU LoongArch|[LA 板级说明](driver-impl/impl-qemu-loongarch64-virt/README.md)|选择 ECAM 和 BAR 窗口、绑定 INTx、UART 和 LS7A RTC。|
|块设备与缓存|[`driver-block`](driver-block)|块注册表、`BlockDevice`、VirtIO-MMIO/PCI 后端与可选写穿 LRU 缓存。|
|字符设备|[`driver-character`](driver-character)|UART、RTC/null stub 与可回滚的串口读取保留；devfs/VFS 是其消费者。|
|网络、显示、输入|[`driver-network`](driver-network)、[`driver-display`](driver-display)、[`driver-input`](driver-input)|分别注册以太网帧设备、线性 framebuffer 和非阻塞原始输入事件；协议、绘制和事件解释在组件外。|

## 核心状态与数据结构

|状态|所有者和存储|并发/生命周期不变量|
|---|---|---|
|`DeviceInfo` 与 RISC-V `DEVICE_INFOS`|`enumerate.rs` 中 `Mutex<Option<Arc<[DeviceInfo]>>>`，扫描完毕后整体发布|保存节点名、compatible 列表、`DeviceType`、首个 MMIO 区间和可选 IRQ。注册阶段先克隆快照再做 I/O，避免持有该锁进行构造。|
|块注册表 `BLOCK_DEVICES`|`block-api/api-v0` 中 `Mutex<Vec<SharedBlockDevice>>`，元素为 `Arc<Mutex<Box<dyn BlockDevice>>>`|注册顺序就是稳定索引；取用函数克隆 `Arc` 后释放表锁。设备 mutex 串行化同一设备的读、写和 `flush`；当前没有注销路径，注册设备存活至内核结束。|
|字符、网络、显示、输入注册表|各自 `*-api/api-v0/src/lib.rs` 中同形的 `Mutex<Vec<Arc<Mutex<Box<dyn ...>>>>>`|表锁只保护表本身；消费者取得克隆句柄后才锁设备。输入的 `input_devices()` 返回句柄快照。|
|`Bringup`|每个 profile 一个静态实例|首次调用进入探测。并发重入返回 `IoError`，结束后复用首次结果，包括错误。锁内只改变阶段。|
|`CachingBlockDevice`|注册表中的一个 `BlockDevice` 装饰器；持有 raw 后端、预分配数据区、LBA 索引、空闲槽、LRU 双链及 `RecentIndex`|读取第一次未命中只记 recent，第二次才准入；写入先向 raw 后端写成功，再 write-allocate/更新缓存。外层设备 mutex 覆盖其全部可变状态。默认容量为 `BLOCK_CACHE_CAPACITY_BLOCKS = 16384` 块。|
|VirtIO DMA 资源|公共 `impl-common::VirtioHal` 从 linker 保留的 `.dma` 区间分配连续页|普通 frame allocator 不会返回 DMA 区间；`dma_alloc` 失败返回空对。`share/unshare` 通过固定 DMA pool 做 staging copy，暂不要求 file/page-cache buffer 物理连续。|

`DeviceInfo` 的 `SupportedDeviceEntry` 匹配是非排他的目录：`compatible = "virtio,mmio"`
可被多个子系统声明，但 RISC-V probe 随硬件读出的 `DeviceType` 选择 block、network、display 或 input
构造器。它不是设备运行时注册表。

## 关键链路

### QEMU 启动与设备发现

[内核入口](../../src/main.rs) 调用 `driver::machine().init_after_boot()` 并处理错误。
两种 QEMU profile 通过 `#[path]` 编译同一份启动代码，各自只引入选中的 transport。
这样共享逻辑能直接使用所选子系统的类型，通用机制 crate 不需要反向依赖设备实现。

```mermaid
sequenceDiagram
    participant Boot as 内核
    participant Machine as QEMU MachineDriver
    participant Board as register::register_devices
    participant Table as 子系统注册表
    participant Devfs as fs-devfs
    Boot->>Machine: init_after_boot()
    Machine->>Board: 取得首次探测权后开始枚举
    Board->>Board: 校验地址并构造 transport，尝试接线 IRQ
    Board->>Table: publish 已构造设备
    Board-->>Machine: 尚未绑定的 DTB 路径
    Machine->>Table: 注册内建字符设备
    Machine->>Devfs: set_dt_unsupported_paths 和 refresh
    Machine-->>Boot: 保存并返回结果
```

块、网络和可选图形设备缺失时流程仍可完成。消费者需检查所需设备的实际注册情况。
探测开始后没有全量撤销入口，失败时不得重跑硬件初始化。系统级失败交给调用方处理，
单设备失败记录节点或设备类别及错误，再继续探测其它设备。

### 块请求、缓存、VirtIO 队列和完成

块消费者锁住已取得的 `SharedBlockDevice` 后调用 `read_blocks`/`write_blocks`。raw 后端将范围或
transport 错误折叠为 `DriverError::{InvalidParam,Unsupported,IoError}`。
[block_io](driver-impl/impl-common/src/block_io.rs) 负责提交请求，等待 used-ring token，再用同一组缓冲区回收请求。

```mermaid
flowchart LR
    C[FS/VFS obtains SharedBlockDevice] --> L[lock Arc Mutex device]
    L --> K{CachingBlockDevice enabled?}
    K -- hit --> R[copy cached block; refresh LRU]
    K -- miss --> V[raw VirtioBlkDevice]
    K -- write --> W[raw write succeeds, then write-allocate cache]
    V --> H[HAL shares caller buffer or allocates queue DMA pages]
    H --> Q[virtio-drivers VirtIOBlk submits descriptor queue]
    Q --> D[device DMA and transport completion]
    D --> V
    V --> E{result}
    E -- success --> R
    E -- failure --> X[map to DriverError::IoError]
    W --> R
```

[`impl-virtio-mmio/src/lib.rs`](driver-block/block-impl/impl-virtio-mmio/src/lib.rs) 使用
`MmioTransport`，PCI 版本以 `PciTransport` 解析 capability；两者均从链接器预留的 `.dma`
池申请物理连续内存。普通调用方 buffer 通过 `share()` 复制到 DMA pool，完成后由
`unshare()` 按方向回拷；因此 page-cache/VMA 不需要承担 DMA 连续性或固定页生命周期。
缓存只合并连续读未命中区间；它是 write-through，`flush()` 仍转发 raw 设备，不实现 write-back。

## 机制与正确性

- 注册表锁与设备锁分离：先在表锁内 clone `Arc`，再锁具体设备；平台注册函数也在构造完成后才追加，避免把未初始化对象暴露给消费者。设备 mutex 是 spin lock，因此调用者不应在已持有其它可阻塞或会递归进入驱动的锁时进行 I/O。
- `BlockDevice::check_request_range()` 拒绝零块大小、非整块缓冲、LBA 加法溢出及已知容量越界。字节读取会分配整块 scratch buffer，因而不适合假定为无分配热路径。
- 缓存的 LRU 头是最久未使用项、尾是最近项；索引冲突或容量满时淘汰头部并把 LBA 放回 recent 集。若内部不变量损坏，`alloc_slot()` 会记录警告并重置缓存元数据，数据可重新从 raw 设备读取。
- 字符设备的 `SerialPortCharacterDevice` 用 `CharacterReadReservation` 保留最多 256 字节；用户拷贝未提交的后缀按原顺序放回 `pending`，因此一次取消不应丢失串口输入。它是轮询式读取，没有本组件提供的阻塞等待队列。
- 显示设备 mutex 同时保护驱动状态和 framebuffer 借用；输入 `pop_event()` 明确要求非阻塞。网络设备只提供以太网帧收发，VirtIO 网络接收空队列返回 `Ok(0)`，协议轮询由上层拥有。

## 初始化、配置与可观测性

启动前需要内核堆、设备映射和预留的 DMA 池可用。QEMU 板级代码在注册时记录节点名或 PCI BDF，
共用入口输出各注册表和 devfs 的数量。`supported_device_entries()` 只列出内核声明能处理的设备类型。
具体日志是否可见取决于编译期日志级别。

启用 `self_test` 后依次检查设备声明、子系统与当前机器。QEMU 自检复用已注册首盘读取块 0，
无盘时不发起读取。读取失败记录错误，设备注册数量变化触发断言。
后续写入或持久化测试请使用镜像副本或 QEMU 快照。

## 限制与后续边界

- 顶层 `supported_device_entries()` 是静态声明合并，不表示硬件已发现、已构造或可用。
- 设备注册表只追加、不支持运行时删除或热插拔；成功的机器初始化也不保证至少有一个块、网卡或图形设备。
- RISC-V 路径只从 DTB 识别 MMIO VirtIO；LoongArch 路径为 PCIe ECAM，并非两种 transport 的通用自动探测器。
- VirtIO virtqueue 完成回收委托 `vendor/virtio-drivers`；transport IRQ 与事件发布由 `impl-common` 管理，等待队列和 BSP 路由策略由顶层接线与 platform 管理。
- `MachineDriver::realtime_ns()` 是可选能力；不支持时返回 `Ok(None)`，不能据此假定 RTC 总存在。

## 外部设备中断

`irq` facade 导出共用的 transport IRQ 注册表。RV 使用 DTB 的 PLIC source，LA 通过 VirtIO PCI ISR capability 和 INTx swizzle 绑定 PCH PIC pin。控制器初始化、source 使能和 trap dispatch 属于 platform/内核接线；本组件的 hard IRQ 只 ACK transport、发布事件位，不访问设备锁、virtqueue、网络协议栈或调度器。PCI 共享线会检查每个设备 ISR。

块设备 read/write 使用非阻塞 VirtIO 请求，完成后回收同一组 DMA buffer。只在注册了 IRQ 的设备上调用内核提供的等待 hook；早期、未注册 IRQ 及无法接收该 IRQ 的 CPU 保留直接 used-ring 轮询。同步 `flush`、网络发送和 GPU 命令仍受底层库同步 API 限制；不可把这些路径描述为可调度的异步 I/O。输入设备 IRQ 已完成 transport ACK，但 GUI 输入消费者仍由刷新任务读取事件。UART RX 中断暂时屏蔽 IER 并保留硬件 FIFO，字符读取前重新使能，TTY 消费者在延后上下文每轮最多排空 64 字节，只有确认为空后才按 IRQ 事件序号注册等待；普通字符与终端控制事件分别报告，防止每读一个普通字节就误入休眠。设备和 TTY 锁期间禁止本核抢占，等待和让出 CPU 均在锁外。UART TX 保留有界轮询用于控制台输出。
