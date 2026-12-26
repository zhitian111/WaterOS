# WaterOS 协作总则

先看[内核工作约定](../../../os/AGENTS.md)和 [AI 维护入口](../README.md)，按任务选择源码与回归。
需要更多细节时查[离线开发手册](../../offline-development/README.md)。

## 开始修改前

1. 查看 `git status --short` 和相关 diff，保留他人改动。明确用户要求的范围，区分分析、实现和导出。
2. 仓库已有 `.codegraph/` 时先查 CodeGraph，再用当前源码核实定义、调用者与生效的 feature。
3. 先找状态所有者。修改跨组件接口时核对契约、实现、聚合导出和全部调用点。涉及共享或回收时先查[资源与锁顺序](../../offline-development/data-structure-lifetimes.md)。
4. 按需查[结构](structure.md)、[架构](architecture.md)、[编码](coding.md)、[调试](debug_workflow.md)或[文档](documentation.md)。历史记录只说明当时结果。

## 构建与验证

从 `os/` 运行 `make help` 和 `make show-config ARCH=rv PROFILE=pre`，按[构建入口](../../tools/makefile.md)选目标。
`make run` 构建后启动，`make boot` 复用已有内核。修改平台、模式、内嵌归档或脚本参数后重新构建。
`PROFILE` 选择默认盘和产物名，实际启动由 [PID 1 与初始根](../../workflows/initramfs.md) 处理。

先跑最小相关验证，涉及共享逻辑时覆盖 RV 和 LA。组件与脚本用 [`make test-host`](../../workflows/host-tests.md)，
真实系统调用用 [`make test-qemu`](../../workflows/kernel-design.md)，引导和换根用 `make test-boot`。
文件系统写入限临时盘、快照或副本。完整评测需另用匹配的镜像，记录脚本退出码和真实断言。

## 交付

规划说明边界、依赖、顺序和风险。实现说明改动层次、验证命令、实际结果和未覆盖项。
文档或导出说明事实来源、范围与维护入口。保留失败证据，注明工具链、镜像等限制。
