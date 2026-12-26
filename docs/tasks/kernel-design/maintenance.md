# 内核维护基线与回归记录

[设计决策](../../decisions/README.md) · [源码与验证入口](../../agents/README.md) · [回归用例](../../workflows/kernel-design.md)

## 已整理的维护问题

| 原先的维护障碍 | 当前责任位置 | 如何发现回退 |
| --- | --- | --- |
| Rust 版本随机器变化，老安装器在调用目录清理 Cargo 文件 | [版本清单](../../../os/rust-toolchain.toml)与[环境检查](../../../os/scripts/setup/environment.py) | 从空缓存预取，再离线执行 `test-host` |
| 裸机 crate 难以直接在宿主编译，组件依赖版本各自解析 | [临时宿主测试工程](../../workflows/host-tests.md) | [CI 配置](../../../.github/workflows/host-tests.yml)执行离线宿主测试、feature 和文档检查，最后比对已跟踪文件 |
| 进程索引维护重复、调度恢复点沿用旧 CPU、高优先级父进程抢占退出者 | [任务组件](../../../os/components/wateros-task/README.md)和 [wait](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/wait.rs) | `process`、`lifecycle`，双核及八核 |
| 观察者拿到编号后任务已回收，查询调度属性时崩溃 | [调度器](../../../os/components/wateros-task/task-scheduler/scheduler-impl/impl-multi-class/README.md) | [任务自检](../../../os/components/wateros-task/src/lib.rs)覆盖失效编号的快照、四项属性和策略变更 |
| SHM 登记失败路径在持锁期间撤销映射或再次取锁 | [共享内存](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/ipc/shm.rs) | `lifecycle` 覆盖无效地址后的挂接计数，登记末尾的错误由 `self_test` 单独注入 |
| VFS 自检在根尚未挂载时跳过、锁表提前回收、挂载局部发布 | [VFS](../../../os/components/wateros-vfs/README.md) | 带 `self_test` 启动，另跑磁盘换根 |
| 已打开文件按编号多次查询、网络轮询散落多份 | [文件 I/O](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/fs/README.md)和 [网络](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/net/README.md) | `fd net ipc` |
| 信号来源与 pending 分表，读取时发生二次查找 | [IPC 信号状态](../../../os/components/wateros-ipc/ipc-signal/readme.md) | 宿主及 QEMU `ipc`，包括用户拷贝失败后重读 |
| MMC 注册测试并发修改同一张全局设备表，结束后留有测试设备 | [MMC 测试](../../../os/components/wateros-driver/driver-impl/impl-jh7110-visionfive2/src/mmc.rs) | 宿主 `vf2` 组，注册前后设备数必须回到基线 |
| ext4 测试只构造未挂载的后端 | [another-ext4](../../../os/components/wateros-fs/fs-impl/impl-another-ext4/README.md) | 宿主临时卷真实打开、删除、关闭与重挂载 |

## 五项内核维护问题的处理结果

