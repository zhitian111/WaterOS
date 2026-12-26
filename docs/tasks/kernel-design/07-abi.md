# 第七阶段 · 系统调用分发与用户 ABI

[阶段索引](README.md) · [syscall 总览](../../../os/components/wateros-syscall/README.md) · [新增系统调用](../../offline-development/adding-a-syscall.md)

## 入口和编号

原分发器把普通与特殊签名分别注册到两个数组。重复编号可能覆盖先前的处理函数，
或被先查询的表截获。实际发现 `SETTIMEOFDAY` 和 `SETRLIMIT` 同为 164，
注册顺序导致 `sys_settimeofday` 被覆盖。现在 `SETTIMEOFDAY` 为 170，`SETRLIMIT`
保留 164。第三阶段已经将 `UNSHARE` 改为 97。

[调用号](../../../os/components/wateros-syscall/syscall-api/api-v0/src/number.rs)
以 Linux 宏名为准。对外发布过的 v0 名称通过 `pub use` 保留，例如 trap 使用的
`EXEC` 仍指向 `EXECVE`。旧名不再持有数字。[分发器](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/syscall_nr_dispatch.rs)
把无参调用、exit、brk 及 RISC-V 专用调用适配为统一签名，再写入同一张静态表。
同一槽位被注册两次会在常量求值时失败。未登记和越界调用返回 ENOSYS。
可重启性仍由 `is_restartable_syscall_nr` 单独判断，避免重放已经提交的操作。

## 迁移位置

| 原先的维护方式 | 当前入口和约定 |
| --- | --- |
| 多处通过裸指针把任意 `Copy` 类型转成字节，读取用 `MaybeUninit` | `user_copy/value.rs` 用已初始化的值和可失败分配的数组。结构读取要求 `FromBytes + IntoBytes`，输出要求 `IntoBytes + Immutable`。长度不足返回 EFAULT |
| 每个时间接口各自定义结构和换算 | `user_copy/abi.rs` 统一 timespec、timeval 和非负时长校验，`sys/time/interval.rs` 为 timerfd 和 POSIX timer 校验 itimerspec 的两个分量 |
| 文件和消息接口分别声明 iovec | `UserIoVec` 统一 LP64 布局，保留每个接口的条数、总长度与部分 I/O 规则 |
| waitid 每种状态都把含隐式填充的临时结构复制到 payload | 与信号共用 `UserSigInfo`，先清零，再按事件写入 pid、状态或信号来源 |
| 三套 SysV 权限结构、七套 IPv4 地址布局 | `sys/ipc/abi.rs` 统一 ipc64_perm，`sys/net/address.rs` 统一 sockaddr_in。截断只影响输出前缀，回写完整地址长度 |
| 用户路径按块读取失败后逐字节重试 | `user_copy/path.rs` 每次最多读 64 字节，且止于当前页尾。遇 NUL 不碰下一页，短读不会被零初始化误判成终止符 |
| `brk` 没有地址空间时使用全局假堆顶 | `sys/mem/brk.rs` 只通过 MM 维护进程堆。没有句柄返回 ENOSYS，已有堆的区间变更被拒绝时返回旧值 |
| mmap 类型位和保护位分别在多个位置做截断、转换和检查 | `sys/mem/flags.rs` 统一 mmap 和 mprotect 解码。严格共享类型单独处理，保留兼容位清单，拒绝未知保护位 |

结构体的 `repr(C)` 只指定布局规则。显式补齐并初始化 timex、sysinfo、framebuffer、
信号帧和消息队列结果的对齐空隙，使用已有的 `zerocopy` 派生宏在编译期检查位模式和填充。
VFS 的 Flock 只在内核中使用，syscall 边界转换为独立的 UserFlock。
任何 ABI 结构读入成功后仍要验证字段含义，例如时间字段与 `utimensat` 的特殊值。
用户写入错误可能已有前缀写入，流式 I/O 继续依据 `copy_to_user_progress` 提交实际字节。

