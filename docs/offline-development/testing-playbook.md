# 线下测试、LTP 与 benchmark 执行手册

本文说明如何选择测试、保存证据并避免把“脚本跑完”误报为“功能通过”。已有一次完整数据整理见 [RISC-V LTP/benchmark PPT 数据底稿](../../os/docs/reports/2026-08-18-ltp-bench-ppt-report.md)。

## 1. 四类结果必须分开

| 层 | 成功标志 | 失败标志 |
| --- | --- | --- |
| 构建 | 命令 exit 0 | 编译/链接失败 |
| QEMU/内核 | 正常启动和预期 shutdown | QEMU 参数错误、panic、hang |
| guest wrapper | 顶层脚本 exit 0、结束 marker | script timeout/nonzero/missing |
| 测试断言 | LTP TPASS/TFAIL/TBROK/TCONF 或 benchmark 有效输出 | 断言失败、无样本、数据无效 |

顶层 `exit_code=0` 只证明 wrapper 结束。LTP 内有 `TFAIL`、iozone 的 fsync 失败、cyclictest 无样本时，都不能写“全部通过”。

## 2. 每次运行的记录头

```text
date/time:
git revision + git status/diff:
ARCH / PROFILE / MODE / SMP:
INITRD source + checksum:
rustc -Vv / cross compiler version:
kernel features:
QEMU version / host OS:
WOS_QEMU_MEM:
SDCARD path + checksum:
SNAPSHOT / WRITE_DISK:
guest libc and test path:
exact command:
log path:
expected completion marker:
timeout and stop reason:
```

性能对比只允许改变一个变量。特别是 1 GiB 与 8 GiB、SMP=1 与 SMP=8、snapshot 与真实写盘都不是同口径。

## 3. 回归阶梯

### 第 0 层　环境、宿主和文档

以下命令都在 `os/` 下执行。按 [rust-toolchain.toml](../../os/rust-toolchain.toml) 安装工具链。
当前为 `nightly-2026-03-17`、`riscv64gc-unknown-none-elf` 和 `loongarch64-unknown-none`，
使用 Python 3.11 或以上版本。宿主需有系统链接器和 e2fsprogs 的 `mke2fs`。

首次联网准备时，`make setup-rust` 只安装 Rust 及两个目标。完整环境按要运行的架构执行
`make setup ARCH=rv` 或 `make setup ARCH=la`，缺少可自动安装的交叉工具链时调用用户空间 setup，
检查 QEMU 与 `mke2fs`，成功后预取内核和宿主测试依赖。只有宿主测试需求时可只准备 Rust 并运行
`python3 scripts/testing/host_tests.py --fetch`。若还要执行完整 `make test-host`，需在联网时额外运行
`cargo fetch --locked`，供内核 feature 检查读取完整依赖图。

```sh
git diff --check
python3 scripts/testing/host_tests.py --list
python3 scripts/testing/host_tests.py --case process --case abi --case elf
make test-host
```

`make test-host` 依次执行离线 Rust 组件与模块测试、Python 脚本测试、feature 契约检查和
`python3 scripts/maintenance/check_offline_docs.py --content-audit`。
模板编译仓库原源码，锁文件使用 `os/Cargo.lock` 的临时副本。手工从子 workspace 启动 Cargo
可能产生另一套依赖解析结果。缓存、分组、失败复现见[宿主测试说明](../workflows/host-tests.md)。

### 第 1 层：完整目标 check

```sh
make doctor-build ARCH=rv
make doctor-build ARCH=la
make check ARCH=rv
make check ARCH=la
```

`doctor-build` 检查工具链和回归工具，`doctor` 用于调试工具检查。`check` 只验证所选目标和 feature 可编译。
`pre` 和 `final` 选择默认镜像和产物名，不能用两个 PROFILE 的通过替代两种架构或 feature 开关。

### 临时盘接口和启动回归

```sh
make test-qemu ARCH=rv SMP=2 CASE='fd lifecycle ipc'
make test-qemu ARCH=la SMP=2 CASE='abi mm credentials compat net'
make test-boot ARCH=rv SMP=2
make test ARCH=la SMP=2
```

