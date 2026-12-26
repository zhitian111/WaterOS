# MM 架构公共实现离线开发手册

[MM 总览](../../README.md) · [MM API](../../mm-api/api-v0/README.md) · [Sv39 实现](../impl-sv39/README.md) · [LoongArch64 实现](../impl-loongarch64/README.md)

`common` 保存 Sv39 与 LoongArch64 共用、且不应知道 PTE 位编码、页表层数、ASID
格式或 TLB 指令的算法。它不是稳定公共 API；对外契约仍以 `mm-api/api-v0` 为准。

## 1. 模块边界

| 文件 | 主要对象 | 职责 |
| --- | --- | --- |
| `src/vma.rs` | `VmArea`、`VmaSet`、`VmaBacking` | 地址空间唯一 VMA 模型、查找、切分、权限更新、合并 |
| `src/address_space.rs` | `AddressSpace<P>`、`PageTable` | 页表所有权、fork 与部分失败清理、拆表与 ASID 交还 |
| `src/layout.rs`、`src/snapshot.rs` | 用户布局、映射快照 | 选址、区间边界、文件写回、由 VMA 和驻留叶生成快照 |
| `src/mmap_transaction.rs` | `PreparedMapping` | 在替换旧映射前完成准备，允许 SHM 登记失败时取消 |
| `src/user_heap_mmap.rs`、`src/advice.rs` | `HeapBrk`、`MmapOps`、madvise | 堆、匿名/文件/设备映射和预取、丢页 |
| `src/user_aspace.rs`、`src/user_aspace/registry.rs`、`src/tlb.rs` | `UserAddressSpaceCell<P>`、`Registry` | 句柄发布与注销、访问寿命、CPU 使用历史和 shootdown 协议 |
| `src/user_access.rs` | `UserMemory<P>` | 跨页拷贝、原子 u32、futex 身份和调试探针 |
| `src/fault.rs` | `handle_vma_fault` | 按统一 VMA 完成权限检查和按需装页 |
| `src/mapping.rs` | 映射辅助函数、`mremap_range` | 清零、eager 映射、mremap 驻留页迁移 |
| `src/cache.rs` | ELF/mmap 只读页缓存 | 跨地址空间共享不可写文件页 |
| `src/elf.rs`、`src/elf/` | `ElfTarget`、`Image`、`Segment` | 程序和解释器共用的头部校验、路径/内存读取、装页和入口校验 |

`AddressSpace<P>` 持有地址游标和一个 `VmaSet`，其字段 `table: P` 持有根页表与 ASID。页表只记录已经驻留的硬件
映射、A/D 位与 COW 状态；区间是否存在、权限、private/shared、用途、按需策略和
backing 均以 VMA 为准。

### 地址空间句柄的生命周期

`user_aspace_ptr` 沿用历史字段名。它是[注册表](src/user_aspace/registry.rs)的非零编号，不可解引用。
每次发布分配新编号，耗尽返回 `OutOfMemory`。硬件 token 另存，编号既不编码地址也不作为 ASID。

| 持有者 | 生存期与释放点 |
| --- | --- |
| ELF 装载器、普通 fork | [装载](src/elf/loader.rs)或 [COW fork](src/user_aspace.rs) 成功后接管新编号。exec 准备失败或 fork 尚未交给进程表就失败时，调用者直接注销。 |
| 进程表 | PCB 保存 `Arc<AddressSpaceOwner>`。线程使用同一 PCB，`CLONE_VM` 的不同 PCB 共享 owner。exec 替换、创建回滚和 wait 摘下的 PCB 都在进程表锁外释放旧引用。最后一份 owner 触发注销，拒绝新借用。 |
| 调度 CPU | 切入时在调度锁内登记 `active`。切栈后的 `publish_deferred` 或 exec 更新后，在调度锁外由原 CPU 交还旧活动位。LoongArch 先脱离旧 PGDL。历史 `tlb_cpus` 仍保留所有曾缓存该 ASID 的 CPU。注销且活动位全清才摘表。 |
| TCB、进程快照、trap、用户拷贝、procfs、futex 与 SHM | 保存编号不延长寿命。每次访问重新查询，零号、过期或后端不符返回 `InvalidAddress`。普通访问只克隆内层槽位，读者进入互斥后可完成本次操作，尚未入锁的读者可能发现页表已被取走。futex 和 SHM 仅用编号区分地址空间。 |
| 需要刷新 TLB 的写者 | 借用外层控制块直至锁外的本地失效和远端通知结束。即使此时已摘表，页表和 ASID 也不能提前释放。 |

