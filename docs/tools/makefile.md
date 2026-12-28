# Makefile 使用与维护

[项目首页](../../README.md) · [工具总览](./README.md) · [脚本指南](./scripts/README.md)

仓库根目录的 [`./wos`](wos.md) 负责跨平台配置和用户镜像。`os/Makefile` 保留开发兼容目标、
板级启动文件制作和固定比赛交付流程。命令行与 Make 共用[内核配方](../../os/scripts/wos_build/kernel.py)。
Make 不读取 `configs/local.toml`。`make kernel` 与 `make build` 使用相同参数构建所选平台。

## 快速入口

所有命令从 `os/` 目录执行：

```bash
make help
make show-config ARCH=rv PROFILE=pre
make build ARCH=rv PROFILE=pre
make run ARCH=rv PROFILE=pre
```

使用者参数、默认镜像、调试选项和目标清单已经集中写在根目录
[`README.md`](../../README.md#构建配置)，本页不再复制整张参数表。

## 准备与验证

仓库根的默认目标是 `help`，并转发下列准备和验证目标。显式 `make all` 继续构建并复制两架构内核。
只有离线发布包包含 `os/cargo-vendor` 时才从模板补建缺失的 Cargo 配置，已有配置保留。
如果旧检出遗留 `os/.cargo/config.toml` 指向不存在的 `cargo-vendor`，先核实是否仍使用离线源。
正常源码检出无需生成该配置。

| 在 `os/` 运行 | 输入与效果 |
| --- | --- |
| `make setup-rust` | 读取 [rust-toolchain.toml](../../os/rust-toolchain.toml)，通过 rustup 安装指定版本、组件和两个裸机目标 |
| `make setup ARCH=rv` | 额外准备该架构的 Linux 交叉 GCC，检查 QEMU 和 mke2fs，预取内核及宿主测试依赖 |
| `make doctor-build ARCH=la` | 只检查工具。若生效工具链不一致，核对 `RUSTUP_TOOLCHAIN` 与 `rustup override list`。`make doctor` 仍用于 GDB 和调试工具 |
| `make test-host` | 运行依赖方向检查、[宿主测试](../workflows/host-tests.md)、脚本单测、feature 树一致性和文档审计。需要宿主 C 链接器和 e2fsprogs |
| `make test-qemu ARCH=rv SMP=2 CASE='fd ipc'` | 构建 auto 内核，在临时 ext4 快照运行所选[回归](../workflows/kernel-design.md)，省略 CASE 运行全部 |
| `make test-boot ARCH=la SMP=2` | 执行 [initramfs 五个场景](../workflows/initramfs.md)，不读写比赛基准盘 |
| `make test ARCH=rv SMP=2` | 串行运行宿主、QEMU、启动测试。不同模式会写同名内核，避免并发构建同架构 |

准备工作需要 GNU Make、Python 3.11+、rustup、宿主 C 构建环境和 Git。回归机另装目标 QEMU 与 e2fsprogs。
交叉编译器优先沿用 [user 的配置](../../user/configs/architectures.toml)，显式的 `RV_CROSS_COMPILE` 或
`LA_CROSS_COMPILE` 无效时会报错。缺少默认 GCC 才调用 `make -C ../user setup ARCH=... FORCE=0`。
不执行系统包管理器。两个预取命令见[宿主测试](../workflows/host-tests.md)。
缓存准备后可用 `CARGO_NET_OFFLINE=true make test-host`。[持续集成](../workflows/host-tests.md#持续集成)还会验证双架构构建、交付与定期启动。

`self_test` 从顶层传到 `wateros-vfs` 后同时开启 `api-v0/self_test` 和已选实现的自检。
启动时使用临时 ramfs 做真实文件操作，即使此时初始根尚未挂载也会执行。默认构建关闭该开关。
syscall 的 `impl-kernel/self_test` 还会开启 `mm/self_test`，用真实页表验证
[固定地址替换](../../os/components/wateros-mm/mm-impl/common/README.md#固定地址替换)与 SHM 登记失败后的重试。

## Makefile 负责什么

一次标准调用可以分成四步：

1. `validate-config` 检查 `ARCH`、`PROFILE`、`MODE`、`SMP`、磁盘和调试参数；
2. 按架构或板级目标查找[平台清单](../../configs/platforms/)，据此选择 Cargo target 和平台 feature，根据 `PROFILE`
   选择默认镜像和产物名；
3. `python3 -B -m scripts.wos_build.kernel` 组合堆分配器、operator 模式、额外能力和 GDB feature；
4. 构建命名明确的内核产物，并在需要时交给统一 QEMU 或调试入口。

开发目标从 Cargo 本次构建的临时 `--artifact-dir` 取得 ELF，兼容 `GDB_BUILD=1`。
可以通过 `make show-config` 查看 Make 解析的参数。排查“用了哪个镜像”、
“为什么启用了某个模式”或“当前会生成哪个内核”时，应先运行它。

## 参数如何传播

Makefile 只暴露少量稳定参数，内部再转换为脚本环境变量和 Cargo features：

| 输入 | 主要下游 |
|:--|:--|
| `ARCH`、`PROFILE` | `ARCH` 选择 Cargo target/平台 feature；`PROFILE` 只选择产物名和默认镜像 |
| `MODE`、`SCRIPT`、`GUEST_SHELL` | `operator-*` feature 与构建期环境变量 |
| `SMP`、`SDCARD`、`INITRD`、`SNAPSHOT`、`WRITE_DISK` | `scripts/run/qemu_run.py` 的 `WOS_*` 环境变量 |
| `EXTRA_FEATURES`、`HEAP_ALLOCATOR_FEATURE` | 顶层 Cargo feature 列表 |
| `GRAPHICS`、`GRAPHICS_BACKEND` | QEMU 显示设备和显示后端 |
| `PORT`、`START_PAUSED`、`FAULTS` | `scripts/debug/wateros_debug.py` |

底层环境变量是脚本之间的接口，不是日常命令的首选接口。除非正在调试脚本本身，否则
优先传 Make 参数。

两个 QEMU 平台都通过 `runtime/impl-error` 选择日志上限。`log/max_level_*` 在编译期过滤，
各级别互斥。

## 目标分层

Makefile 中的目标按职责分为以下几组：

- 稳定入口：`help`、`show-config`、`build`、`check`、`run`、`boot`、`shell`；
- 调试入口：`doctor`、`debug`、`debug-server`、`gdb`、`snapshot`、`watch`；
- 产物入口：`kernel-rv-*`、`kernel-la-*`、`all`；
- 真机入口：`la2k_check`、`la2k_image`、`la2k_tftp_prepare`、`la2k_tftp`、
  `jh7110_check`、`jh7110_uimage`；
- 地址与 trace 工具：`rv_pc_watch`、`la_pc_watch`、`*_symbol_at`、`*_elf_info`；
- 配置维护：`configure`、`apply_features*`、`revert_features`；
- 仓库维护：`fmt`、`clean`、`stat`、`export`。

其中 `rv_pre_run`、`rv_final_run`、`la_pre_run`、`la_final_run` 等目标属于历史兼容入口。
新的命令、文档和自动化流程应使用 `make run ARCH=... PROFILE=...`，避免继续扩大兼容层。

## 构建产物

`make build` 生成与参数一一对应的文件：

```text
kernel-rv-pre       kernel-rv-final
kernel-la-pre       kernel-la-final
```

**执行 `make all` 前先移走需要保留的 `os/kernel-*` 文件。** 交付目标会在编译前删除
`os/` 顶层所有匹配该模式的普通文件和符号链接，包括手动保存的副本。即使编译失败也不会恢复。

[交付目标](../../os/Makefile)直接用 release 配置分别构建两种 QEMU 平台，固定使用
`heap-tlsf`，不经过 `kernel-*-final` 目标。`MODE`、`EXTRA_FEATURES`、`GDB_BUILD` 和
`HEAP_ALLOCATOR_FEATURE` 仅用于开发构建。成功时会校验 ELF 架构、文件内容和交付文件名，
确保 `os/` 顶层匹配 `kernel-*` 的文件只有 `kernel-rv` 与 `kernel-la`。
在[仓库根目录](../../Makefile)执行 `make all` 还会将这两个文件复制到根目录。

比赛构建使用 `--locked --target-dir ./target`，固定从本次构建的 release 目录复制。
开发构建的 `out/` 不受 `make clean` 管理，清理单一配置使用 [wos](wos.md)。

### VisionFive 2

`make vf2_img_latest` 生成启动目录，再调用用户侧 `vf2_disk_latest` 重新组盘。
软件包按输入缓存，替换配置文件或附加分区也会反映到新镜像。缺少 `mkimage` 时
不复用旧 `boot.scr`，需要使用板上手动启动方式。`./wos build disk --board vf2` 可隔离多组配置。

### Loongson 2K1000LA 真机

2K1000LA 的 LA264 核关闭非对齐访问能力，并使用 large code model；`la2k_check` 和
`kernel-la2k` 会带 `-C target-feature=-ual`，同时通过 `-Z build-std=core,alloc` 重建
与该能力一致的核心库。常用流程为：

```bash
make la2k_check
make la2k_tftp LA2K_TFTP_SERVER_IP=192.168.1.2 \
  LA2K_TFTP_ROOT=./build/la2k-tftp
```

`la2k_image` 通过 `user/tools` 生成 GPT 镜像：P1 FAT 保存 `kernel-la2k.bin`、DTB、
`boot.scr` 和 `uEnv.txt`，P2 为根文件系统。`la2k_tftp` 调用
`scripts/la2k/prepare_tftp.sh`，按 `LA2K_TFTP_CHUNK_MB`（默认 32 MiB）分片镜像、生成
U-Boot 烧录脚本并启动前台 `dnsmasq`；`la2k_tftp_prepare` 只准备文件，不使用 `sudo`
或启动服务。烧录脚本会覆盖 `scsi 0` 的 LBA 0 起始整盘内容，并执行 `saveenv`；运行前
必须确认目标盘和网络参数。

## 镜像与写入策略

Makefile 根据架构与镜像配置选择四个默认镜像变量，也允许用 `SDCARD` 覆盖单次运行。默认
`SNAPSHOT=1`，QEMU 不向基础镜像写回。只有明确设置 `WRITE_DISK=1` 时，`SNAPSHOT` 才
默认切换为 `0`。

`pre` 与 `final` 展开为相同的 Cargo feature 集。构建脚本调用用户空间打包器，
或读取 `WATEROS_INITRAMFS_RV` / `WATEROS_INITRAMFS_LA` 指定的预制归档。
`make run` 先构建再调用 `make boot`，后者只启动已有产物，保留编译时的模式与脚本路径。
`INITRD` 转为 `WOS_INITRD`，传给 QEMU 的 `-initrd`。`SDCARD=none` 省略磁盘。
启动选择、工具链及参数示例见[从 initramfs 启动](../workflows/initramfs.md)。

写盘设置分为两项。

- `SNAPSHOT` 控制本次 QEMU 是否丢弃磁盘写入；
- `WRITE_DISK` 明确表示调用者允许持久化修改镜像。

验证 fsync、卸载或重启后持久性时，先复制镜像，再开启写盘。不要把唯一赛事镜像作为
可写实验盘。

## Feature 配置工具

标准开发构建由共享内核配方组合一个板级 profile 和一种堆。QEMU 通过 `HEAP_ALLOCATOR_FEATURE`
选择堆，实体板 profile 自带 TLSF。`EXTRA_FEATURES=self_test` 复用已选的堆。
[平台与旧配置迁移](../tasks/kernel-design/07-config.md)列出直接使用 Cargo 的参数。

`make configure` 刷新 `feature-tree.txt`，只在缺失时生成 `config.conf`。需要 Python 3.11 及以上。
`make apply_features` 和 `make apply_features_la` 会修改选中的清单并保留首次备份。
`make clean` 保留这些备份。`make revert_features` 会用备份覆盖对应清单。
详细说明见 [配置工具与还原范围](../../os/scripts/README.md#configfeature-配置)。

## 扩展 Makefile

新场景请先检查能否用[共享预设](../../configs/presets/)表达。新的板级编译参数放在
[平台声明](../../configs/platforms/)，保留 Make 中独有的硬件打包步骤。

新增用户可见能力时，优先遵循以下边界：

- 新的架构或镜像配置进入统一参数校验，不复制一套独立运行命令；
- QEMU 参数继续由 `scripts/run/qemu_run.py` 统一组装；
- GDB 与停滞诊断继续由 `scripts/debug/wateros_debug.py` 管理；
- 专项测试脚本放入 `scripts/testing/`，只有稳定入口才接入 Makefile；
- 新目标同步更新 `make help`、根 README 和相应工具文档；
- 兼容目标只做窄转发，不维护第二套默认值。

修改后至少执行：

```bash
make show-config ARCH=rv PROFILE=pre
make show-config ARCH=la PROFILE=final
make -n build ARCH=rv PROFILE=pre
make -n run ARCH=la PROFILE=final
python3 -m unittest discover -s scripts/tests -p 'test_*.py'
```

内核构建或运行行为发生变化时，还应按改动范围执行对应架构的 `make check`、构建和 QEMU
workload。dry-run 只能证明命令展开正确，不能代替实际构建与运行验证。

## 历史贡献度统计

`make stat` 默认统计整个仓库；`make stat DIR=.` 只统计 os/。显式目录相对于调用者的
os/ 目录解析。Python 脚本遍历本地开发分支、远程跟踪分支和标签，排除 GitLab 重写
导出历史、OuterSystems、文档和 vendor。四位作者的贡献度定义为有效新增字符占比，
稳定 patch-id 去重后显示贡献度条形图；stderr 显示进度条。
`DETAILS=1` 查看新增、删除、总改动及领域明细。
完整口径和限制见 [脚本说明](../../os/scripts/README.md#历史改动统计)。