- [接口回归](../workflows/kernel-design.md) 把用户程序交叉编译后写入临时 ext4 盘，检查串口标记、退出状态和关机。省略 `CASE` 运行全部用例。按改动在两架构重复同一组。
- [引导回归](../workflows/initramfs.md) 包含外部无盘归档、内嵌初始根、换根、自定义队列和默认队列。负例中的退出码属于预期断言，以脚本逐项核对结果为准。
- `make test` 顺序执行 test-host、所选架构的 test-qemu 和 test-boot。不要并行运行两个会产生同名内核的测试。它们不依赖比赛盘，正式比赛镜像仍需单独验证。

### 第 2 层：单核定向 shell

```sh
make shell ARCH=rv PROFILE=final SMP=1
```

单核用于减少竞争变量，运行最小 raw syscall、小文件、单进程/线程用例。确认失败可重复后再上 SMP。

### 第 3 层：SMP 定向脚本

在评测镜像副本中准备 `/root/regression.sh`，确保脚本在初始根的 bind 路径可见。若使用含完整 init 的系统盘，手动 `MODE=run` 时要按 `/newroot` 下的实际路径定位。

```sh
make run ARCH=rv PROFILE=final SMP=8 \
  MODE=run SDCARD=/tmp/competition-copy.img SCRIPT=/root/regression.sh
```

脚本应打印唯一 BEGIN/CASE/RESULT/END marker，每个 case 独立记录 rc。不要只依靠最后一个 shell `$?`。

### 第 4 层：auto 启动与完整比赛队列

先用 [initramfs 启动回归](../workflows/initramfs.md) 运行临时盘上的换根与脚本选择测试，
再用对应比赛镜像核验实际负载。

```sh
make run ARCH=rv PROFILE=pre MODE=auto SMP=8
make run ARCH=rv PROFILE=final MODE=auto SMP=8
```

`PROFILE` 选择默认镜像和内核产物名。先确认 [initramfs 启动脚本](../../user/initramfs/etc/init.sh)
走了哪条路径。镜像有可执行的 `/sbin/init` 时，auto 通过 `switch_root` 交给磁盘 init。
比赛镜像由 [competition.sh](../../user/initramfs/lib/wateros/competition.sh) 调度，
优先执行磁盘上的 `/etc/wateros/competition.sh`。缺少自定义队列时，用
`/glibc/cagent_testcode.sh` 区分决赛脚本与初赛的 `*_testcode.sh`。
用 `[init] dispatch`、`[init] program=...` 或自定义脚本的标记核对实际运行的负载。

### 第 5 层：重复/长时压力

至少跑两轮，比较第二轮前后对象数和内存。第一次运行包含动态链接、页缓存和一次性 registry 分配，不能单独据此判泄漏。

## 4. operator 冒烟

[`operator_smoke.py`](../../os/scripts/testing/operator_smoke.py) 驱动串口 PTY，覆盖：shell prompt、pipe/file、后台 wait、Ctrl-C、raw TTY、shell 退出后救援 shell；可选 Vim。

```sh
python3 scripts/testing/operator_smoke.py \
  --arch rv --profile final --smp 1 --log /tmp/operator-rv-final.log
```

指定 `--mode run --script /glibc/basic_testcode.sh` 时，测试等待该脚本退出码为零并确认关机。
两种模式都使用快照，只管理本轮进程组，并保存串口日志。失败时检查最后成功的标记。
`--no-build` 直接使用 `make boot`，需核对现有内核的模式、脚本路径和 shell。

## 5. LTP 定向回归

[`guest_read_family_regression.sh`](../../os/scripts/testing/guest_read_family_regression.sh) 是 read/pipe/socket/eventfd 的 guest 侧稳定 marker 样板：

```text
READ_FAMILY_BEGIN
READ_FAMILY_CASE_BEGIN case=<name>
READ_FAMILY case=<name> ok=true|false rc=<n>
READ_FAMILY_RESULT passed=<n> failed=<n> missing=<n>
```

