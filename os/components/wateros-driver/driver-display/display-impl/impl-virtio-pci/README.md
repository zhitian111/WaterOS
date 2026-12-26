# VirtIO-PCI GPU 实现手册

[Display API](../../display-api/api-v0/README.md) · [LoongArch 探测](../../../driver-impl/impl-qemu-loongarch64-virt/README.md) · [MMIO GPU](../impl-virtio-mmio/README.md)

`VirtioGpuPciDevice::probe_first_from_ecam` 选择 bus 0 上首个匹配 GPU，
通过 `VirtIOGpu` 创建 2D framebuffer，记录 `FramebufferInfo` 后才交给板级注册。

## PCI 探测流程与 DMA

旧的 `*PciBarAllocator` 和 `*PciProbeInfo` 名称再导出
[公共 PCI 机制](../../../driver-impl/impl-common/src/virtio_pci.rs) 中的 `BarAllocator` 和 `ProbeInfo`。
调用方须保证配置窗口和 BAR 全部映射，并传入总线共用的分配器。`candidates` 只扫描 bus 0，
`configure` 校验整个 function 的布局后才写入新地址，开启 MEMORY_SPACE 和 BUS_MASTER 并构造 transport。
布局校验失败不推进游标。写入后的协商失败不会恢复 BAR、command 或游标。

[共享 VirtioHal](../../../driver-impl/impl-common/README.md) 使用链接器预留的 `.dma` 池。
队列内存来自已清零的物理连续页，普通缓冲区由 `share/unshare` 按方向暂存和回拷。
设备 DMA 地址必须覆盖该池，排空请求前不能复用对应缓冲区。

## framebuffer、锁与生命周期

像素格式固定 BGRA8888，stride/有效长度/页映射长度应使用 checked 算术并验证 vendor slice。全屏和区域 flush 都是同步 vendor 命令，外层 mutex 持锁期间不得等待 scheduler 或反向获取 VFS/用户映射锁。

当前区域刷新没有本地显式边界检查；必须在进入 vendor 前检查坐标加法和屏幕范围。用户 mmap 必须持有设备 lease，PCI BAR、DMA framebuffer 和 capability 映射要活到最后一个映射消失。

## 新增多显示支持

不能简单把 `probe_first` 改名。应收集稳定 BDF 列表，为每个设备事务分配独立 BAR，成功后按 BDF 顺序注册；一个 function 失败是跳过还是整批失败要形成平台策略。`/dev/fbN` 与 BDF 的对应关系应可诊断，mode generation 变化要使旧 mmap 安全失效。

## 回归清单

- 空 bus、错误 ID、modern/transitional capability、只在非零 bus 的设备；
- 32/64 位 BAR、Below1MiB/I/O/零/极大 BAR、共享窗口耗尽；
- 每个初始化失败点后验证 BAR、command、allocator cursor、frame/heap；
- DMA 池耗尽、地址溢出及失败后的页回收；
- 分辨率和长度溢出、短 framebuffer、BGRA 色块；
- 全屏/合法边角/越界/零面积 flush；
- 用户 mmap + 进程退出 + 设备销毁的引用寿命；
- SMP 并发绘制由同一锁串行且无锁序反转。
