# 更新现行文档

从[文档总览](../../README.md)确定页面归属，遵循[文档与注释约定](documentation.md)。优先更新已有页面，保留历史实验的输入和结论。

## 按改动选择同步点

- 组件职责、导出或调用链变化，核对组件 README、[源码导航](../../offline-development/source-navigation-index.md)、架构图和直接引用。
- 资源归属、锁顺序或失败回滚变化，核对[生命周期表](../../offline-development/data-structure-lifetimes.md)及 [AI 维护入口](../README.md)中的源码符号与回归。
- 构建、运行、调试或测试参数变化，核对 `make help`、[工具文档](../../tools/README.md)、[标准流程](../../workflows/README.md)和实际脚本。
- 新增维护规则时更新直接使用该规则的页面，其他入口保留相对链接。导出结果写明来源和再生成方式。

## 验证与交付

在 `os/` 执行 `python3 -B scripts/maintenance/check_offline_docs.py --content-audit` 和 `git diff --check`。
另核对改动页面及索引的本地链接，并运行涉及的帮助命令或最小安全示例。说明更新范围、事实来源和未验证项。
