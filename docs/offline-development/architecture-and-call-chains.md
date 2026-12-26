# WaterOS 架构与关键调用链

本文从运行时调用链解释组件如何组合。阅读它时同时打开对应源码；函数名比目录印象更可靠。

## 顶层依赖方向

```mermaid
flowchart TD
    U[用户程序] --> TRAP[platform arch trap]
    TRAP --> SC[syscall]
    SC --> TASK[task]
    SC --> MM[mm]
    SC --> VFS[vfs]
    SC --> IPC[ipc]
    SC --> NET[network]
    VFS --> FS[fs]
    VFS --> IPC
    FS --> DRV[driver]
    NET --> DRV
    MM --> PLATFORM[platform]
    TASK --> PLATFORM
    DRV --> PLATFORM
    SC --> CRED[cred]
    PLATFORM --> BASE[base/config]
    TASK --> BASE
    MM --> BASE
```

箭头表示运行时调用方向，不代表 Cargo 中每条依赖。`api-v0` 用来打破具体实现耦合；例如 task
只通过 MM API 的地址空间生命周期钩子释放地址空间，而不是依赖 Sv39 结构。

## 启动链

顶层入口在 [`src/main.rs`](../../os/src/main.rs)。理解初始化顺序时关注“首次可用”的边界：

1. 架构和串口足以输出早期日志；
2. runtime heap 建立后才允许普通 `alloc`；
3. 初始化调度状态，安装 trap 处理函数，探测外部归档；
4. `mm::init_after_boot` 建立内核页表与物理帧池，排除 DTB 与外部归档占用的页；
5. AP 上线后，驱动探测并注册设备；
6. FS 探测可用后端，内核安装解包完成的 ramfs；
7. `user_init` 启动 PID 1，让 [`/init`](../../user/initramfs/init) 处理磁盘和后续程序。

```mermaid
sequenceDiagram
    participant Entry as arch entry/main.rs
    participant Runtime as runtime
    participant MM as mm::init_after_boot
    participant Task as task
    participant Platform as platform
    participant Driver as driver
    participant FS as fs/rootfs
    participant User as user_init
    participant Init as PID 1 /init

    Entry->>Runtime: console/logging/heap
    Entry->>Task: 初始化调度状态
    Entry->>Platform: 注册 trap 处理函数
    Entry->>MM: DTB、RAM 上界与可选外部归档区间
    MM->>Platform: 激活内核地址空间
    Entry->>Platform: 启动 AP
    Entry->>Driver: DTB/MMIO/PCI 探测
    Entry->>FS: 探测后端，解包并安装 ramfs
    Entry->>User: 安排初始用户进程
    User->>Task: 准备 ELF、用户栈和进程状态
    Task->>Init: 调度首个用户任务
    Init->>FS: 经 mount 挂载伪文件系统与可选磁盘
```

修改初始化顺序时，不要只检查函数能否调用；还要检查其中是否分配堆、申请物理页、睡眠、访问
当前 task、读取根文件系统或依赖 AP 已上线。

## 系统调用：从用户寄存器到返回

跨架构 trap 契约位于
[`platform-arch/arch-api/api-v0/src/trap.rs`](../../os/components/wateros-platform/platform-arch/arch-api/api-v0/src/trap.rs)。
RISC-V 和 LoongArch 各自实现 `TrapFrameRead/TrapFrameWrite`，将不同寄存器布局转换成共同的
`SyscallArgs`、调用号和 `UserRet`。

```mermaid
sequenceDiagram
    participant User
    participant Arch as arch trap vector/TrapContext
    participant Top as src/trap_handler.rs
    participant Dispatch as dispatch_syscall_from_trap
    participant Table as syscall_nr_dispatch
    participant Handler as sys::sys_xxx
    participant Backend as MM/VFS/task/IPC/network

    User->>Arch: ecall/syscall，参数在 ABI 寄存器
    Arch->>Top: wateros_kernel_trap_handler(frame)
    Top->>Arch: syscall_nr() + syscall_args()
    Top->>Dispatch: nr, SyscallArgs
    Dispatch->>Table: 稠密表按 nr 查 handler
    Table->>Handler: fn(SyscallArgs) -> UserRet
    Handler->>Backend: 校验后执行状态操作
    Backend-->>Handler: 领域 Result/Error
    Handler-->>Table: UserRet(success 或 -errno)
    Table-->>Top: isize
    Top->>Arch: PC += 指令长度并写返回寄存器
    Top->>User: 信号投递/必要时 syscall restart 后返回
```

