# 脚本使用指南

[项目首页](../../../README.md) · [工具总览](../README.md) · [脚本清单](../../../os/scripts/README.md)

WaterOS 的脚本已经按使用场景整理到 `os/scripts/`。本页帮助开发者判断应该使用
Makefile 还是直接调用脚本；完整文件清单、参数示例和副作用说明统一维护在
[`os/scripts/README.md`](../../../os/scripts/README.md)，这里不再复制。

## 先选择入口

优先在仓库根运行 [`./wos`](../wos.md)。`./wos plan --json` 可查看工作目录、
命令与环境增量。已有 Make 工作流仍可从 `os/` 执行。

```bash
cd os
make show-config ARCH=rv PROFILE=pre
make build ARCH=rv PROFILE=pre
make run ARCH=rv PROFILE=pre
```

Makefile 负责校验参数、选择 Cargo features、确定内核和镜像，并调用底层 QEMU 或调试
脚本。只有以下情况适合直接进入 `scripts/`：

- [准备并离线执行宿主测试](../../workflows/host-tests.md)，使用 `make test-host`。
- [运行内核接口回归](../../workflows/kernel-design.md)，使用 `scripts/testing/kernel_design_smoke.py`。
- [验证 initramfs、换根和比赛队列](../../workflows/initramfs.md)，使用 `scripts/testing/initramfs_smoke.py`。
- 分析 PC、等待时间或 syscall 热点；
- 静态盘点 ELF 及其递归动态库依赖的 Linux syscall 候选；
- 执行与某项优化绑定的最小验收；
- 分阶段运行比赛 workload；
- 维护 feature 配置树；
- 调试 Makefile 调用的底层工具；
- 安装工具链或执行仓库维护操作。

Makefile 的目标、参数传播和扩展方式见 [`../makefile.md`](../makefile.md)。面向使用者的
完整参数表见根目录 [`README.md`](../../../README.md#构建配置)。

## 按场景查找

| 场景 | 目录 | 进一步说明 |
|:--|:--|:--|
| QEMU 启动、CPU 绑定与并行运行 | `os/scripts/run/` | [`os/scripts/README.md#run运行与-qemu-编排`](../../../os/scripts/README.md#run运行与-qemu-编排) |
| Cargo feature 配置 | `os/scripts/config/` | [`os/scripts/README.md#configfeature-配置`](../../../os/scripts/README.md#configfeature-配置) |
| GDB、停滞检测与符号解析 | `os/scripts/debug/`、`gdb/` | [`../debugging.md`](../debugging.md) |
| 功能、性能与 LTP 测试 | `os/scripts/testing/` | [`os/scripts/README.md#testing功能与性能测试`](../../../os/scripts/README.md#testing功能与性能测试) |
| PC 与等待热点 | `os/scripts/pc-hot/` | [`../pc-hot.md`](../pc-hot.md) |
| syscall 画像 | `os/scripts/syscall-profile/` | [`syscall-profile/README.md`](../../../os/scripts/syscall-profile/README.md) |
| ELF 与 syscall 静态审计 | `os/scripts/analysis/` | [`../elf-syscalls.md`](../elf-syscalls.md) |
| 工具链和测试环境安装 | `os/scripts/setup/` | [`os/scripts/README.md#setupmaintenance-与-competition`](../../../os/scripts/README.md#setupmaintenance-与-competition) |
| 环境准备 | [environment.py](../../../os/scripts/setup/environment.py) | 默认只读检查，安装需 `--install`，详见 [Makefile](../makefile.md) |
| 宿主回归 | [host_tests.py](../../../os/scripts/testing/host_tests.py) | `--list` 列组，`--fetch` 仅预取，`--case` 选择组 |
| 组件依赖方向 | [check_dependencies.py](../../../os/scripts/maintenance/check_dependencies.py) | 只读组件 Cargo 清单，检查跨层引用，含未启用的可选后端 |
| 离线文档检查 | [check_offline_docs.py](../../../os/scripts/maintenance/check_offline_docs.py) | 从 `os/` 运行 `python3 scripts/maintenance/check_offline_docs.py --content-audit`，检查组件手册、离线文档、AI 索引中的 Rust 定义与 C 回归索引，跳过 Cargo 的 `target/` 目录 |
| 清理、统计和仓库导出 | `os/scripts/maintenance/` | 同上 |
| 比赛平台辅助 | `os/scripts/competition/` | 同上 |

## 状态影响

脚本目录不是一组只读工具。直接运行前应根据文件头和脚本总览确认状态影响：

- `testing/run_workloads.py` 通过 `make run MODE=run SCRIPT=...` 逐个运行脚本，每次使用新快照。重复运行会覆盖同名阶段日志，保留旧结果时请指定新的 `--log-dir`。
- LTP 裁剪和迭代工具只在 `os/ltp_log/` 下新建的镜像副本中写入。历史排除清单只供显式指定 `--legacy-skip` 的迭代诊断使用。详见[测试脚本说明](../../../os/scripts/README.md#testing功能与性能测试)。
- `config/apply-config-as-default-features.bash` 会改写多个 `Cargo.toml`；
- `config/rust-analyzer-apply-config.bash` 会写入编辑器配置；
- `maintenance/update*.sh` 会执行 `git add --all`；
- `make export` 会覆盖 `~/project/WaterOS_gitlab/os/` 和 `~/project/WaterOS_gitlab/user/` 的同名文件。
  一同导出 `configs/platforms/`，`user/` 仅同步内嵌 initramfs 的构建输入。先用 `bash scripts/maintenance/export-to-gitlab.bash --help`
  核对路径和范围。脚本会复制已跟踪文件的未提交修改，详见[导出说明](../../../os/scripts/README.md#setupmaintenance-与-competition)。
- `setup/` 中部分脚本会调用 `sudo`、访问网络或启动 Docker；
- `competition/` 的本地配置可能包含认证信息，不得提交。

运行会写盘的测试时，应使用可恢复的镜像副本或 qcow2 overlay。运行会改源码的脚本前，
先确认 Git 工作区状态；脚本异常退出后也要检查临时备份是否已经恢复。

## 路径约定

稳定入口应通过 Makefile 调用，不应依赖脚本移动前位于 `scripts/` 根目录的旧路径。直接
引用时使用新的分类路径，例如：

```bash
python3 ./scripts/debug/wateros_debug.py --help
python3 ./scripts/run/qemu_run.py --help
./scripts/testing/run_phase_tests.sh --help
```

历史实验报告中的旧命令用于记录当时环境，不代表当前推荐入口。当前路径始终以
[`os/scripts/README.md`](../../../os/scripts/README.md) 和 `os/Makefile` 为准。

## 日志规范

Shell 脚本统一使用 `os/scripts/source/console.bash`，Python 脚本统一使用
`os/scripts/source/logging_utils.py`。操作日志使用稳定格式：

```text
[COMPONENT][LEVEL] 动作或结果 key=value
```

级别只使用 `TRACE`、`DEBUG`、`INFO`、`WARN` 和 `ERROR`。组件名描述日志来源，例如
`QEMU`、`CONFIG`、`DEBUG` 和 `TEST`。路径、架构、阶段、计数及退出码等可检索信息使用
`key=value`，不藏在括号、冒号后的补充说明或带感叹号的提示中。

帮助文本、表格、JSON、TSV、Markdown 报告和 guest 测试协议属于程序输出，不添加日志
前缀。日志写入 stderr，机器可读结果写入 stdout，因此脚本可以安全参与管道组合。输出
重定向时自动关闭 ANSI 颜色，也可通过 `NO_COLOR=1` 显式关闭。