## 回归记录

从 `os/` 检查了 240 个有数字的调用号，无重复。RISC-V 头文件的 237 个同名十进制宏、
LoongArch 的 235 个全部吻合。RISC-V flush_icache 展开为 244 + 15。
两份头都未提供旧 renameat 宏，RISC-V musl 缺 hwprobe，LoongArch 缺 getrlimit、
setrlimit 与两项 RISC-V 专用调用。这些项不计入同名宏匹配数。

```sh
printf '#include <sys/syscall.h>\n' | ../user/build/toolchains/rv/bin/riscv64-buildroot-linux-musl-gcc -march=rv64gc -mabi=lp64d -dM -E -
printf '#include <sys/syscall.h>\n' | loongarch64-unknown-linux-gnu-gcc -mabi=lp64d -dM -E -
cargo test --offline --manifest-path components/wateros-syscall/Cargo.toml -p wateros-syscall-api-v0 --lib
cargo check --offline --release --target riscv64gc-unknown-none-elf --no-default-features --features qemu-riscv64-opensbi,heap-tlsf
cargo check --offline --release --target loongarch64-unknown-none --no-default-features --features qemu-loongarch64-virt,heap-tlsf
```

API 的 4 项测试和双架构 release 检查通过。在临时副本里把 SETTIMEOFDAY 改回 164，
编译按预期在 SETRLIMIT 注册处报 E0080，确认重复号无法覆盖旧处理函数。
现有 ELF 调用分析工具识别 240 个编号和 232 个已登记槽位，包含 164 与 170。两端还通过了额外开启
`self_test,user-graphics,stall-debug` 的开发配置检查，覆盖用户拷贝诊断分支。
宿主机临时测试 crate 直接加载 `user_copy/{abi,path}.rs` 和 `sys/mem/flags.rs`，
使用真实的 syscall 与 MM API 类型，10 项测试均通过。

[用户态 ABI 回归](../../../os/scripts/testing/kernel_design/abi.c) 在两个 QEMU 目标均运行通过。覆盖跨页时间结构、页末路径、非法用户地址、时间单位、原始
settimeofday 与 setrlimit 分发、向量 I/O、截断的 IPv4 地址和 waitid 状态。
LoongArch 的 setrlimit 测试显式调用 WaterOS 保留的 164 号兼容入口。
两个架构的联合回归也通过了 compat、credentials、fd、ipc、lifecycle 和 mm。
可用以下命令单独重跑 ABI 用例。

```sh
python3 scripts/testing/kernel_design_smoke.py --arch rv --case abi
python3 scripts/testing/kernel_design_smoke.py --arch la --case abi
```

## 进程调用限制

旧的私有 `seccomp(0x100, 0, ...)` 操作保留进程级语义。它将一个不可撤销的标志写入 PCB。
普通调用在统一分发入口按编号判断，允许 read、write 和 exit。信号返回仍由 trap 单独处理。
被拒绝的操作返回 `-ENOSYS`。旧的 `0x101` 路径只打印参数，从未安装列表，现在直接返回
`-EOPNOTSUPP`。其它未知操作和不支持的 flags 返回 `-EINVAL`。这里没有实现 Linux seccomp
过滤器。`abi.c` 只在子进程测试这组 WaterOS 扩展，宿主验证仅适用于其中的通用 ABI 测例。

去掉 task API 中没有一致语义的 `SecompMode`、`SeccompWhitlist`、两个操作号及快照中相互独立的
`sys_white_list` 与 `is_sec_mode`。原调用者在设置模式与列表之间可以观察到半更新状态。
现在通过 `enable_strict_syscalls` 原子设置，使用 `current_strict_syscalls` 读取。

运行结果覆盖这些探针，未穷举所有系统调用、设备 ioctl、时钟设置成功路径或异常信号帧。