重要例外：

- `execve` 成功后已替换 trap frame，顶层不能再推进旧 PC 或覆盖返回寄存器。
- `rt_sigreturn` 由 trap 层恢复整个信号帧，不走普通返回流程。
- 可重启 syscall 返回 `EINTR` 后，trap 层保存 `(nr,args)`，信号返回路径决定是否重入。
- 未登记调用号由 `sys_enosys` 返回 `ENOSYS`；handler 文件存在不等于已接入。

相关源码：[`src/trap_handler.rs`](../../os/src/trap_handler.rs)、
[`syscall_nr_dispatch.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/syscall_nr_dispatch.rs)、
[`args.rs`](../../os/components/wateros-syscall/syscall-api/api-v0/src/args.rs)。

## 用户内存访问链

syscall handler 不能直接解引用用户地址。所有用户指针都必须经过
[`user_copy.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/user_copy.rs)，最终由
MM 的 `UserMemoryOps` 跨页校验、处理合法缺页/COW 并复制。

```text
sys_xxx
  -> user_copy/value.rs 的结构与数组，或 copy_user_path_cstr，或字节读写
     -> user_aspace_required() / 显式捕获的地址空间句柄
        -> ActiveUserMemoryOps::new(handle)
           -> MM 公共 user_access 逐页校验、fault 与 translate
           -> 只复制通过校验的区间
```

正确性规则：

- 长度先做上限和乘法/加法溢出检查，再分配临时缓冲。
- 零长度按具体 Linux ABI 决定是否允许空指针，不能统一提前报 `EFAULT`。
- 输出结构必须先完整构造并初始化显式填充，通过 `copy_to_user_struct` 检查完整长度。失败可能已写入一部分用户页。
- pipe/socket 等流式读取先预留，按 `copy_to_user_progress` 返回的已复制前缀提交。wait 消费退出记录的时机另见[生命周期](data-structure-lifetimes.md)。
- 不在自旋锁、页缓存全局锁或设备队列锁内做可能 fault 的用户复制。

## `openat/read/write/close` 链

```mermaid
flowchart TD
    A[sys_openat] --> B[复制路径 + flag 校验]
    B --> C[VFS 解析 dirfd/cwd/root/symlink]
    C --> D[FsBridge resolve_route]
    D --> E{对象类型}
    E -->|普通文件| F[PagedFileHandle + page cache]
    E -->|目录| G[DirHandle]
    E -->|设备/pipe/socket| H[专用 VfsIoHandle]
    F --> I[PerTaskFdRegistry 安装 fd]
    G --> I
    H --> I
    I --> J[持有 OFD 租约，锁外复制用户缓冲区]
    J --> K[sys_close: 移除槽位]
    K --> L[最后引用 close/writeback/release]
```

`fd` 是当前描述符表中的槽号。打开文件描述持有实际句柄及共享的 offset 和 status flags。
`dup` 和 fork 应共享打开描述，但 `FD_CLOEXEC` 是 descriptor flag，必须按槽位独立。路径路由属于
VFS，inode/磁盘写入属于 FS，Linux open flag 和 errno 属于 syscall。

## `mmap`、缺页、共享写回与销毁

