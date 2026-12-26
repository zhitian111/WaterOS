# 从用户态验证内核接口

[阶段记录](../tasks/kernel-design/README.md) · [测试入口](../../os/scripts/testing/kernel_design_smoke.py) · [用例源码](../../os/scripts/testing/kernel_design/)

在 `os/` 执行。需要对应架构的 QEMU、内核构建工具、`mke2fs` 和 [用户空间交叉编译器](../../user/README.md)，包括静态 libc。

```sh
python3 scripts/testing/kernel_design_smoke.py --arch rv
python3 scripts/testing/kernel_design_smoke.py --arch la --case fd --smp 2
```

默认构建 auto 内核。脚本将交叉编译的用例写入一次性 ext4 镜像，通过 initramfs 启动并执行队列。
每个程序必须正常返回 0。脚本逐项核对串口标记、退出码和关机，发生 panic 或超时会打印串口记录。
临时盘始终使用快照，运行后清理。`--timeout` 指定从启动到关机的秒数，默认 60。
只有在内核与内嵌归档均已更新时才使用 `--no-build`。

在用例目录放置独立的 `.c` 文件即可增加检查。用 `--case` 选择一个文件名去掉扩展名后的用例，可重复传入。
不指定时按文件名运行所有用例。`fd` 覆盖文件别名、Unix socket、epoll 和执行时关闭。

`lifecycle` 验证失败回滚、线程创建和 join、私有 fork、共享 VM 和信号处理器、unshare、SysV SHM 和 SEM_UNDO。
`credentials` 在子进程中验证身份变更、附加组、能力裁剪、信号量访问和资源上限。
`mm` 检查静态 ELF、跨页复制、COW、共享映射、页保护、驻留和丢弃。
`compat` 额外使用工具链动态库，RISC-V 使用 musl 的 `libc.so`，LoongArch 使用 GNU 的 `libc.so.6` 和
`ld-linux-loongarch-lp64d.so.1`。它检查解释器链接、直接调用调度接口、脚本参数和真实测试输入。

`abi` 验证编号分发、时间结构、页末路径、向量 I/O、地址截断、waitid 和 WaterOS 私有调用限制。
`ipc` 验证可打断等待、超时、通知与边沿交付。定位异常可查阅
[等待与唤醒](../tasks/kernel-design/07-ipc.md) 和 [系统调用 ABI](../tasks/kernel-design/07-abi.md)。

`net` 通过 QEMU user 网络访问宿主回环地址。测试时在 `127.0.0.1` 绑定一个动态 UDP 端口，
只响应这次生成的校验串。guest 向 `10.0.2.2` 发送该串并验证来源、长度和内容。
宿主检查确实发生了收发。无需开启端口转发，也不访问外网。单次等待 2 秒，最多发送 4 次。
可用 `python3 scripts/testing/kernel_design_smoke.py --arch rv --case net` 单独验证。
