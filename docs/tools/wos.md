# WaterOS 构建与运行

[项目首页](../../README.md) · [用户包](../../user/README.md) · [Make 兼容入口](makefile.md) · [回归流程](../workflows/README.md)

从完整仓库根目录运行 [`./wos`](../../wos)。Python 3.11+ 即可查看配置和构建计划。
无参数进入文本菜单，输入编号或名称选择，回车返回，`p` 预览，`s` 保存，`q` 退出。
菜单会打印等效命令，构建、检查和运行都需要在菜单中确认。命令行显式指定操作时直接执行。

```bash
./wos
./wos plan --board qemu-la --preset desktop
./wos setup --board qemu-rv --no-local
./wos run --board qemu-rv --preset minimal --mode shell
```

首次构建参照[环境准备](../../README.md#环境准备)安装系统工具。`setup` 可以联网准备 Rust、
目标 Linux 交叉编译器及 Cargo 缓存，系统工具与 QEMU 要另行安装。已有工具链用
`./wos doctor --board qemu-rv --no-local` 检查。`--offline` 禁止 Cargo 和用户包下载，
关闭 rustup 自动安装，与 `setup` 互斥。`WOS_OFFLINE=1` 也会强制离线。
`setup` 不下载每个应用的源包，离线构建应用前要按[来源与离线验证](../../user/README.md#来源与离线验证)准备缓存。

## 平台和镜像

| `--board` | 内核平台 | 用户 ABI | `build` 默认产物 |
| --- | --- | --- | --- |
| `qemu-rv`（默认） | RISC-V virt + OpenSBI | RV64 musl | ELF、裸 EXT4 |
| `qemu-la` | LoongArch virt | LA64 glibc | ELF、裸 EXT4 |
| `vf2` | VisionFive 2 / JH7110 | RV64 musl | ELF、启动目录、裸 EXT4、四分区整盘 |
| `la2k` | 龙芯 2K1000 | LA64 glibc，源码编译加 `-mstrict-align` | ELF、启动目录、裸 EXT4、启动和根分区整盘 |

[板卡清单](../../configs/platforms/) 绑定架构、Cargo 平台、编译参数和镜像布局。
[用户工具链](../../user/configs/architectures.toml) 定义对应的目标三元组、ABI 与交叉编译器前缀。
预编译应用保留上游指令集要求，组盘成功不能证明能在实体板运行。

```bash
./wos build kernel --board qemu-la --features self_test,user-graphics --no-local
./wos build initramfs --board qemu-rv --preset minimal
./wos build user --board qemu-la --packages waterfm --no-local
./wos build image --board qemu-rv --preset developer --jobs 4
./wos build disk --board vf2 --preset minimal
./wos build disk --board la2k --preset minimal --partition gpt
```

- `build` 同时生成内核和用户镜像。`--format auto` 按上表选择，`ext4` 只配裸盘，`disk` 用于实体板。
  显式子任务 `kernel` 只生成内核，`initramfs` 单独生成早期 newc，`user` 只安装到暂存目录，
  `image` 只生成裸 EXT4，`disk` 还会构建板级内核和启动文件。整盘生成到文件，不烧录设备。
- `--size auto` 自动估算根分区容量，也可填至少 16 MiB 的整数。整盘支持 `--partition gpt|mbr`，
  用重复的 `--extra-image PATH` 追加裸分区。MBR 最多四个主分区，VF2 已占四个。
- `check` 执行内核 Cargo 检查。`--profile release|gdb` 控制编译，`--faults` 只供 GDB 故障注入。
  QEMU 可用 `--heap tlsf|linked-list`，两块实体板的 Cargo 平台已选 TLSF。
  `--features` 只列额外的顶层 feature，平台、堆、operator 和 GDB 由各自的选项管理。
- `--packages` 接受单个包组合、逗号分隔的包名或 `all`。`all` 只含架构支持且默认启用的包。
  `--exclude` 会连带排除依赖该包的请求，计划展示原因。构建依赖通过导出目录共享，
  可选依赖不会自动安装。`--jobs` 设置用户包编译并发度，0 表示自动。

## 保存和重放

```bash
./wos configure --board qemu-la --preset desktop --smp 4 --save configs/my-desktop.toml
./wos run --config configs/my-desktop.toml --dry-run
./wos plan --action run --config configs/my-desktop.toml --json
./wos configure --board qemu-rv --preset minimal
./wos plan
```

优先级从低到高为内置默认值、[预设](../../configs/presets/)、显式 `--config`、命令行。
数组整体替换。仅在没指定预设或配置文件时自动读取 `configs/local.toml`，可用 `--no-local` 关闭。
菜单加载预设时保留当前平台，其他选项重新从默认值和预设生成。
`configure` 在交互终端无参数时打开菜单。带配置选项时保存完整 TOML，默认更新被 Git 忽略的
`configs/local.toml`。`--save` 指定的其他文件必须是新文件。配置文件按当前目录定位，
镜像和归档的相对路径以仓库根目录为准，客体路径必须从 `/` 开始。

`plan` 默认预览 `build`。所有操作可用 `--dry-run` 或 `--json` 预览，均不执行命令、不写文件。
JSON 的 `steps` 按执行顺序列出工作目录、参数数组和环境增量，`outputs` 列出预期产物。
规划只读清单，不检查交叉编译器、下载缓存或子模块是否齐全。
`./wos --help` 可查看全部选项。

| 预设 | 用途 |
| --- | --- |
| `minimal`、`operator` | 最小 BusyBox 系统，后者增加诊断工具 |
| `developer` | Bash、Vim 和 Git，进入 Shell |
| `graphics`、`desktop` | 前者只选 Microwindows 包组合，后者增加 WaterFM 并联动图形和 Shell |
| `jvm`、`minecraft` | Java 运行时或显式选择的服务端，保留[许可确认](../../user/README.md#minecraft-java-服务端) |
| `debug` | GDB、`self_test` 和 Shell |
| `competition` | 使用对应架构的决赛外部盘，自动选择工作负载 |

`--packages desktop` 只复用包清单。若希望同时配置内核和设备，使用 `--preset desktop`。
mGBA 是可选包。需要它时先运行 `git submodule update --init -- user/vendor/mgba`，再在
`desktop` 预设上指定 `--packages waterfm,mgba`。WaterFM、Microwindows 均可独立于 mGBA 构建。

## 启动和回归

```bash
./wos run --preset minimal --sdcard none
./wos run --preset minimal --mode run --script /etc/init.d/rcS
./wos run --preset desktop --board qemu-la
./wos boot --preset desktop --board qemu-la --smp 4
./wos run --preset competition --board qemu-rv --stage pre
./wos debug --preset debug --board qemu-rv --port 1234
./wos test host --no-local --offline
./wos test user --no-local --offline
./wos test qemu --board qemu-rv --no-local --case fd --case ipc
./wos test boot --board qemu-la --no-local --smp 8
```

`run` 先构建内核，默认还构建本配置的系统盘。`boot` 只启动已有产物，不检查源码是否更新。
`debug` 使用 GDB 配置，将同一份 ELF 传给[调试器](debugging.md)。三个操作仅用于 QEMU，
都开启快照。默认双核、8G，`--smp` 范围 1 到 8，`--memory` 可用 `2048M` 等值。
端口转发冲突时可在命令前设 `WOS_QEMU_HOSTFWD=''`。

- `--sdcard built` 使用本配置的裸盘。`none` 无盘，`contest` 按 `--stage pre|final` 选择
  `os/sdcard-<rv|la>[-pub].img`，或直接填入磁盘路径。后三者在运行时跳过系统盘制作。
  `--stage` 对应 Make 的 `PROFILE`，只影响镜像和运行标签。
- `--initramfs embedded` 默认让内核嵌入从源码构建的归档。也可指定预制 newc 路径，
  优先于 `WATEROS_INITRAMFS_RV` 或 `WATEROS_INITRAMFS_LA`。`--initrd` 只给 QEMU 传外部归档。
- `--mode auto` 使用[用户态启动策略](../workflows/initramfs.md)。自建盘默认进入登录提示，
  `shell` 进入交互终端，`run` 执行 `--script` 后关机。`--shell` 可选盘内解释器。
  2K1000 目前在未指定脚本时由内核默认请求 Shell。
- `--program nanox` 联动 `user-graphics`、Microwindows、图形设备及 Shell。进入串口后执行
  `start-nanox`。窗口后端由 `--display` 指定，`none` 可在无显示器环境验证。
  `gui` 和 `display-demo` 与 `user-graphics` 互斥。
- `test` 顺序执行宿主、用户态、接口和启动回归。可用子任务单独执行。
  客体回归使用单独的 auto 内核与临时盘，忽略 Shell 和脚本请求。实体板仅可运行两个宿主子任务。

## 产物与扩展

输出在 `out/<board>/<配置摘要>/`，含 `plan.json`、`kernel/wateros`、`rootfs.ext4` 等。
测试 ELF 在 `test/wateros`，整盘是 `rootfs.img`。同一配置的写操作与启动共用文件锁。
配置摘要用于分目录，源码更新和工具版本变化依靠 Cargo 与用户包的缓存检查。
`./wos clean --preset minimal --dry-run` 列出当前配置的输出、暂存目录和清单。去掉
`--dry-run` 才会清理，保留下载、工具链、共享包缓存和其他配置。

1. 新平台在 [platforms](../../configs/platforms/) 声明，核实 Cargo 平台 feature、用户 ABI、
   编译参数及启动布局。新分区布局需同步 [root_image.py](../../user/tools/root_image.py)。
2. 新场景优先加预设。新增或移植应用参照[包维护导航](../../user/AGENTS.md)。
3. [配置校验](../../os/scripts/wos_build/config.py)、[计划](../../os/scripts/wos_build/plan.py)、
   [执行](../../os/scripts/wos_build/execute.py) 分开维护。菜单与 CLI 共用这三层。
   变更后跑 `./wos test host --no-local --offline` 和 `./wos test user --no-local --offline`。
4. 旧 Make 开发目标复用[内核配方](../../os/scripts/wos_build/kernel.py)。比赛仍在仓库根执行
   `make all`，不读取本地 wos 配置。它会清理 `os/kernel-*` 并发布 `kernel-rv` 和 `kernel-la`，
   复测时请用独立副本。