[`sys/mem/mmap.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/mem/mmap.rs)
负责 Linux 参数和 VFS 文件句柄；MM 负责 VMA/PTE/帧。

```mermaid
sequenceDiagram
    participant S as sys_mmap
    participant V as VFS handle
    participant M as MmapOps
    participant P as Page fault
    participant A as Frame allocator

    S->>S: 检查 len/offset/flags/prot/fd access mode
    S->>V: duplicate handle + metadata/content identity
    S->>M: mmap_file_lazy/shared 或 anonymous
    M-->>S: 用户 VA
    P->>M: handle_page_fault(va, access)
    M->>A: 分配零页/页表页，或取得共享只读页引用
    M->>V: loader.load_page(file_offset)
    M-->>P: 安装 PTE 并 flush TLB
    Note over M,V: munmap 或空间销毁时写回 MAP_SHARED 脏页
    M->>V: writeback，不隐式执行全文件系统 fsync
    M->>A: 按页面所有权/引用计数释放
```

[公共 ELF 装载器](../../os/components/wateros-mm/mm-impl/common/src/elf/) 同时服务初始进程和 exec。
`executable.rs` 检查文件头，脚本首字节必须是 `#!`，解释器后剩余文本按一个可选参数传入。
`interpreter.rs` 按 `PT_INTERP` 请求的路径处理动态装载器，找不到时先检查初始根上的链接和所选卷。
`segments.rs` 和 `loader.rs` 处理 `PT_LOAD`，同页多段需要核对每段的文件偏移、有效字节、BSS 和合并权限。
回归同时选择 `mm` 和 `compat`，不能靠修改内核中的比赛程序路径绕过缺失文件。

地址空间使用一个由 `BTreeMap` 索引、有序且无重叠的 `VmaSet` 统一描述匿名、文件、堆、栈、
SysV SHM 和设备区间；PTE 只表示页面是否驻留及硬件/COW 状态。该结构是 Maple Tree 思路的轻量范围索引，
不是完整 Linux Maple Tree 或经典线段树。SHM/设备页不属于普通帧分配器；private/shared 的 fork/destroy
引用规则不同。新增 VMA 属性或 backing 必须同时审计 fault、fork、mprotect、munmap、mremap、
地址空间 destroy、用户访问与 `/proc/<pid>/maps` 快照，禁止再增加平行区间表。

## fork、clone、exec、exit、reap 生命周期

这条链是最常见的资源泄漏来源。主要编排在
[`sys/task/clone.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/clone.rs)、
[`execve.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/execve.rs) 和
[`wait.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/wait.rs)。

- `create_child` 通过 [PendingChild](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/resources.rs) 管理继承、失败回滚和发布。普通 fork 复制 FD 槽，共享打开对象。`CLONE_FILES` 共享整个表。
- `execve_current` 更新映像。PCB 的 `AddressSpaceOwner` 最后释放时清 SHM attachment、销毁地址空间。共享旧空间的进程可以继续运行。
- `finish_exit` 先清运行绑定再登记退出，最后一个线程通知父进程。`wait4` 和 `waitid` 通过 `reap_waited_child` 消费退出记录，`WNOWAIT` 只观察。
- 资源身份、`CLONE_*`、凭证、信号、`SEM_UNDO` 和锁顺序统一查[资源归属表](data-structure-lifetimes.md)。

## SMP 和锁的通用规则

- 修改 PTE/VMA 后使用 MM 提供的 `with_user_aspace_mut_and_flush*`，不要手写本地 fence 代替远端 shootdown。
- 中断上下文不能等待普通任务事件；会睡眠的操作必须确认当前在 task 上下文。
- 对象锁内检查状态后先解锁，再通过等待接口在调度临界区复查并登记，醒后重新检查。唤醒方同样先解对象锁。
- 不要在全局 registry 锁内调用未知后端、用户复制、块 I/O 或调度睡眠。
- 每个组件 README 中记录的锁序优先于凭直觉调整；新增跨组件锁嵌套时必须写入文档。

## 架构相关修改清单

优先查 [MM 公共机制](../../os/components/wateros-mm/mm-impl/common/src/)。ELF、VMA、fault、用户复制和地址空间生命周期共享实现，页表编码和硬件失效由 `impl-sv39` 与 `impl-loongarch64` 提供。跨架构核对以下操作。

- 页表遍历、PTE flag、VMA resident 页面回收；
- ASID 分配和 TLB shootdown；
- trap frame 新字段、用户寄存器 ABI、信号上下文；
- 用户地址空间 token 的激活/切换；
- ELF 架构辅助信息和平台入口。

普通 Linux generic64 syscall handler、VFS、FS、task 机制原则上不按 ISA 分叉。若通用 handler 出现
`cfg(target_arch)`，先确认差异是否应该下沉到 platform/MM API。