可以通过环境变量换目录、timeout 和 case 集合。新增模块定向脚本也应使用这种逐 case marker，而不是打印固定的 `FAIL ...` 字样再依赖不可靠的 shell 状态。

LTP 判定优先级：

1. `TBROK`：测试基础设施或前置条件断裂；
2. `TFAIL`：断言失败；
3. `TCONF`：环境不支持，不能计成功也通常不算内核失败；
4. `TPASS`：对应子断言通过；
5. case/wrapper rc 与 Summary：辅助校验完整性。

[`ltp_sum_passed.py`](../../os/scripts/testing/ltp_sum_passed.py) 能汇总 Summary 的 passed 数和 RUN case 数：

```sh
python3 scripts/testing/ltp_sum_passed.py /tmp/wateros-ltp.log
```

它不替代 TFAIL/TBROK 分类。`TPASS` 行数也只是参考，同一个 case 可包含多个断言。

## 6. LTP hang 定位与镜像裁剪

[`ltp_hang_iterate.sh`](../../os/scripts/testing/ltp_hang_iterate.sh) 在独立镜像副本中写入
续跑脚本。RV 上先测 glibc，再测 musl。持续无输出且最后一条 RUN 没有对应完成记录时，
工具把用例记入 `ltp_log/ltp-*/stalled.txt`，从下一项继续。出现停滞后，即使续跑完成，
最终也会返回非零。保留每个 libc 的分轮日志。正式验收应直接运行完整镜像上的原始脚本。

[`ltp_prune_sdcard_before.sh`](../../os/scripts/testing/ltp_prune_sdcard_before.sh) 用 debugfs
在新副本中删除目标用例之前的二进制。先用 `--dry-run` 预览，确认后去掉该参数，
再用工具输出的 `SDCARD=...` 指定裁剪副本。

```sh
./scripts/testing/ltp_prune_sdcard_before.sh \
  --img /tmp/sdcard-rv-ltp.img --before mmapstress01 --libc musl --dry-run
```

原则：

- 永远操作明确的镜像副本，不对基线镜像直接写。
- 保留原始完整日志、裁剪列表和起始 case。
- hang 的判据必须包含“最后 marker 多久未变化”和宿主/guest CPU 状态。
- 被人工终止的 case 标为 timeout/hang，不标 TFAIL，除非测试自身产生 TFAIL。

## 7. 阶段与性能测试

分组入口共用 [run_workloads.py](../../os/scripts/testing/run_workloads.py)。
每个 `SCRIPT` 都单独启动 QEMU 并使用新快照。脚本之间不能依赖上一轮写入的文件。
保留原始日志时，为每次批跑指定独立目录。

```sh
./scripts/testing/run_phase_tests.sh --arch rv --log-dir /tmp/wateros-phase-rv
./scripts/testing/run_perf_bringup_phases_la.sh --sdcard ./sdcard-la.img --log-dir /tmp/wateros-perf-la
```

