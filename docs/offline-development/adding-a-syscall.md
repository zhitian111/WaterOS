# 添加或补全一个系统调用

本章给出 WaterOS 当前 generic64 ABI 的完整落地路径。不要只添加 `sys_xxx` 函数：调用号、导出、
分发表、用户内存、生命周期、回归缺一项都可能让实现“能编译但不可用”。

## 修改点总览

```text
用户 ABI 调用号
  components/wateros-syscall/syscall-api/api-v0/src/number.rs
        ↓
领域 handler 与辅助结构
  components/wateros-syscall/syscall-impl/impl-kernel/src/sys/<domain>/*.rs
        ↓
领域 mod.rs 的 pub(crate) use
        ↓
syscall_nr_dispatch.rs 的稠密表
        ↓
必要的 MM/VFS/task/IPC/network 状态实现
        ↓
self_test / 用户态 smoke / QEMU workload
```

## 第一步　确认 ABI 和参数

记录以下信息：

- asm-generic64 调用号；RISC-V64 与 LoongArch64 在本项目中共用该编号集合。
- 每个参数的宽度、有符号性、指针方向和零长度语义。
- 结构体的 `repr(C)` 布局、对齐、保留字段和 32/64 位时间版本。
- flag 的已知位、互斥组合以及未知位应返回的 errno。
- 成功返回值、部分成功、阻塞/非阻塞、信号中断与 restart 语义。

调用号定义在
[`number.rs`](../../os/components/wateros-syscall/syscall-api/api-v0/src/number.rs)。若常量已存在，不要
重复定义。对照两架构工具链头文件时核对规范名和调用约定，如 `UNSHARE=97`、`SETRLIMIT=164`、`SETTIMEOFDAY=170`。架构专用调用按平台选择 handler。`SELECT = usize::MAX` 这类值表示 generic64 没有独立编号，不能放进稠密分发表。

## 第二步：选择领域和状态所有者

| syscall 类别 | handler 目录 | 真正状态通常位于 |
| --- | --- | --- |
| 文件、fd、路径、xattr | `sys/fs` | VFS/FS |
| clone/exec/wait/sched | `sys/task` | task，附带 MM/VFS/IPC/cred 生命周期 |
| mmap/brk/mlock | `sys/mem` | MM，文件映射还依赖 VFS |
| futex/signal/SysV IPC | `sys/ipc` | IPC + task/MM |
| socket | `sys/net` | network 或 syscall 的 AF_UNIX 状态 |
| poll/epoll | `sys/poll` | `poll_engine.rs`、fd handle readiness |
| clock/timer | `sys/time` | platform timer、task/signal timer 状态 |
| uid/gid/capability | `sys/cred` | cred registry |

handler 只做 ABI 解码、校验、用户复制、领域调用和 errno 映射。跨调用长期存在的 map、queue、counter
不应以新的 syscall 层全局变量临时保存，除非该机制本来就由 syscall 组合层拥有。

## 第三步：实现统一签名

普通 handler 使用：

```rust
pub(crate) fn sys_example(args: SyscallArgs) -> UserRet {
    let first = args.arg(0);
    let user_ptr = args.arg(1);

    if first > EXAMPLE_MAX {
        return UserRet::from_error(ErrNo::EINVAL);
    }

    match backend_operation(first) {
        Ok(value) => UserRet::from_success(value),
        Err(error) => UserRet::from_error(example_error_to_errno(error)),
    }
}
```

规则：

- `ErrNo` 在内核内部保持正数，只在 `UserRet::from_error` 编码为负数。
- 不要对用户传入的长度直接 `vec![0; len]`；使用 `fallible_buf` 或 `try_reserve`，并设置 ABI 上限。
- 所有加法、乘法、页对齐、offset 转换使用 `checked_*`/`try_from`。
- 未知 flag 默认 `EINVAL` 或 ABI 指定错误；不能静默接受可能改变语义的位。
- 不支持的改变状态功能返回 `ENOSYS/EOPNOTSUPP`，不要返回成功。

## 用户指针模板

### 固定结构输入

先定义内核可验证的 ABI 结构：

```rust
#[repr(C)]
#[derive(Clone, Copy, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
struct UserExample {
    value: u64,
    flags: u32,
    reserved: u32,
}
```

调用 `copy_from_user_struct::<UserExample>(ptr)` 时，`FromBytes` 要求任意输入位模式都能形成合法值。
`IntoBytes` 排除隐式填充，`Immutable` 允许借用共享字节视图。将布尔、枚举和用户指针编码为
定宽整数，在拷贝完成后再校验。显式初始化所有保留字段，并对 ABI 的大小和关键偏移添加常量断言。
共享时间、iovec 和信号结构见 [user_copy/abi.rs](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/user_copy/abi.rs)。
[value.rs](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/user_copy/value.rs) 对输入要求 `FromBytes + IntoBytes`，对输出要求 `IntoBytes + Immutable`，并检查完整长度。

拷贝后检查以下条件。

- 指针为零时该 syscall 是 `EFAULT`、查询模式还是合法空值；
- `reserved` 是否必须为零；
- 用户在复制后修改原内存不会影响已经校验的内核快照。

### 可变数组输入

```text
检查 count 上限
  -> checked_mul(count, size_of::<T>())
  -> 可失败分配内核缓冲
  -> copy_from_user_array 完整导入
  -> 逐元素校验
  -> 执行操作
```

不要边持 registry 锁边逐元素复制。否则用户缺页可能进入 MM、调度或文件 I/O，形成锁序反转。

### 输出和部分结果

固定结构先构造完整内核值，再 `copy_to_user_struct`。流式读取用 `copy_to_user_progress` 区分已复制前缀和错误，
仅消费成功部分。用户内存写入本身没有事务保证。wait 等先提交后拷贝的调用需单独注明失败语义。

