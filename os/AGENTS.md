# WaterOS 内核协作入口

适用于 `os/`。先查看 `git status --short` 和相关 diff。工作区可能已有他人修改。
从[按任务定位源码与回归](../docs/agents/README.md)挑选相关行，核实定义、调用者及有效 feature。
索引存在时先用 CodeGraph，索引滞后时用当前源码校正。

- 从 `os/` 运行 `../wos plan --board qemu-rv --preset minimal --json` 查看最终内核、用户 ABI、
  包依赖、命令与产物。自动化使用 `--no-local` 或显式预设。新增组合优先改[预设](../configs/presets/)，
  新平台核对[板卡清单](../configs/platforms/)、[内核配方](scripts/wos_build/kernel.py)与
  [用户态工具链](../user/AGENTS.md)。构建入口和验证见[构建指南](../docs/tools/wos.md)。
- 命令从 `os/` 执行。`make help` 查看目标，`make doctor-build ARCH=rv` 只检查环境。
  工具链由 [rust-toolchain.toml](rust-toolchain.toml) 固定，首次准备见[构建文档](../docs/tools/makefile.md)。
- 修改跨组件契约前读[设计决策](../docs/decisions/README.md)和本组件 README。
  多个组件有独立 workspace。`api-v0` 是调用双方的契约，修改时核对所有实现、调用者和条件导出。
- 处理 fork、共享对象、退出、等待或锁时先读[资源生命周期](../docs/offline-development/data-structure-lifetimes.md)。
  用户拷贝、阻塞和唤醒要核对锁顺序及失败回滚。比赛队列归 `user/initramfs/`。
- 对应修改运行 `make test-host`、`make rv_check` 和 `make la_check`。内核路径改动另跑相关
  [QEMU 用例](../docs/workflows/kernel-design.md)。启动改动跑 `make test-boot ARCH=rv SMP=2`，再换 `la`。
  宿主测试无法验证切栈、页表、真实 I/O 或调度时序。
- 对照[基线与复测命令](../docs/tasks/kernel-design/maintenance.md#基线验证记录)区分已验证行为和限制。
  根目录 `make all` 会清理 `os/kernel-*` 并覆盖交付物，验证交付时使用独立副本。
- 仅在临时盘、副本或快照上测试。保留本地配置、第三方 fork 和生成物。
  变更同步到当前手册及可执行回归，历史实验保留原结论。交付列出命令、实际结果与未覆盖范围。