`host_elapsed` 从宿主看见脚本启动标记时计到 QEMU 退出，包含关机时间。
比较具体 benchmark 时应使用 guest 工具输出的样本和单位。各组默认日志、镜像覆盖参数
与 LTP 历史清单的启用条件见[测试脚本说明](../../os/scripts/README.md#testing功能与性能测试)。

## 8. QEMU 日志解析

[`parse_qemu_test_log.py`](../../os/scripts/testing/parse_qemu_test_log.py) 按
`[init] program=/path start` 切块，匹配同一路径的 `exit_code=N`，缺少退出码时显示 `?`。
旧日志的 `[busybox-bringup] script_path` 也可识别。LTP 的 `FAIL LTP CASE name : 0`
仅表示该用例退出码为零。结果为空或 total=0 时，应检查原日志是否包含预期标记。

可靠解析器应：

1. 去 ANSI 色码但保留原日志；
2. 以明确 BEGIN/END marker 切块；
3. 检测缺失 END、panic、kill 和 QEMU 非零退出；
4. LTP 单独统计 TFAIL/TBROK/TCONF/TPASS 和 case 数；
5. benchmark 验证样本数和单位；
6. 输出 machine-readable JSON/CSV 以及人类摘要；
7. 把无法判定标 UNKNOWN，而不是 PASS。

## 9. MM/task/IPC 压力

### forkheavy

```sh
cat /proc/meminfo
stress-ng --forkheavy 4 --timeout 60s --metrics-brief
cat /proc/meminfo
```

记录 stressor rc、fork/exit/reap 计数、heap used/free、task/zombie、aspace/VMA、fd/OFD/pipe、futex waiter、signal/robust/SHM 表项。只看 `/proc/meminfo` 的 guest 物理内存不足以判断固定内核 heap。

### mmap/file writeback

```sh
stress-ng --mmap 1 --mmap-file --mmap-bytes 16M --timeout 10s
```

另写一个确定性用例：创建文件、shared mmap、跨页修改、msync/munmap、关闭、重开校验；再让进程不显式 munmap 直接 exit。两条路径都不能出现重复销毁或 writeback warning。

### pipe/eventfd/socket

必须包含坏用户指针回滚、signal interrupt、nonblock、poll/epoll、dup/fork 和最后关闭。吞数据、永久 reservation、持锁睡眠通常只在这些组合中出现。

## 10. 文件系统与持久化

snapshot 模式验证的是 guest 本轮可见性，不证明落盘。持久化回归使用可恢复副本：

```sh
cp /path/base.img /tmp/wateros-fs-regression.img
make shell ARCH=rv PROFILE=final \
  SDCARD=/tmp/wateros-fs-regression.img SNAPSHOT=0 WRITE_DISK=1
```

guest 内执行 create/write/fsync/rename/unlink，然后正常 shutdown，重新启动读回。保留 fsync 与 block flush 日志；普通 write throughput 成功但 fsync `EIO` 时只能报告“缓存写入完成、持久化失败”。

## 11. benchmark 口径

### cyclictest

记录 timer 精度支持、线程 affinity、priority、每线程样本数。样本数为 0 的线程没有 Avg/Max，不能纳入平均。压力前后比较使用相同 SMP 和 workload。

### libcbench

保留每个 micro-benchmark 原始名称、耗时和内存单位。总运行时间不能替代单项结果；malloc、pthread、string/stdio 应分组展示。

### lmbench

确认被 exec 的 helper 路径存在。日志出现 `not found` 时，对应 fork+shell 等数据无效，即使 benchmark 打印了数值。区分 latency 的 μs 与 bandwidth 的 MB/s/KB/s。

### iozone

记录 file size、record size、进程数、parent/children 口径、缓存/同步选项。自动模式失败后单项模式完成，不能把两者合并成“iozone 完整通过”。

## 12. PPT 数据表模板

| 字段 | 内容 |
| --- | --- |
| Test group/case | 原始稳定名称 |
| Environment ID | arch-profile-SMP-memory-image checksum |
| Command | 完整 guest 命令 |
| Start/end/elapsed | 单调时间优先 |
| Samples | 有效样本数 |
| Metric/unit | 原始值与单位 |
| Wrapper rc | 顶层返回值 |
| Assertions | pass/fail/brok/conf |
| Kernel anomalies | panic/OOM/warning 数 |
| Validity | valid/partial/invalid/unknown |
| Notes | 缓存预热、路径缺失、fsync 失败等 |

图表只使用 `valid` 数据；`partial` 可展示但必须标注限制。一次运行的原始日志不可覆盖，整理后的表要能反向定位原行。

## 13. 提交记录模板

```text
Change:
Risk owner/lifecycle:

Static:
- rv/pre check: PASS|FAIL
- rv/final check: PASS|FAIL
- la/pre check: PASS|FAIL
- la/final check: PASS|FAIL
- host tests: passed/failed/total + failed names

Runtime:
- minimal case:
- SMP case:
- repeated stress:
- full queue:

Resources before/after:
Known warnings:
Not run and reason:
Log paths/checksums:
Conclusion: PASS|PARTIAL|FAIL
```

只要还有未运行项或已知异常，结论应为 PARTIAL。这样下一位线下开发者可以从明确缺口继续，而不是重新猜测“应该已经测过”。