表锁仅在本地关中断时短暂持有。先释放表锁，再取槽位锁。禁止在两把锁中等待远端确认或调用调度器。
[控制块析构](src/user_aspace.rs)在摘表方或最后一个刷新者执行，先在槽位锁内取出页表，再在锁外注销 SHM 附件、
写回共享文件、拆表并清空历史 CPU 上的翻译。远端确认失败继续隔离该 ASID。普通读者最后只能释放一个空槽，
避免由 procfs 在文件操作中接手写回。

启动期 `self_test` 以真实页表循环 16 次，验证 fork、重复注销、活动 CPU、延迟访问、控制块弱引用失效和表项数回到基线。
宿主 `elf` 组用线程屏障复现读取和摘表交错，`process` 组覆盖共享页表后 exec 和最后一个 PCB 回收。

### 扩展入口

- 添加内存策略时只改对应公共模块。若需要新硬件操作，先确认现有 `AddressSpaceOps`
  和内部 `PageTable` 无法表达，再补两个架构实现与测试。后者是 unsafe trait，要求根页表
  独占、翻译和权限可信，fork/拆表按 VMA 区分所有权。发布后的地址空间只在 cell 锁下访问。
- `elf/executable.rs` 解析脚本，`interpreter.rs` 检查 `PT_INTERP` 的长度和终止字节，按文件声明的路径查找解释器。`reader.rs` 持有按需读页
  所需文件身份。`header.rs` 检查机器类型、程序头范围和段边界。`segments.rs` 安装 eager 或
  lazy 段，`loader.rs` 完成布局、入口检查和句柄发布。机器号、栈顶、信号返回指令、
  内核保留页和按需装载开关由各架构 `kernel_elf.rs` 给出。
- `user_access.rs` 以当前页首个待访问字节检查 `P::USER_VA_LIMIT`，通过后才翻译地址。
  读和写各有一条权限路径，原子访问复用对应路径。零长度拷贝不访问用户地址，跨页写失败
  返回已完成前缀。用户地址空间锁不保护其他 CPU 正在执行的用户指令，COW 路径仍须单独
  检查 TLB 失效范围。

## 2. Linux 风格的统一 VMA

`VmArea` 描述页对齐半开区间 `[start, end)`：

```text
range          start / end
access         PagePerm
sharing        Private / Shared
kind           Anonymous / File / Heap / Stack / SharedMemory / Device
fault policy   demand_paged
file mapping   file_offset / file_size
backing        Anonymous / File(loader) / External / Device(phys_start, lease)
```

同一虚拟页最多属于一个 VMA。过去的 lazy file、shared anon、shared file 和 device
并行表已删除；共享文件映射也不再同时登记成 shared-anon。`Heap`、`Stack`、eager/lazy
ELF `PT_LOAD`、匿名/文件 mmap、SysV SHM 与设备映射都进入相同集合。

`VmaBacking` 的语义：

- `Anonymous`：fault 得到预清零页；
- `File { loader: Some(_) }`：可按需读取、取得只读共享页或执行共享写回；
- `File { loader: None }`：已经 eager 驻留的文件段，仅保存区间来源，不允许重新装页；
- `External`：SysV SHM 等离散外部页，registry 持有物理页，VMA 只记录 non-owned 语义；
- `Device`：保存连续设备 PPN 起点和生命周期 lease，不由通用帧分配器回收。

`VmaSet` 内部使用 `BTreeMap<start, VmArea>` 建立范围索引，并在运行时拒绝零长、非页对齐和
重叠插入。由于 VMA 全局无重叠，包含某地址的条目就是 `..=addr` 的最后一个节点；这使点查询
与首个冲突定位为 `O(log n)`，相交区间遍历为 `O(log n + k)`。它借鉴 Linux Maple Tree 的
“单一有序范围索引”模型，但不是 Linux 支持 RCU 的完整 Maple Tree，也不是经典线段树。
主要操作为：

