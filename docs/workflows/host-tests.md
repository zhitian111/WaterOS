# 在宿主机运行内核单元测试

[测试入口](../../os/scripts/testing/host_tests.py) · [测试工程](../../os/scripts/testing/host/) · [双架构用户态回归](kernel-design.md)

## 第一次运行

在 `os/` 执行。需要 Python 3.11 及以上版本、Rust 宿主工具链和系统链接器。
可用 `make setup-rust` 安装 [rust-toolchain.toml](../../os/rust-toolchain.toml) 指定的工具链。
`another-ext4` 组另需 e2fsprogs 的 `mke2fs`，测试在临时目录创建磁盘文件，不需要 root 或挂载到宿主机。
脚本设置 `RUSTUP_AUTO_INSTALL=0`，避免 rustup 在离线运行时自动安装工具链。

```sh
python3 scripts/testing/host_tests.py --help
python3 scripts/testing/host_tests.py --list
python3 scripts/testing/host_tests.py --fetch
python3 scripts/testing/host_tests.py
```

`--fetch` 仅预取全部宿主测试依赖，需允许 Cargo 访问其配置的注册表。缓存齐全时直接执行最后一条。
即使只跑一组，首次准备也使用同一套依赖。运行时不需要 QEMU、交叉 C 编译器、已有磁盘镜像或内核产物。
`make test-host` 依次执行[组件依赖检查](../decisions/README.md#组件依赖检查)、Rust 测试、Python 测试、feature 契约检查和离线文档审计。
其中 feature 检查读取完整内核依赖图，需要额外执行一次 `cargo fetch --locked`。
如果已经运行过 `make setup ARCH=rv` 或 `make setup ARCH=la`，两套依赖均已预取。

## 按改动选择测试组

```sh
python3 scripts/testing/host_tests.py --case process
python3 scripts/testing/host_tests.py --case abi --case elf
python3 scripts/testing/host_tests.py --case mm --case syscall --case driver
python3 scripts/testing/host_tests.py --case vfs --case page-cache --case another-ext4
```

| 测试组 | 实际编译对象 | 适合检查 |
| --- | --- | --- |
| `process` | [进程与地址空间](../../os/scripts/testing/host/process.rs) | 进程关系、线程退出、回收、CPU 记账 |
| `abi` | [用户 ABI 与参数解码](../../os/scripts/testing/host/abi.rs) | 布局、分段路径读取、时间单位和映射标志 |
| `elf` | [ELF 头与 VMA](../../os/scripts/testing/host/elf.rs) | 程序段裁剪、溢出、VMA 拆分及地址空间句柄 |
| `mm` | `wateros-mm-api-v0` | shebang 与用户栈契约 |
| `syscall` | `wateros-syscall-api-v0` | 编号、参数和返回值 |
| `cred` | `wateros-cred-impl-root` | 身份、权限、凭证共享 |
| `vfs` | `wateros-vfs-api-v0` | 路径、文件对象与轮询快照 |
| `page-cache` | `wateros-vfs-impl-page-cache` | 装页、失效、回写与缓存一致性 |
| `another-ext4`、`ext4` | `wateros-fs-impl-another-ext4`、`wateros-fs-impl-ext4` | 目录项缓存、稳定节点、打开后删除与重挂载 |
| `base`、`utils` | `wateros-base`、`wateros-table-format` | 基础同步、CPU 类型、表格格式 |
| `ipc-api`、`futex`、`pipe` | IPC、futex、pipe 的 api-v0 | 等待键、参数与状态约束 |
| `ipc` | `wateros-ipc-signal-impl-core` | 信号状态、屏蔽和投递 |
| `driver` | `wateros-driver-impl-common` | 设备探测状态、PCI 资源和设备树 |
| `platform` | `wateros-platform-api-v0` | 公共平台契约 |
| `block`、`block-api`、`block-cache` | 块设备聚合包、api-v0、impl-block-cache | 分区、设备接口与缓存 |
| `uart`、`dw-mmc` | impl-uart-16550、impl-dw-mmc | 寄存器布局、命令和传输参数 |
| `vf2`、`vf2-platform` | JH7110 驱动和平台实现 | 设备树、板级地址和初始化参数 |
| `la2k`、`la2k-platform` | 2K1000LA 驱动和平台实现 | 板级资源与中断映射 |
| `gui`、`gui-api` | 软件 GUI 实现与接口 | 绘制、事件与布局 |

不传 `--case` 会运行全部组。先执行组件的 `cargo test --lib`，再运行独立模块测试目标。
每个目标由 Rust 测试框架打印测试名称及通过、失败和忽略数量。脚本退出码 0 表示所选组全部完成。
某一批失败时会保留 Cargo 的错误，后续批次不会继续。单独指定失败组可以缩小范围。

## 依赖、源码与产物

[清单模板](../../os/scripts/testing/host/Cargo.toml.in) 放在脚本目录。运行时将模板和
[内核锁文件](../../os/Cargo.lock) 复制到 `os/target/host-tests/project-*/`。Cargo 在副本中
裁掉无关依赖并登记宿主测试包。脚本检查剩余依赖的名称、版本、来源和校验和都能在内核锁文件中找到。
驱动与文件系统沿用 [内核清单](../../os/Cargo.toml) 的本地 `virtio-drivers` 和 `ext4plus` 补丁。
测试阶段使用 `cargo test --frozen --target host-tuple`，只允许已锁定的本地依赖。

组件测试直接选择实际的 path 依赖。其余三个目标通过 `#[path]` 编译原有 Rust 模块和内联测试，
无需把 SBI、板级分页或设备中断实现链接到宿主程序。修改原模块的测试会立即反映在下一次运行中。
新增独立目标时在清单模板和脚本的 `MODULES` 中同时登记。新增可直接测试的组件只需在模板中声明带 `package` 的 path 依赖，脚本据此生成组名和包名。`task-api` 只参与编译，`mm-api` 和 `syscall-api` 的命令别名见 `ALIASES`。
可以运行 `python3 -B scripts/tests/test_host_tests.py` 检查清单、离线参数及依赖漂移处理。

脚本正常退出或出错时都会清理临时清单和锁文件。编译缓存留在 `os/target/host-tests/build/`，
不会读写各组件的本地 `Cargo.lock` 或 `target/`。清理编译缓存不影响 Cargo 注册表缓存。

## 冷启动复现与失败边界

在有网络且已安装工具链的机器上，可以用一个新的 Cargo 用户目录重现首次准备和后续离线运行。

```sh
export CARGO_HOME="$(mktemp -d)"
python3 scripts/testing/host_tests.py --fetch
CARGO_NET_OFFLINE=true python3 scripts/testing/host_tests.py

# 完整的 make test-host 还需为 cargo tree 准备内核依赖
cargo fetch --locked
CARGO_NET_OFFLINE=true make test-host
```

若 Rust 测试全部通过而 `cargo tree --offline --locked` 报缺包，请补做上面的内核预取。
若默认离线运行报告找不到包，先检查两步是否使用同一个 `CARGO_HOME`。有注册表镜像或代理的环境
还需确保新目录能读取对应配置。若报告依赖与锁文件不一致，检查内核和组件清单、宿主模板及本地补丁，
保留顶层锁文件供比对。若 Rust 报找不到模块，检查 `host/*.rs` 中相对路径及原模块的子模块声明。

已在 x86_64 Linux、Python 3.14.10、nightly-2026-03-17 上从空 Cargo 缓存验证预取和离线运行。
测试数量以当前输出为准，固定版本的统计见[基线记录](../tasks/kernel-design/maintenance.md)。
这些宿主测试只编译适合当前主机的代码分支。板级测试只验证数据和逻辑，不能证明硬件已启动。
真实页表、缺页、跨核 TLB、调度和设备收发仍需运行[内核接口回归](kernel-design.md)。

## 持续集成

[宿主工作流](../../.github/workflows/host-tests.yml)在 PR、推送到 main 或手动触发时运行。
除 `make test-host` 外，还从 `user/` 执行 `python3 -m unittest tests.test_package_cache`，
验证 initramfs 与镜像构建共享的包缓存能处理并发首次构建和失败重试。
[内核工作流](../../.github/workflows/kernel.yml)在相同触发条件以及每周定时执行双架构检查和交付构建。
准备阶段联网取得交叉编译器及 Cargo 依赖，随后设置 `CARGO_NET_OFFLINE=true` 和
`RUSTUP_AUTO_INSTALL=0`，检查普通配置与 `self_test,user-graphics`。在新检出目录
执行根 `make all` 并核对 ELF、交付文件名、文件内容及 Git 差异。
这些开关约束 Cargo 和 rustup，不会隔离网络设备。

每周一北京时间 03:23（周日 19:23 UTC）和手动触发时额外并行运行 RISC-V、LoongArch 两个任务。
每个任务校验并缓存指定版本的 QEMU，测试双核自检内核，再分别在双核与八核运行
[用户回归](kernel-design.md)与[启动回归](initramfs.md)。失败时从首个串口断言和
`[smoke]` 用例名定位，在本地用相同架构和核数复查。