| 入口 | 维护时要保留的约束 | 如何验证 |
| --- | --- | --- |
| [地址空间句柄](../../../os/components/wateros-mm/mm-impl/common/README.md#地址空间句柄的生命周期) | 编号不复用。注销后禁止新访问，最后一个活动 CPU 离开、读者退出、写者完成 TLB 通知后再释放 | 宿主 `elf process` 检查失效编号、并发访问和共享所有权。启动自检重复 16 轮 fork 与销毁，检查弱引用和表项数 |
| [固定地址替换](../../../os/components/wateros-mm/mm-impl/common/README.md#固定地址替换) | `MAP_FIXED` 与 `SHM_REMAP` 在提交前准备片段、页表、数据和登记，失败保留旧映射 | 启动[故障注入](../../../os/components/wateros-mm/mm-impl/common/src/mmap_transaction/self_test.rs)检查帧、装页、回写、权限、缓存和设备租约，另验 SHM 登记失败与重试 |
| [内核写入用户页](../../../os/components/wateros-mm/mm-impl/common/src/user_access.rs) | 拷贝和原子写若改变翻译，退出临界区后失效远端 TLB。部分成功也要处理已写页 | `mm` 用两核固定亲和性和管道读取触发 COW。旧代码两端都读到旧帧，修复后共享者读到新值，独立子进程保留旧值 |
| [停止与继续事件](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/sys/task/wait.rs) | 进程表原子领取，写回失败只能恢复相同代次的事件。`WNOWAIT` 仅观察 | 宿主 `process` 及 `lifecycle` 验证并发 `wait4/waitid`、错误地址、重试与后续事件 |
| [多对象等待](07-ipc.md) | 先观察变化序号再检查条件，入睡前复查。SysV 消息和信号量分别通知，I/O 共享通知，超时沿用原截止时间 | `ipc net lifecycle` 验证 fd 替换、空 epoll 新增监视项、timerfd、阻塞收包、信号、删除和等待计数 |

### 保证范围

- 固定地址替换覆盖可返回的错误。已经完成的文件写回不能撤销。内核堆不可恢复的分配失败和
  `MREMAP_FIXED` 的移动路径不在保证内。覆盖已有 SysV 附件前仍需 `shmdt`。
- 共享通知会唤醒无关的等待者。尚无可靠通知的后端保留每 tick 复查，包括 signalfd、pidfd、
  终端和嵌套 epoll。为新后端关闭复查前，先核对状态改变、关闭和描述符替换三条路径。

线程组非主线程 exec、实时信号多实例队列等属于尚未实现的语义，见[任务边界](03-lifecycle.md)
和[信号限制](../../../os/components/wateros-ipc/ipc-signal/signal-impl/impl-core/README.md)。

## 基线验证记录

`wateros-baseline-1` 标记这次验证的版本。使用 `git show wateros-baseline-1 --no-patch`
核对本地标签。用标签创建独立工作树可保留开发目录的配置与产物。首次准备见[构建说明](../../tools/makefile.md)。

在独立的 Git 文件副本中使用 Rust `nightly-2026-03-17`、Python 3.14.10 和按
[内核工作流](../../../.github/workflows/kernel.yml)配置编译的 QEMU 11.0.2。
交叉工具链和 Cargo 缓存已预备，验证时关闭 Cargo 联网和 rustup 自动安装。

| 范围 | 实测结果 |
| --- | --- |
| 宿主与工具 | 29 组共 231 项 Rust 测试、76 项脚本测试、10 项配置测试通过。依赖检查覆盖 126 份组件清单，离线文档检查覆盖 182 份 Markdown。`make -C user test` 另通过 46 项 |
| 并行构建 | 同时启动 RV 的 debug 检查与 release 自检构建曾互删 BusyBox 的工作目录。按架构和包名加锁后两者同时成功。[包缓存测试](../../../user/tests/test_package_cache.py)覆盖并发首次构建和失败重试 |
| 双架构运行 | RISC-V、LoongArch 的双核自检和双核、八核普通内核分别通过八组[接口回归](../../workflows/kernel-design.md)。双核无盘终端通过 |
| 启动 | 两架构双核、八核分别通过外部无盘归档、内置归档换根、自定义队列、初赛和决赛五个场景。同架构 pre 与 final 逐字节相同 |
| 离线交付 | 在另一份独立副本中执行工作流的交付步骤。目录中仅生成 `kernel-rv` 和 `kernel-la` 两个交付文件，各自与 release ELF 逐字节相同，入口分别为 `0x80200000` 和 `0x90000000`。已跟踪文件无变化 |

[两份工作流](../../workflows/host-tests.md#持续集成)的验证脚本在本地执行，未触发远端任务。
全套命令见[基线复测命令](#基线复测命令)。

### 上一轮验证记录

内核代码截至 `b7b8ed84`。环境为 Rust `nightly-2026-03-17`（`3645249d7`）、Python 3.14.10、
QEMU 11.1.4。

| 范围 | 实测结果 |
| --- | --- |
| 宿主 | 29 组共 224 项 Rust 测试、73 项脚本测试和 10 项配置测试通过。文档审计覆盖 126 个 crate、182 份 Markdown |
| 仅检出 Git 中的文件 | 空 Cargo 缓存，沿用已安装的 Rust 和 RV 交叉编译器。运行 `make setup ARCH=rv` 后关闭 Cargo 网络，`make test ARCH=rv SMP=2 CASE='fd ipc lifecycle net'` 通过，`git diff --exit-code` 干净 |
| 两架构 QEMU | 各自双核自检、双核和八核普通内核均通过[全部八组接口回归](../../workflows/kernel-design.md)。双核无盘交互和救援终端通过 |
| 启动与产物 | 两架构双核、八核分别通过外部无盘归档、内置归档换根、自定义队列、初赛和决赛五个场景。同架构 pre、final 逐字节一致。ELF 入口 RV 为 `0x80200000`，LA 为 `0x90000000` |

可复现的失败包括普通信号重复发送后来源被覆盖、`waitid(WNOHANG)` 留下旧 PID 和失效任务查询触发
`task must exist`。前两项保留在 `ipc`、`lifecycle` 用户用例中，最后一项需要开启 `self_test`。

## 基线复测命令

从 `os/` 运行。构建与测试共享当前架构的 ELF 文件，同一架构的启动用例依次执行。

```sh
set -e
export WOS_QEMU_HOSTFWD='' CARGO_NET_OFFLINE=true RUSTUP_AUTO_INSTALL=0
make test-host
make -C ../user test
cargo check --locked --offline --target riscv64gc-unknown-none-elf
cargo check --offline --locked --target loongarch64-unknown-none --no-default-features --features qemu-loongarch64-virt,heap-tlsf
make jh7110_check
make la2k_check
for a in rv la; do
    make "${a}_check"
    make "${a}_check" EXTRA_FEATURES=self_test,user-graphics
    make "${a}_check" HEAP_ALLOCATOR_FEATURE=heap-linked-list EXTRA_FEATURES=self_test
    make "${a}_check" EXTRA_FEATURES=gui,stall-debug
    make build ARCH="$a" PROFILE=pre MODE=auto EXTRA_FEATURES=self_test
    python3 scripts/testing/kernel_design_smoke.py --arch "$a" --smp 2 --no-build
    make test-qemu ARCH="$a" SMP=2
    python3 scripts/testing/kernel_design_smoke.py --arch "$a" --smp 8 --no-build
    for n in 2 8; do
        make test-boot ARCH="$a" SMP="$n"
    done
    python3 scripts/testing/operator_smoke.py --arch "$a" --sdcard none --smp 2 --no-build --log "target/$a-serial.log"
    make "kernel-$a-final"
    readelf -h -l "kernel-$a-final"
    cmp "kernel-$a-pre" "kernel-$a-final"
done
```

交付复测在另一份已准备好工具链和 Cargo 依赖的仓库副本根目录执行。
`make all` 会先清理 `os/kernel-*`，并覆盖根目录的同名交付物。

```sh
set -e
export CARGO_NET_OFFLINE=true RUSTUP_AUTO_INSTALL=0
make all
cmp kernel-rv os/target/riscv64gc-unknown-none-elf/release/wateros
cmp kernel-la os/target/loongarch64-unknown-none/release/wateros
readelf -h -l kernel-rv kernel-la
git diff --exit-code
```

两种板卡仅做编译检查。`la2k_check` 仍报告 `ual` 和第三方库警告，尤其是
[ixgbe.rs](../../../os/vendor/isomorphic_drivers/src/net/ethernet/intel/ixgbe.rs) 中的未初始化引用。
未改第三方实现，未跑真机或官方比赛盘。启动场景使用临时盘和快照。