| 操作 | 语义 |
| --- | --- |
| `lookup` / `overlap_end` | 在 B-tree 中查找唯一 VMA 或第一个冲突区间 |
| `covers` | 验证范围是否由无洞的相邻 VMA 完整覆盖 |
| `remove_range` | 删除中段并保留左右片段，同时修正文件偏移/设备 PPN |
| `protect_range` / `merge_perm` | 切分区间后替换权限或按位合并权限 |
| `duplicate_subrange` | 为 fork/mremap 复制一个 VMA 子区间及 backing |

切分所需的 fallible loader 复制和偏移检查在替换旧集合前完成。相邻且语义相同的匿名
VMA 会自动合并。文件 backing 尚无可比较的稳定对象 identity，因此 eager 装载时直接按
连续段建立 VMA，而不会仅凭“偏移连续”跨文件合并；带 loader 或设备 lease 的 VMA 也不
自动合并。

## 3. 缺页、COW 与 PTE

```text
用户 page fault
  -> arch trap 解码 PageFaultAccess
  -> AddressSpace::handle_page_fault
       -> handle_vma_page_fault
            -> common::handle_vma_fault
                 -> VmaSet::lookup(page)
                 -> demand_paged + U/R/W/X 校验
                 -> File/Anonymous backing 装页
            -> 架构 local TLB flush
       -> 未处理则由 trap 区分 COW 写故障等情况
       -> 未处理则交给信号/错误路径
```

`Ok(true)` 表示 VMA fault 已处理或该页已经由并发 CPU 安装；调用方仍须处理本地旧 TLB
项。`Ok(false)` 表示没有对应的按需 VMA或权限不允许。设备与 eager VMA 不会在 fault
路径凭区间重新生成页面，因此 `munmap` 堆/栈后不会被旧的边界字段“复活”。

fork 时先复制 `VmaSet`，再根据每页所属 VMA 决定：shared 映射保持共享，private 可写页
进入 COW，External/Device 页只复制 PTE，不增普通 frame 引用。内核写用户页前也查询同一 VMA，避免把
shared 页误做私有复制。

## 4. 映射生命周期

- ELF 的 `PT_LOAD` 默认立即装页并登记 `File { loader: None }`。开启 `elf-lazy-map`
  后，单段页使用文件 loader。同一映像的多个段共页时，只拆出重叠页，在私有帧上
  按程序头顺序拷贝文件片段、清零各段 BSS 并合并权限。其余页保留原有缺页策略。
  主程序和解释器各自跟踪已装段，不能相互覆盖或接管内核页和用户栈。
- `brk`：字节级当前端点仍保存在 layout 字段中，实际已覆盖页由 `Heap` VMA 管理。
- 用户栈：固定布局字段用于边界/选址，实际页与按需缺页由 `Stack` VMA 管理。
- mmap：匿名、文件、共享、SysV SHM 和设备映射都先确定统一属性，再插入同一集合。
- `mprotect`：要求范围由 VMA 完整覆盖；未驻留页只更新 VMA，驻留页同时改 PTE。
- `munmap`：先按 VMA 所有权解除 PTE，再对集合做一次统一区间删除。
- `mremap`：复制单一 VMA 内的源子区间；shared/device/heap/stack 仍返回 `Unsupported`。
- destroy：共享文件先按 VMA 写回，然后页表销毁按 VMA 判定普通 frame 或 external/device 所有权。

### 固定地址替换

匿名、文件、设备及外部页通过 [PreparedMapping](src/mmap_transaction.rs) 共同处理。
`MAP_FIXED` 在一次地址空间独占访问内完成以下步骤。

1. 确认旧目标可替换，提前复制被切开的 VMA 左右片段，包括 loader、文件偏移和设备租约。
   目标碰到 SysV SHM 时拒绝替换，调用方必须先走 `shmdt`。
2. 每张叶表探测一次缺失层数。连续 VPN 共用的上级目录只预留一次。目录和数据帧在准备阶段
   都由临时对象持有，尚未挂入活动页表。LoongArch 的 lazy VMA 同样需要硬件 refill 路径。
3. 先回写原有共享文件，再加载新文件页，避免同一文件的别名读到旧内容。准备或登记失败时
   归还所有预留帧并丢弃临时片段。旧叶始终保留，COW 标志和只读缓存的映射引用无需重建。
   已经成功写入文件的字节仍然有效，映射回滚不能撤销底层 I/O。
