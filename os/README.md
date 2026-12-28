<div align="center">
  <a href="../README.md">
    <img src="../docs/assert/cover.jpg" height="72" alt="山东大学" />
  </a>
  <h1>WaterOS Kernel</h1>
  <p>双架构内核工程、构建入口与开发导航</p>
  <p>
    <a href="../README.md">项目首页</a> ·
    <a href="../user/README.md">用户空间</a> ·
    <a href="../docs/tools/makefile.md">Makefile</a> ·
    <a href="./scripts/README.md">脚本工具</a> ·
    <a href="../docs/README.md">项目文档</a>
  </p>
</div>

---

`os/` 是 WaterOS 内核工程根目录，包含顶层 `wateros` crate、内核组件、构建配置、
平台链接脚本和开发工具。RISC-V64 与 LoongArch64 共用同一套内核机制，通过 Cargo
features 在编译期选择架构、平台与组件实现。`pre`/`final` 构建使用相同内核代码，auto
模式由 [`/init`](../user/initramfs/init) 在用户态挂载磁盘并选择启动方式。
详见[从 initramfs 启动 WaterOS](../docs/workflows/initramfs.md)。

设备外部中断经平台控制器、`src/device_irq.rs` 与驱动 transport ACK 接入。
网络/控制台使用事件等待，同步块设备按运行上下文选择 IRQ 等待或轮询回退；
详见[驱动 IRQ 说明](./components/wateros-driver/README.md#外部设备中断)。

[AI 维护入口](../docs/agents/README.md)按问题列出源码定义、资源归属和回归。另见[设计决策](../docs/decisions/README.md)和[维护清单](../docs/tasks/kernel-design/maintenance.md)。

## 快速开始

在 `os/` 中运行 [`../wos`](../docs/tools/wos.md) 打开菜单。下列命令按同一份
[板卡清单](../configs/platforms/) 选择内核平台、用户 ABI 和镜像格式。

```bash
../wos plan --board qemu-rv --preset minimal
../wos check --board qemu-la --no-local
../wos build disk --board vf2 --preset minimal
../wos build disk --board la2k --preset minimal
```

开发产物位于 `../out/`。需要 `os/kernel-*` 命名的兼容产物时仍用下列 Make 目标。

下面的命令均在 `os/` 目录执行。先准备 Rust 和[用户空间工具链](../user/README.md#工具链)，
构建脚本会从仓库里的 BusyBox 源码和 `user/initramfs/` 生成内嵌归档。

```bash
make help
make setup ARCH=rv
make doctor-build ARCH=rv
make test-host
make test-qemu ARCH=rv SMP=2 CASE='fd ipc'
make test-boot ARCH=rv SMP=2
make show-config ARCH=rv PROFILE=pre

make build ARCH=rv PROFILE=pre
make run ARCH=rv PROFILE=pre

make setup ARCH=la
make build ARCH=la PROFILE=pre
make run ARCH=la PROFILE=pre
```

Rust 版本和组件由 [rust-toolchain.toml](rust-toolchain.toml) 固定。`make setup-rust` 仅安装 Rust。
`make test ARCH=rv SMP=2` 串行执行上面三组测试。依赖方向检查已纳入 `make test-host`。仅宿主测试的准备见[测试工程](../docs/workflows/host-tests.md)，
完整依赖、快照策略与参数见 [Makefile 手册](../docs/tools/makefile.md)。

无盘使用 `make run ARCH=rv SDCARD=none`。修改早期脚本后，可用
`make -C ../user initramfs ARCH=rv` 和
`make boot ARCH=rv SDCARD=none INITRD=../user/build/images/initramfs-rv.cpio`
快速验证，`boot` 复用已有内核及其编译期设置。

根文件系统镜像可以使用 Makefile 的默认路径，也可以通过 `SDCARD` 覆盖：

```bash
make run ARCH=rv PROFILE=final SDCARD=/path/to/rootfs.img
```

完整参数、默认镜像和目标表见项目首页的
[`构建配置`](../README.md#构建配置)。Makefile 的参数传播、目标分层和扩展约定见
[`docs/tools/makefile.md`](../docs/tools/makefile.md)。

顶层默认选择 RISC-V QEMU 和 TLSF。直接使用 Cargo 并关闭默认项时，请为 QEMU
同时指定平台和堆，例如 `--no-default-features --features qemu-loongarch64-virt,heap-tlsf`。
平台、目标架构与堆的组合由 `build.rs` 检查。`self_test` 沿用所选分配器，并透传到 VFS 的 `api-v0/self_test`。VFS 在启动自检时创建独立 ramfs，结束后回收。
[配置迁移与验证](../docs/tasks/kernel-design/07-config.md)说明四个平台的选择及旧配置升级方式。

平台 feature 还会互斥地选择一档编译期日志上限（两个 QEMU 平台均为 `Error`）。`log` 会在编译期裁掉更详细的日志调用及参数求值，operator 模式不会在启动后
重新调整级别。

Loongson 2K1000LA 真机构建使用单独的板级目标。推荐把整盘镜像通过网线写入板载 SATA，
以后由硬盘上的 U-Boot 启动。GPT 的 FAT P1 保存 `boot.scr`、裸内核和 DTB；`boot.scr`
使用 `go kernel dtb` 进入内核。

该流程假设板端已经能进入带 `tftpboot`、`scsi`、`fatload`、`source` 和 `go` 命令的 U-Boot；
它写入的是 WaterOS 启动盘，不替换 SPI/固件中的 U-Boot 本体。

```bash
make la2k_check
make la2k_tftp LA2K_TFTP_SERVER_IP=192.168.1.2 \
  LA2K_TFTP_ROOT=./build/la2k-tftp
```

`la2k_tftp` 先用 `user/tools` 生成 `../user/build/images/wateros-la.img`，再将它按默认
32 MiB 分片、生成 `build/la2k-tftp/wateros-2k1000-flash.scr` 并以前台 `dnsmasq`
提供 TFTP。板端 U-Boot 串口执行：

```text
setenv serverip 192.168.1.2
setenv ipaddr 192.168.1.20
tftpboot 0x9000000091000000 wateros-2k1000-flash.scr
source 0x9000000091000000
```

烧录脚本会逐片下载到 `0x94000000` 并从 LBA 0 连续执行 `scsi write`，因此会覆盖
`scsi 0` 的现有分区表和数据。写入完成后，它会执行 `saveenv`，保存从 FAT P1 加载并
`source boot.scr` 的 `bootcmd`，随后立即启动。后续复位或上电不再需要 TFTP。

若只准备并检查分片与脚本，不启动服务：

```bash
make la2k_tftp_prepare
```

已有磁盘也可以手工启动：

```text
scsi reset
scsi dev 0
fatload scsi 0:1 0x9000000091000000 boot.scr
source 0x9000000091000000
```

该路径需要 LoongArch GNU objcopy、`dtc`、`mkimage`、`dnsmasq` 和 `sudo`。SATA/AHCI
读写已有真机验证；本次 `go` + DTB 交接仍需在板端复验。既有验证记录见
[`2K1000 SATA/AHCI 闭环报告`](../docs/tasks/real-hardware-port/reports/2026-08-16-loongson2k1000-sata-ahci-success.md)。

Loongson 2K1000LA（`loongson2k1000la`）板级构建默认向 PID 1 传递 `shell` 模式。
在含有 `/sbin/init` 的磁盘上，早期脚本通过 `chroot` 启动盘内 `/bin/sh`。
这条新启动路径尚待真机复验。

## 常见开发场景

无法使用 Agent 的线下开发，请先阅读
[`WaterOS 线下开发手册`](../docs/offline-development/README.md)。其中包含跨组件调用链、添加
syscall 的完整实例、资源生命周期检查表以及 QEMU/LTP/压力回归方法。

### 交互终端

```bash
make shell ARCH=rv PROFILE=pre
make shell ARCH=la PROFILE=final SMP=4
```

需要覆盖 guest shell 时，通过 `GUEST_SHELL` 传入镜像内的绝对路径：

```bash
make shell ARCH=rv PROFILE=final GUEST_SHELL=/glibc/busybox
```

TTY、Ctrl-C、raw mode 与救援终端的实现说明见
[`wateros-tty`](./components/wateros-tty/README.md)。

### 执行 guest 脚本

`MODE=run` 在编译期启用 `operator-run`，并将 `SCRIPT` 指定的 guest 绝对路径嵌入
内核：

```bash
make run ARCH=rv PROFILE=final \
  MODE=run SCRIPT=/glibc/iperf_testcode.sh
```

用户态分发脚本记录退出码、同步写入并关闭系统，适合自动化验证和性能采样。需要保留现场时使用
`make shell` 或调试入口。

### 图形界面

GUI 默认不进入比赛构建。显式启用后，Makefile 会挂载 VirtIO GPU、键盘和平板设备：

```bash
make run ARCH=rv PROFILE=pre EXTRA_FEATURES=gui
make run ARCH=la PROFILE=pre EXTRA_FEATURES=gui
```

无桌面环境可使用 `GRAPHICS_BACKEND=none` 验证设备初始化。GUI 的结构与扩展方式见
[`wateros-gui`](./components/wateros-gui/README.md)。

### 用户态 Nano-X

桌面预设会开启 `user-graphics` 和 QEMU 的 GPU、键盘、平板设备，并选择带
Microwindows、WaterFM 的系统盘。不要同时启用 `gui` 或 `display-demo`。

```bash
../wos run --board qemu-rv --preset desktop
../wos run --board qemu-la --preset desktop
```

选其中一个命令启动，再在串口执行 `start-nanox`。无显示器时可加 `--display none`。
包依赖和游戏资源见[用户空间构建说明](../user/README.md#nano-x-与-doom)。

### 调试与停滞分析

```bash
make doctor
make debug ARCH=rv PROFILE=final
```

两终端手动调试：

```bash
# 终端一
make debug-server ARCH=la PROFILE=pre PORT=1234

# 终端二
make gdb
```

活动会话建立后，可以使用 `make snapshot`、`make watch` 和 `make gdb` 继续附加。完整
GDB 命令、报告结构与故障注入说明见
[`docs/tools/debugging.md`](../docs/tools/debugging.md)。

### 磁盘写入

普通运行默认 `SNAPSHOT=1`，不会写回基础镜像。只有验证持久化语义时才应使用镜像副本
并开启写盘：

```bash
cp /path/to/baseline.img /tmp/wateros-write-test.img
make run ARCH=rv PROFILE=final \
  SDCARD=/tmp/wateros-write-test.img WRITE_DISK=1
```

## 工程结构

[`scripts/wos_build/`](scripts/wos_build/) 负责配置、构建和运行计划。内核各组件的
Cargo 依赖仍由各自清单维护，用户包依赖规则见[用户态维护导航](../user/AGENTS.md)。

```text
os/
├── Cargo.toml          # 顶层 crate 与 feature 组合
├── Cargo.lock          # Rust 依赖锁定
├── Makefile            # 构建、运行、检查与调试入口
├── build.rs            # 内核构建脚本
├── src/                # 内核入口、Trap、内存根与 PID 1 发布
├── components/         # 按子系统拆分的 wateros-* 组件
├── scripts/            # 配置、运行、调试、测试和维护工具
└── vendor/             # 项目使用的第三方本地 fork
```

顶层 `src/` 负责启动顺序和子系统接线，机制与状态应放在对应组件中。组件通常继续分为：

```text
wateros-example/
├── example-api/api-v0/       # 跨实现稳定契约
├── example-impl/impl-*/      # 具体机制和平台实现
└── src/lib.rs                # Feature 选择、再导出与组合逻辑
```

完整组件目录树和一级依赖关系见项目首页的
[`项目结构`](../README.md#项目结构)与[`系统架构`](../README.md#系统架构)。

## 子系统入口

| 子系统 | 主要职责 | 文档 |
|:--|:--|:--|
| `wateros-base` | 基础类型、CPU 标识、同步与集中配置 | [`README`](./components/wateros-base/README.md) |
| `wateros-platform` | ISA、Trap、上下文切换、板级平台与 SMP | [`README`](./components/wateros-platform/README.md) |
| `wateros-runtime` | 控制台、日志、堆、串口与 panic | [`README`](./components/wateros-runtime/README.md) |
| `wateros-task` | 进程线程生命周期、调度与等待 | [`README`](./components/wateros-task/README.md) |
| `wateros-cred` | 身份、附加组、能力与权限检查 | [`README`](./components/wateros-cred/README.md) |
| `wateros-mm` | 地址空间、页表、物理帧与映射 | [`README`](./components/wateros-mm/README.md) |
| `wateros-vfs` | 路径、FD、FS bridge 与页缓存 | [`README`](./components/wateros-vfs/README.md) |
| `wateros-fs` | 根文件系统、伪文件系统与 ext4 后端 | [`README`](./components/wateros-fs/README.md) |
| `wateros-ipc` | signal、futex、pipe、SHM 与 waitqueue | [`README`](./components/wateros-ipc/README.md) |
| `wateros-driver` | 块、网络、显示、输入与板级设备发现 | [`README`](./components/wateros-driver/README.md) |
| `wateros-network` | Socket 接口与 smoltcp 协议栈 | [`README`](./components/wateros-network/README.md) |
| `wateros-syscall` | Linux generic64 syscall 分发与实现 | [`README`](./components/wateros-syscall/README.md) |
| `wateros-tty` | 终端会话、行规程与字符交互 | [`README`](./components/wateros-tty/README.md) |
| `wateros-gui` | 软件桌面、显示与输入事件 | [`README`](./components/wateros-gui/README.md) |

## 工具与验证

- [用户态接口回归与用例扩展](../docs/workflows/kernel-design.md)
- [整合验证记录与限制](../docs/tasks/kernel-design/07-validation.md)
- 脚本分类、参数和安全边界：[`scripts/README.md`](./scripts/README.md)
- 工具文档总览：[`docs/tools/README.md`](../docs/tools/README.md)
- 标准操作流程：[`docs/workflows/README.md`](../docs/workflows/README.md)
- 功能测试与日志分析：
  [`run_testsuits_qemu.md`](../docs/agents/tasks/run_testsuits_qemu.md)、
  [`analyze_kernel_log.md`](../docs/agents/tasks/analyze_kernel_log.md)
- PC 与等待热点：[`docs/tools/pc-hot.md`](../docs/tools/pc-hot.md)

改动内核路径后，应根据影响范围执行对应架构的 `make check`、内核构建和 QEMU
workload。仅通过 Cargo check 不能证明运行时行为正确。

## 开发约定

- 保持 `api-v0`、聚合 crate 和 `impl-*` 的职责边界；
- 通用逻辑同时考虑 RISC-V64 与 LoongArch64；
- 修改初始化顺序时检查堆、页表、调度、中断、驱动和文件系统依赖；
- 不在热路径默认开启高频日志或诊断 feature；
- 文件系统写入测试使用镜像副本或 overlay；
- 保留工作区中与当前任务无关的已有修改。

更完整的代码导航和验证矩阵见项目的 `AGENTS.md`。

### 历史贡献度统计

`make stat` 默认统计整个仓库的开发历史，按有效新增字符占比显示四位作者的贡献度和
条形图，统计过程中显示进度条。排除 GitLab 重写导出历史、OuterSystems、文档及 vendor。
`make stat DIR=.` 只统计 os/，`make stat DIR=components` 指定子目录；
`DETAILS=1` 查看新增、删除、总改动及领域明细。
具体口径、排除规则和限制见 [脚本说明](scripts/README.md#历史改动统计)。