## 第四步：领域错误只转换一次

已有集中转换函数：

- [`vfs_util.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/vfs_util.rs)：`VfsError -> ErrNo`；
- [`mm_util.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/mm_util.rs)：`MmError -> ErrNo`；
- socket、futex、SHM 等在各领域文件内有专用映射。

不要先把底层错误编码为负数，再交给 `UserRet::from_error`。也不要把所有错误统一成 `EINVAL`；测试通常
依赖 `EBADF/EFAULT/EACCES/ENOMEM/EAGAIN/EINTR` 的区别。

## 第五步：导出和登记

1. 在领域 `mod.rs` 声明模块并 `pub(crate) use` handler。
2. 在
   [`syscall_nr_dispatch.rs`](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/syscall_nr_dispatch.rs)
   的 `arg_syscalls!` 中加入 `api_v0::NUMBER => sys::sys_example`。
3. 若 handler 没有标准签名，在注册处适配成 `fn(SyscallArgs) -> UserRet`。编译期检查禁止不同 handler 占用同一调用号。
4. 如果 syscall 可在 `EINTR` 后自动重启，更新同文件的 `is_restartable_syscall_nr`并验证信号语义。

分发表大小当前是 `EPOLL_PWAIT2 + 1`。添加更大的合法调用号时，必须同步扩大上界，否则数组常量
初始化会越界或运行时永远落入 `ENOSYS`。

## 现有实例：`getcpu`

`getcpu(cpu_ptr, node_ptr, unused)` 展示了一个简单但完整的输出型 syscall：

1. 调用号 `GETCPU` 在 `number.rs`；
2. handler 位于 task/scheduler 领域；
3. 从 platform/task 获取当前逻辑 CPU；
4. 非零输出指针分别复制 `u32`，坏地址返回 `EFAULT`；
5. NUMA node 在当前非 NUMA QEMU 平台返回定义好的退化值；
6. `syscall_nr_dispatch.rs` 明确登记。

沿这条链阅读比复制某个 stub 更安全。若新功能需要长期状态，`getcpu` 不再是合适模板，应选择与
资源类型相近的已有实现，例如 fd 型看 `eventfd2/timerfd_create`，阻塞型看 pipe/futex，路径型看
`openat/readlinkat`。

## fd 型 syscall 的额外清单

创建新 fd 资源时至少回答：

- `VfsResourceKind` 是什么，poll readiness 如何计算；
- `read/write/ioctl/close/duplicate` 哪些操作有效；
- `O_NONBLOCK` 和 `O_CLOEXEC` 分别存在哪里；
- fork 后共享什么，exec 关闭什么，最后一个引用如何释放；
- 用户复制失败是否会消费资源状态；
- 达到 `RLIMIT_NOFILE` 或分配失败时，已创建对象如何回滚。

`FD_CLOEXEC` 属于 fd 槽位；`O_NONBLOCK/O_APPEND` 通常属于共享打开描述。混淆二者会导致 dup/fork
行为不符合预期。

## 阻塞型 syscall 的额外清单

典型协议：

```mermaid
flowchart TD
    A[持状态锁检查条件] --> B{现在可完成?}
    B -->|是| C[修改状态并返回]
    B -->|否| D{NONBLOCK?}
    D -->|是| E[EAGAIN]
    D -->|否| F[获取序号并释放状态锁]
    F --> G[在调度临界区复查并登记等待]
    G --> H[task sleep / timeout]
    H --> I[唤醒后重新检查条件]
    I --> A
```

必须覆盖正常 wake、超时、signal `EINTR`、对象关闭/删除和伪唤醒。只在睡眠前检查一次条件会产生
lost wakeup；持对象锁进入 scheduler 则可能死锁。

## 生命周期型 syscall 的额外清单

沿 [sys/task/resources.rs](../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/resources.rs)
检查 `PendingChild::inherit`、发布前回滚、`exec`、`exit` 与 `reap`。先填[资源归属表](data-structure-lifetimes.md)，
再决定新增状态依附任务、进程、共享表、地址空间还是 OFD。epoll 和 Unix socket 随 OFD 持有，
不能为 fd 号再建任务索引。SHM 登记归地址空间，`SEM_UNDO` 归撤销组。
退出时解绑运行资源，wait 消费时释放剩余退出状态。

## 验证清单

### 编译与静态检查

```bash
make check ARCH=rv PROFILE=pre
python3 scripts/testing/host_tests.py --case abi --case syscall
make check ARCH=la PROFILE=final
git diff --check
```

### 用户态最小测试

测试程序至少包含：

- 一条成功路径；
- 每个关键非法 flag；
- 空指针、跨页坏指针、零长度和最大允许长度；
- 资源耗尽与关闭后操作；
- 阻塞、非阻塞、timeout 和 signal interrupt；
- fork/exec/exit 后状态与资源计数。

不要只依赖 libc wrapper。必要时用内联汇编或 `syscall(2)` 直接发出编号，打印原始返回值和 errno。
先参考 [abi.c](../../os/scripts/testing/kernel_design/abi.c)。从 `os/` 运行 `make test-qemu ARCH=rv SMP=2 CASE=abi` 和对应的 `ARCH=la`。

### QEMU 回归层级

1. `MODE=shell` 运行单个最小程序；
2. 对资源型 syscall 连续运行两轮并比较 `/proc/meminfo`、fd/任务计数；
3. 运行相关 LTP case；
4. 运行所在测试组；
5. 最后运行 `make run ARCH=<arch> PROFILE=<profile>`，用包含该用例的评测镜像核对自动队列。

任何层级出现 panic、OOM、地址空间销毁告警或资源单调下降，都不能用“用例退出码 0”判定通过。