4. `shmat` 在提交前登记 attachment。登记成功后才安装目录、替换叶、按原 VMA 的所有权
   释放旧引用并发布新 VMA。提交阶段无需再分配物理帧或调用 loader 装页。调用方离开地址空间
   临界区后处理 TLB 失效。多个 PTE 的更新仍按页执行。

`self_test` 的[故障注入](src/mmap_transaction/self_test.rs)在当前架构真实页表上分别耗尽目录帧
和数据帧，模拟片段复制、装页和共享写回失败，并核对旧数据、权限、COW、缓存引用、设备租约和重试。
SHM 最后登记失败见 [syscall 自检](../../../wateros-syscall/syscall-impl/impl-kernel/src/sys/ipc/shm.rs)。

此保证适用于映射接口可返回的错误。内核集合的不可恢复堆分配错误仍走全局失败处理。
`MREMAP_FIXED` 使用单独的移动流程，目标预先解除后若源检查、分配或复制失败，仍不能恢复旧目标。

## 5. 帧与 backing 所有权

| 页类型 | PTE 删除 | VMA 删除 |
| --- | --- | --- |
| private anonymous/file | 释放映射帧引用 | drop 元数据/loader |
| readonly cache | 释放映射引用，缓存保留自身引用 | drop loader |
| shared anonymous/file | 释放当前地址空间的帧引用；fork 维持引用计数 | shared file 先写回，再 drop loader |
| SysV SHM external | 只断开 PTE；普通 `munmap`/`MAP_FIXED` 不得绕过 registry | `shmdt` 后 registry 更新 attachment/nattch |
| device | 只断开 PTE，不进入通用 allocator | 最后一个片段释放 lease |

loader 的 `load_page/write_page/flush` 可能进入 VFS 与块设备。调用方持有地址空间可变访问，
但不得同时持有会被 VFS 反向获取的 inode/page-cache spin lock。

## 6. 只读页缓存

ELF cache key 包含文件身份、内容版本和段内落位；private readonly mmap key 包含文件
身份、版本、页偏移与创建映射时的文件长度。缓存 I/O 不在 cache spin lock 内执行。

当前 ELF readonly 缓存最多 16,384 页并用线性 LRU 扫描淘汰；mmap readonly 缓存最多
32,768 页，满后新 miss 绕过缓存。两者合计页帧上限约 192 MiB，尚无统一 shrinker。

## 7. 调试重点

### mmap 覆盖未 fault 区域

确认选址调用 `find_free_mmap_base_considering_vmas`，并检查 `VmaSet::overlap_end`。单看
PTE 无法发现尚未驻留的 VMA。

### fault 后反复进入同一地址

检查 VMA 的 `demand_paged`、U/R/W/X、backing loader、PTE 安装、ASID 和 TLB 失效。

### fork/munmap/mprotect 后语义错误

打印命中的唯一 `VmArea`，重点核对 `sharing/kind/demand_paged`、切分后的
`file_offset` 或 `phys_start`。不再需要交叉比对多张区间表。

### 地址空间销毁写回失败

沿 `VmArea(File+Shared) -> VmaBacking::write_page/flush -> DemandPageLoader -> VFS`
定位，记录 VMA offset、失败页、文件身份和 errno。

## 8. 回归矩阵

- `VmaSet`：乱序插入、相邻合并、重叠拒绝、未对齐拒绝、切分、权限切分、文件偏移、
  external non-owned、设备 PPN、loader 复制失败原子性；
- fault：无 VMA、非 demand VMA、权限拒绝、匿名零页、文件尾零填充、缓存共享；
- 生命周期：`exec/fork/exit/brk/mmap/munmap/mprotect/mremap/msync`；
- 所有权：private COW、shared fork、SysV SHM external、设备 lease、只读 cache refcount；
- 架构：RISC-V Sv39 与 LoongArch64 默认配置、`elf-lazy-map` 开/关组合。

```bash
cd os
make rv_check
make la_check
git diff --check
```

## 9. 修改检查清单

- [ ] 新映射类型进入唯一 `VmaSet`，没有新增平行区间表。
- [ ] 区间始终页对齐、有序、无重叠，切分同步修正 backing 起点。
- [ ] fault、fork、mprotect、munmap、mremap、destroy 查询同一 VMA 语义。
- [ ] PPN 所有者明确，成功/失败路径引用成对。
- [ ] fallible loader 复制发生在元数据提交前。
- [ ] 两架构实现和 eager/lazy ELF 路径同步验证。
