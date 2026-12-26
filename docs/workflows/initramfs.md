# 从 initramfs 启动 WaterOS

要改比赛顺序，先看[比赛脚本](../../user/initramfs/lib/wateros/competition.sh)。
要换磁盘或挂载点，先看[挂载脚本](../../user/initramfs/etc/init.d/mount.sh)。
内核只创建一个初始用户进程，后续程序通过普通的用户态进程和挂载接口启动。

## 从无盘启动开始

下列命令在 `os/` 执行。初次构建需要 Rust 裸机 target、Python 3.11 或更新版本，
以及[用户空间工具链](../../user/README.md#工具链)。BusyBox 使用 Linux 交叉编译器。
`make -C ../user setup ARCH=rv` 和 `make -C ../user setup ARCH=la` 是两种架构的准备入口。

```sh
make run ARCH=rv SDCARD=none SMP=2
```

出现 `[init] WaterOS pid=1 mode=auto` 后应进入交互终端。运行 `cat /proc/mounts`
检查 ramfs、proc 和 sysfs，运行 `poweroff -f` 退出。把 `rv` 换成 `la` 即可使用 LoongArch。
`SDCARD=none` 明确省略块设备。传入不存在的镜像路径会报错。

## 修改脚本后快速验证

默认由 [build.rs](../../os/build.rs) 调用 [打包器](../../user/tools/initramfs.py)，把静态
BusyBox、它的命令链接和 [早期用户空间](../../user/initramfs/) 打进内核。
第一次执行完 `make build ARCH=rv` 后，可以只重打归档，复用内核。

```sh
make -C ../user initramfs ARCH=rv
make boot ARCH=rv SDCARD=none INITRD=../user/build/images/initramfs-rv.cpio
```

`make boot` 只启动所选 `ARCH` 和 `PROFILE` 已有的产物。更新 `MODE`、`SCRIPT`、
`GUEST_SHELL` 或 Cargo feature 时需用 `make run` 重新构建。两种镜像都可以在一次
启动中指定，`INITRD` 选择内存根，`SDCARD` 选择挂到 `/newroot` 的磁盘。

评测环境缺少 Linux 交叉编译器时，先在开发机用上述命令为对应架构生成归档。
用 `WATEROS_INITRAMFS_RV` 或 `WATEROS_INITRAMFS_LA` 显式选择构建时要嵌入的文件。

```sh
WATEROS_INITRAMFS_RV="$PWD/../user/build/images/initramfs-rv.cpio" make build ARCH=rv
```

此时修改源脚本后要重新打包。两个环境变量都不设置时，Cargo 跟踪脚本及 BusyBox 源码变化。
启动时显式传入的外部归档优先于内嵌版本。无效归档会在启动时报告错误并停止，
不会静默切换到内嵌版本。归档中的程序以初始进程权限执行，请使用可信来源。

## PID 1 如何选择后续程序

1. [boot_initrd.rs](../../os/src/boot_initrd.rs) 从 DTB 的 `/chosen` 读取外部归档范围。
   QEMU LoongArch 还可从 EFI 配置表取得范围。MM 在分配第一帧之前保留这些页。
2. [initramfs](../../os/src/initramfs/mod.rs) 在未公开的 ramfs 中解包，成功后一次安装根卷。
   [user_bringup_bus.rs](../../os/src/user_bringup_bus.rs) 注册 procfs 数据源并开启控制台。
   [user_init.rs](../../os/src/user_init.rs) 为 PID 1 准备凭证、挂载命名空间、cwd、环境和用户栈。
3. [`/init`](../../user/initramfs/init) 加载 [`/etc/init.sh`](../../user/initramfs/etc/init.sh)，
   挂载 proc、sysfs，并按 `WATEROS_ROOT_DEVICES` 依次尝试整盘和分区。devfs 由 VFS 提供。
   检测到设备但全部挂载失败时进入救援终端。
4. `auto` 在磁盘上找到可执行的 `/sbin/init` 时，移动 proc、sysfs 并执行 BusyBox
   `switch_root`。新根的 init 保持 PID 1。自有镜像的 [inittab](../../user/rootfs/base/etc/inittab)
   会启动 rcS 和 getty。换根后可用 `/proc/mounts` 确认 `/` 已变为 ext4。
5. 其余路径保留内存根，由 BusyBox init 通过 [inittab](../../user/initramfs/etc/inittab)
   启动[分发脚本](../../user/initramfs/lib/wateros/dispatch.sh)并回收孤儿进程。
   没有磁盘且使用 `auto` 时打开终端。比赛盘中存在的 `/glibc`、`/musl`、`/root`
   通过 bind 挂载暴露。脚本可用 `/newroot` 访问磁盘其余目录。

`MODE=shell` 进入交互终端，退出后提供救援终端。`MODE=run SCRIPT=/root/x.sh`
执行指定脚本。这两种模式遇到完整系统盘会通过 `chroot` 使用盘内解释器，跳过磁盘 init。
默认解释器为 `/bin/sh`，`GUEST_SHELL` 可覆盖它。选中 BusyBox 二进制时自动加上 `sh`。
参数通过环境传给 PID 1，内核不会解析命令字符串。2K1000LA 板级 profile 默认使用 shell。

## 接手比赛队列

| 磁盘布局 | `auto` 行为 |
| --- | --- |
| 有可执行的 `/sbin/init` | 交给该系统的 init |
| 有 `/etc/wateros/competition.sh` | 用内存根的 `/bin/sh` 执行这份自定义队列 |
| 有 `/glibc/cagent_testcode.sh` | 依次执行 glibc 的 cagent、buildstorm |
| 其他比赛盘 | 先 glibc 再 musl，各目录按文件名展开 `*_testcode.sh`。未找到脚本按失败处理 |

要复现单项，使用 `make run ARCH=rv MODE=run SCRIPT=/glibc/seccomp_testcode.sh`。
脚本位于比赛目录时会先切到该脚本的父目录，并配置相应 libc 的库路径和 LTP 工具路径。
内存根提供 `/busybox -> /bin/busybox` 和 `/lib64 -> lib`。仅挂载比赛盘时，
[挂载脚本](../../user/initramfs/etc/init.d/mount.sh) 把 `/glibc/lib/ld-linux-*.so.*` 和 `/glibc/lib/ld.so.*`
链接到 `/lib` 下的同名位置。若有 `/musl/lib/libc.so`，则按 `uname -m` 发布 musl 动态解释器名。
链接只存在于内存根。提供 `/sbin/init` 的完整系统负责自己的解释器和库布局。

队列显式调用 shell，因此没有 shebang 的队列脚本仍能执行。直接 exec 的脚本须从 `#!` 开始。
UnixBench 应在对应目录里提供真实的 `sort.src`。缺失时启动脚本提示路径，测试程序自行报告结果。
老版 LoongArch musl 若在用户态直接返回 ENOSYS，应更新用户库。内核保留调度系统调用入口。

自动队列从 `/dev/null` 读标准输入。需要交互数据时可在自定义队列里给具体程序重定向。
启动过程不再删除 LTP 测例、改写比赛盘里的 passwd 或安装命令链接。
诊断用的历史裁剪清单只供[显式副本工具](../../os/scripts/README.md#ltp-诊断副本)使用。

默认队列在首个非零退出码处停止。日志中的 `[init] program=路径 exit_code=N`
记录单项结果，`[init] workload exit_code=N` 表示整体结果，随后执行同步和关机。
QEMU 正常退出本身无法证明测试成功。使用 [operator_smoke.py](../../os/scripts/testing/operator_smoke.py)
的 `--mode run` 可以检查指定脚本的完成标记和关机。

## 回归与边界

```sh
python3 scripts/testing/initramfs_smoke.py --arch rv --smp 2
python3 scripts/testing/initramfs_smoke.py --arch la --smp 2
```

回归需要目标 QEMU、BusyBox 构建工具链和宿主 `mke2fs`。它使用临时 4 KiB 块 ext4 镜像、
快照和独立外部归档，检查 PID 1、换根、自定义队列优先级、初赛中途失败与决赛顺序。验收实际比赛脚本仍需对应镜像。
执行 `python3 scripts/testing/operator_smoke.py --arch rv --sdcard none --no-build`
可以在回归生成的 auto 内核上复测无盘终端、Ctrl-C、原始输入和救援终端。

- [newc 解析器](../../os/src/initramfs/newc.rs) 支持一个未压缩的 `070701` 归档，
  按父目录优先顺序存放 UTF-8 相对路径、普通文件、目录和符号链接，末尾为 `TRAILER!!!`。
  不支持硬链接、设备节点、拼接归档和压缩。打包器使用 root 属主和固定时间戳。
- [VFS 换根](../../os/components/wateros-vfs/README.md) 仅允许单线程 PID 1 在没有其他用户进程时
  将初始 ramfs 替换成可同步的读写 ext4 卷。此操作会释放旧根的挂载引用。
- 外部归档当前常驻保留页。为避开 QEMU RISC-V 放置外部归档的地址，QEMU RV 堆为 448 MiB。
  QEMU 11.1.4 的 LA 1 GiB 配置放不下当前 ELF，建议保留默认 8 GiB。外部归档入口仅覆盖 QEMU。
