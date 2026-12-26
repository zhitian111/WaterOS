# MM API v0 开发手册

[MM 总览](../../README.md) · [离线开发手册](../../../../../docs/offline-development/README.md)

本 crate 是物理内存、地址空间实现与 task/syscall 之间的稳定契约层。它只描述“地址、权限、映射和用户访问应当具有什么语义”，不编码 Sv39/LoongArch64 PTE，也不持有 VFS 文件或 Linux errno。新增跨架构内存能力时，优先在这里定义最小 trait/数据结构，再分别实现两个架构。

## 文件与职责

| 文件 | 主要类型 | 修改场景 |
| --- | --- | --- |
| `addr.rs` | `VirtAddr`、`PhysAddr`、`VirtPageNum`、`PhysPageNum` | 地址换算、4 KiB 页对齐和页号索引。 |
| `perm.rs`、`flags.rs` | `PagePerm`、`MapFlags` | 页权限和 mmap 行为标志；不要直接放架构 PTE 位。 |
| `address_space.rs` | `AddressSpaceId`、`AddressSpaceOps` | 单页 map/unmap/translate 等最小页表操作。 |
| `mmap.rs` | `MmapRequest`、`MmapKind`、`MmapOps`、`DemandPageLoader` | 匿名/文件/设备/外部页映射、fault、`mprotect`、`mremap`、`msync`。 |
| `brk.rs` | `BrkRegion`、`HeapBrk` | 进程堆边界和扩缩容契约。 |
| `user_access.rs` | `UserMemoryOps`、`UserCopyProgress`、`FutexMappingIdentity` | 跨页拷贝、用户原子操作和 futex 身份。 |
| `user_aspace_lifecycle.rs` | drop、CPU enter/leave 钩子 | task 不依赖具体 MM 实现即可管理地址空间。 |
| `user_mapping.rs` | `UserMappingSnapshot` | `/proc` 等只读观察者取得映射快照。 |
| `elf_user_stack.rs`、`executable.rs` | ELF 初始栈、shebang/ELF 判别 | exec 装载前的架构无关规则。 |
| `kernel_bringup.rs`、`kernel_satp.rs` | 启动错误与内核页表 token | 内核 MM 启动和 AP 激活边界。 |

## 必须保持的契约

- 页大小固定为 `PAGE_SIZE = 4096`。页区间使用半开形式 `[start, end)`；字节长度先检查加法溢出，再用 `floor_page`/`ceil_page` 对齐。
- `MmapRequest.len`、文件 `offset` 和 `mremap` 大小均为字节，不是页数。
- `FIXED` 在成功时替换目标，返回错误时保留原 VMA、PTE 和帧引用。`FIXED_NOREPLACE` 拒绝已有映射。
  SysV SHM 通过 [MM 预留与提交](../../mm-impl/common/README.md#固定地址替换)协调额外登记。
- `PteChange::Changed` 只表示驻留叶 PTE 发生变化；只更新 lazy VMA 元数据应返回 `None`，避免无意义的 TLB shootdown。
- `DemandPageLoader::load_shared_page` 返回的 PPN 已为调用者持有一个引用；PTE 安装失败时实现必须释放该引用。
- `DeviceMapping` 的页归驱动所有，VMA 只持有 `lease` 保活。`munmap`/destroy 只能删 PTE，不能回收到普通帧池。
- `mmap_external`/`munmap_external` 用于 SysV SHM 等外部所有者。实现只安装/删除 PTE，
  fork 与销毁不得增减通用 frame 引用；解除前还必须验证整段确属 external VMA。
- `UserCopyProgress.completed` 是错误发生前已完成的精确前缀，不能在跨页失败后简单返回零。
- futex 的共享身份必须稳定；私有或可能 COW 的映射返回 `Private`，不能把会变化的物理页号当共享 key。

## 典型调用链

```text
sys_mmap
  -> 将 Linux prot/flags/fd 转成 MmapRequest + DemandPageLoader
  -> 当前 task 取得 user_aspace_ptr
  -> with_user_aspace_mut_and_flush...
  -> MmapOps::{mmap_file_lazy,mmap_file_shared,mmap_device,mmap}
  -> VMA/PTE 改动
  -> 按 PteChange 做本地及远端 TLB 失效
```

```text
task context switch / exec
  -> 锁内登记新句柄的 CPU 活动位，暂存旧句柄
  -> 完成切栈或 exec 更新，在调度锁外通知旧句柄 leave

最后一份进程所有权释放
  -> drop_user_aspace_on_task_exit(handle)
  -> destroy 拒绝新访问，活动 CPU 全部离开后摘表
  -> 写者完成 TLB 通知，读者退出访问闭包
  -> release_address_space_attachments 后写回共享映射、释放普通映射页和页表
  -> 确认历史 CPU 已失效，归还 ASID
```

用户任务运行前由 `kernel_mm::init` 安装钩子。未注册时生命周期通知为空操作。
`user_aspace_ptr` 是 [MM 句柄](../../mm-impl/common/README.md#地址空间句柄的生命周期)，
快照不保活，失效后不得再用于启动新任务。

## 新增内存 syscall 的落地模板

以增加一个修改映射属性的 syscall 为例：

1. 判断该能力是否需要新的跨架构语义；需要时在 `MmapOps` 添加返回 `MmResult` 的方法，不在 API 层返回 `-errno`。
2. 明确输入单位、对齐、空区间、溢出、部分成功和 PTE 是否变化。
3. 在 `impl-sv39` 与 `impl-loongarch64` 同时实现；公共 VMA 算法放到 `mm-impl/common`。
4. syscall 层只负责 ABI 转换、fd/文件所有权和 `MmError -> errno`。
5. 所有修改驻留 PTE 的入口经 `with_user_aspace_mut_and_flush*`；不能在 syscall 里直接取得页表锁后绕过 flush。
6. 为未驻留 VMA、已驻留 PTE、跨页、权限失败、SMP 和退出回收分别补测试。

## 回归检查

- `cargo check` 必须覆盖 `impl-sv39` 和 `impl-loongarch64` 两条 feature 链。
- 地址/权限等纯契约运行 `mm_api::test()`。
- 新 trait 方法应有两个真实架构实现，搜索 trait 名确认没有遗漏 dummy/测试实现。
- mmap 修改至少验证匿名、私有文件、共享文件、设备、外部页五种所有权路径。
- 错误路径检查新分配帧、共享页引用、loader 和 lease 是否全部回滚。
- 在 SMP 压力下观察 `[tlb]` 超时和地址空间销毁后的 stale handle；单核通过不能替代该项。

## 脚本接口

使用 `parse_shebang_line` 解析首行。文件必须从 `#!` 开始，解释器后的剩余文本作为一个可选参数。
`build_interpreted_argv` 依次放入解释器名、可选参数、脚本名和原 `argv[1..]`。脚本路径不参与解释器选择。
旧镜像映射和文本回退 API 的迁移见[第六阶段](../../../../../docs/tasks/kernel-design/06-compatibility.md)。
