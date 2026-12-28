# 从用户态验证内核接口

[wos](../tools/wos.md) · [阶段记录](../tasks/kernel-design/README.md) · [测试入口](../../os/scripts/testing/kernel_design_smoke.py) · [用例源码](../../os/scripts/testing/kernel_design/)

在仓库根目录执行。需要对应架构的 QEMU、内核构建工具、`mke2fs` 和 [用户空间交叉编译器](../../user/README.md#工具链)，包括静态 libc。

```sh
./wos --no-local test qemu --board qemu-rv --smp 2
./wos --no-local test qemu --board qemu-la --smp 2 --case fd --case ipc
```

`--case` 可重复指定，省略时运行下表八组。`wos` 为客体回归单独构建 auto 内核，
将 `out/<board>/<配置摘要>/test/wateros` 通过 `--kernel` 传给脚本。
脚本将交叉编译的用例写入一次性 ext4 镜像，通过 initramfs 启动并执行队列。
每个程序必须正常返回 0。脚本逐项核对串口标记、退出码和关机，发生 panic 或超时会打印串口记录。
临时盘始终使用快照，运行后清理。

需要调整单次启动到关机的超时（默认 60 秒）时，在 `os/` 直接调用
`python3 scripts/testing/kernel_design_smoke.py --arch rv --case fd --timeout 120`。
该脚本和[启动回归](initramfs.md)的脚本都直接调用 [qemu_run.py](../../os/scripts/run/qemu_run.py) 启动。
默认先执行 `make build`，传 `--kernel` 指定匹配架构的 auto ELF 时跳过构建。
仅接口回归支持 `--no-build` 复用 Make 已生成的内核。
复用前需确认内核和内嵌归档均已更新。

在用例目录放置独立的 `.c` 文件，并在下表补一行。文档检查会对照文件名检查用例覆盖。
保留能复现旧问题的断言，优先同时验证出错时的返回值及下一次操作。

## 按旧故障选择回归

| 用例 | 旧症状或容易遗漏的边界 | 核心断言与定位入口 |
| --- | --- | --- |
| [`abi`](../../os/scripts/testing/kernel_design/abi.c) | syscall 参数跨页、向量偏移拆分、waitid 结构布局 | 返回正确 errno 和实际字节数，见[编号与 ABI](../tasks/kernel-design/07-abi.md) |
| [`compat`](../../os/scripts/testing/kernel_design/compat.c) | 解释器缺失却通过内核路径特判继续运行 | 检查脚本参数、真实输入、正常与缺失解释器，见[用户空间兼容](../tasks/kernel-design/06-compatibility.md) |
| [`credentials`](../../os/scripts/testing/kernel_design/credentials.c) | 改身份后仍能使用已经丢弃的权限 | 子进程核对身份、附加组、能力及 IPC 访问，见[凭证](../tasks/kernel-design/04-credentials.md) |
| [`fd`](../../os/scripts/testing/kernel_design/fd.c) | fd 复用后旧 epoll 观察项指向新对象，dup 后偏移分裂 | 验证旧别名、定位写、截断、执行时关闭、Unix 端点与错误回滚，见[文件对象](../tasks/kernel-design/02-vfs.md) |
| [`ipc`](../../os/scripts/testing/kernel_design/ipc.c) | 重复信号覆盖首个发送者，signalfd 坏指针读取丢失来源 | EFAULT 后重读首个 PID，下一条独立交付。另查超时、信号与边沿通知，见[等待规则](../tasks/kernel-design/07-ipc.md) |
| [`lifecycle`](../../os/scripts/testing/kernel_design/lifecycle.c) | 跨 CPU 恢复沿用旧 CPU，高优先级父进程等待时子进程无法完成退出 | 验证 FIFO 迁移、竞争回收、WNOHANG 清空旧 PID、fork 失败、共享 VM、SHM 和 SEM_UNDO，见[进程管理](../tasks/kernel-design/03-lifecycle.md) |
| [`mm`](../../os/scripts/testing/kernel_design/mm.c) | 跨页部分成功、内核写 COW 后远端 CPU 读到旧帧 | 检查 ELF、页保护、驻留、丢弃、共享和跨核写时复制，见[内存管理](../tasks/kernel-design/05-mm.md) |
| [`net`](../../os/scripts/testing/kernel_design/net.c) | 设备探测成功却无实际收发 | 比较 UDP 回显、对端地址和端口，再用已连接 socket 验证 write/read，见[设备发布](../tasks/kernel-design/07-drivers.md) |

`lifecycle` 的迁移和 `mm` 的远端 COW 都需要至少两个可用 CPU。
后者通过 fork 保留旧帧，让共享地址空间的观察者在另一核先读旧页。写者通过管道
`read` 触发内核拷贝。观察者两次读取之间只做原子握手，避免通过系统调用切换地址空间。
观察者必须读到新值，独立的 fork 子进程仍须读到旧值。
`compat` 额外使用工具链动态库，
RISC-V 使用 musl 的 `libc.so`，LoongArch 使用 GNU 的 `libc.so.6` 和 `ld-linux-loongarch-lp64d.so.1`。

`ipc` 还覆盖无超时的多对象等待。并发线程用 `dup2` 替换第二个 fd，同时保留旧对象的别名，
再向等待中的空 epoll 加入已就绪对象。timerfd 单独验证按下次到期时间唤醒。
`lifecycle` 让 `wait4` 和 `waitid` 竞争停止与继续事件，覆盖坏地址、重试、消息队列删除、
信号量等待计数迁移与超时。`net` 覆盖直接阻塞读和限时 `recvmmsg`。

`net` 通过 QEMU user 网络访问宿主回环地址。测试时在 `127.0.0.1` 绑定一个动态 UDP 端口，
只响应这次生成的校验串。guest 向 `10.0.2.2` 发送该串并验证来源、长度和内容。
宿主检查确实发生了收发。无需开启端口转发，也不访问外网。单次等待 2 秒，最多发送 4 次。
可用 `./wos --no-local test qemu --board qemu-rv --case net` 单独验证。
