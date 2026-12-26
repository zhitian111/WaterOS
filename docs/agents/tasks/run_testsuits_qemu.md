# 检查 testsuits QEMU 测例结果

## 任务目标

在 RISC-V QEMU 环境下，按**阶段**串行执行赛题根卷中的 `*_testcode.sh`，收集各组测例通过/失败/PANIC 情况，形成可复用的回归结论，并据此更新路线图与后续 syscall/VFS 修复优先级。

**本任务只负责「跑测 + 判读 + 记录」**，不在同一次对话里默认修内核（除非用户明确要求）。

## 先确认测试路径

从 `os/` 执行下文命令。检查镜像是否包含 `/glibc`、`/musl` 与所需测试脚本。
记录镜像路径、校验和、架构、SMP、内核版本和日志目录。参数及副作用见
[测试脚本说明](../../../os/scripts/README.md#testing功能与性能测试)。

| 位置 | 用途 |
|---|---|
| [user_bringup_bus.rs](../../../os/src/user_bringup_bus.rs) 和 [user_init.rs](../../../os/src/user_init.rs) | 挂载内存根并启动 PID 1 的 `/init` |
| [dispatch.sh](../../../user/initramfs/lib/wateros/dispatch.sh) | 按模式选择脚本或 shell，设置 libc 路径与工作目录 |
| [competition.sh](../../../user/initramfs/lib/wateros/competition.sh) | auto 模式下比赛镜像的自定义队列和默认队列 |
| [run_workloads.py](../../../os/scripts/testing/run_workloads.py) | 宿主阶段列表、超时和脚本结果判定 |
| [Makefile](../../../os/Makefile) 与 [qemu_run.py](../../../os/scripts/run/qemu_run.py) | 参数选择与 QEMU 设备配置 |

## 阶段与测试脚本

`run_phase_tests.sh` 的 P1 到 P6 由 `run_workloads.py` 中的 `PHASES` 定义。
每个脚本分别跑 glibc、musl 版本，每轮有独立 QEMU 快照。单个脚本 panic 后，
下一轮可独立运行。LTP 耗时较长，定向诊断时可单独运行对应 libc 版本。

| 阶段 | 脚本 | 典型依赖 |
|------|------|----------|
| **P1 basic** | `basic_testcode.sh` × glibc/musl | 文件 IO、进程、内存 syscall；`mount` 需第二块盘 |
| **P2 busybox + lua** | `busybox_testcode.sh`、`lua_testcode.sh` | shell 管道、ioctl TTY、`readv` 等 |
| **P3 benchmark** | lmbench / unixbench / libcbench / iozone | `getrusage`、信号、多进程、向量 IO |
| **P4 网络** | iperf / netperf | **QEMU 需 virtio-net**；`setsid` 等 |
| **P5 libctest + cyclictest** | libctest / cyclictest × glibc/musl | 动态链接、TLS、定时器、`get_mempolicy` 等 |
| **P6 LTP** | `ltp_testcode.sh` | 范围最广，依赖 busybox 命令与大量 syscall |

## 标准执行流程

### 1. 核对镜像与配置

```bash
test -f sdcard-rv.img
debugfs -R 'stat /glibc/basic_testcode.sh' sdcard-rv.img
make show-config ARCH=rv PROFILE=pre MODE=run SCRIPT=/glibc/basic_testcode.sh
```

P4 要检查 QEMU 网络设备和 guest 网卡探测结果。P1 若需要第二块盘，应确认当前
设备列表和测试前置条件，并在报告中区分设备缺失与内核实现错误。

### 2. 单项复现或阶段批跑

定向执行一个脚本时，将 `SCRIPT` 设置为其 guest 绝对路径。

```bash
set -o pipefail
make run ARCH=rv PROFILE=pre SNAPSHOT=1 MODE=run SCRIPT=/glibc/basic_testcode.sh \
  2>&1 | tee /tmp/wateros-basic.log
python3 scripts/testing/parse_qemu_test_log.py /tmp/wateros-basic.log
```

完整批跑时使用空日志目录。每阶段保存一份日志，`summary.log` 记录每个脚本的
退出状态和宿主耗时。未指定 `--log-dir` 时，默认位置是 `/tmp/wateros_phase_runs/`。

```bash
logs=$(mktemp -d)
./scripts/testing/run_phase_tests.sh --sdcard ./sdcard-rv.img --log-dir "$logs"
python3 scripts/testing/parse_qemu_test_log.py "$logs/P1.log"
```

### 3. 核对运行与关机

查找 `[init] program=/glibc/basic_testcode.sh start` 及同一路径的 `exit_code=N`，
确认 QEMU 正常退出。缺少结束标记或遇到 panic 时，记录最后完成的用例和首个错误，
再查 syscall 分发或 trap 路径。补充判读规则见[线下测试手册](../../offline-development/testing-playbook.md)。

## 各组测例的「通过」判读标准

**不能**仅凭 `#### OS COMP TEST GROUP START/END ####` 判断通过；必须看组内具体输出。

| 组别 | 通过标志 | 失败 / 未执行标志 |
|------|----------|-------------------|
| **basic** | 每个 `Testing <name> :` 后有 `========== END test_<name> ==========`，且无 `--- Assert Fatal ! ---` | `Assert Fatal`；`mount return: -22` 等 |
| **busybox** | 每一行 cmd 对应 `testcase busybox <line> success`（`busybox_cmd.txt` 约 55 行） | `testcase … fail`；**START/END 之间无任何 testcase 行** = 管道/循环未跑 |
| **lua** | `testcase lua <脚本> success` | `fail` 或 LoadPageFault |
| **libctest** | 大量 `Pass!`；START/END 成对 | 页故障、脚本 exit 非 0 |
| **LTP** | 按用例记录 TPASS、Summary 与退出码 | TFAIL、TBROK、TCONF、超时和缺少依赖分列 |
| **benchmark / 网络** | 脚本内子项有正常数值输出且无 PANIC | 中途 `unsupported: unknown nr=` |

### busybox 特别说明

脚本逻辑（根卷 `/glibc/busybox_testcode.sh`）：

```sh
./busybox cat ./busybox_cmd.txt | while read line; do
  eval "./busybox $line"
  # 成功则打印 testcase busybox $line success
done
```

仅出现 START/END、**没有** ~55 条 `testcase busybox …` 时，表示 **while 循环未消费任何命令**，不能记为通过。

## 交付清单

- [ ] 每轮记录架构、镜像、SMP 和脚本路径，标明独立快照或整轮 auto 队列。
- [ ] 保存原始日志路径和阶段汇总，注明缺失脚本、超时及未运行的用例。
- [ ] 按组核对断言和 benchmark 样本，将脚本退出状态与断言结果分列。
- [ ] panic 时记录脚本、syscall 编号或 trap 字段、错误行和复现命令。
- [ ] 给出下一步应检查的子系统与优先级，保留日志和镜像在本地。
