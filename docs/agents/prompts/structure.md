# 项目结构与定位

从 [AI 维护入口](../README.md) 按改动选择源码。组件目录、搜索词和实现位置集中在
[源码导航](../../offline-development/source-navigation-index.md)。路径以仓库根为基准。

- **内核装配**　[os/Cargo.toml](../../../os/Cargo.toml) 选择组件实现，[main.rs](../../../os/src/main.rs) 编排 BSP/AP、平台、MM、设备与服务。多数组件有独立 workspace，先核对实际成员、依赖路径和 feature。
- **启动与用户空间**　[内核入口与 PID 1](../../offline-development/boot-and-bringup.md) 解释外部或内嵌 newc、ramfs 和 `/init` 的边界。磁盘选择、换根和比赛脚本在 [user/initramfs/](../../../user/initramfs/)，用户包和镜像工具见[用户空间手册](../../../user/README.md)。
- **系统调用**　generic64 编号、参数、返回值和 errno 在 [syscall-api/api-v0](../../../os/components/wateros-syscall/syscall-api/api-v0/src/)。分发、用户拷贝和领域处理在 [impl-kernel](../../../os/components/wateros-syscall/syscall-impl/impl-kernel/src/)。扩展前沿[系统调用链](../../offline-development/adding-a-syscall.md)确认后端。
- **构建和维护**　入口见 [os/Makefile](../../../os/Makefile)、[脚本说明](../../../os/scripts/README.md)和[文档总览](../../README.md)。不把本机空目录、`target/`、日志或生成的依赖树当成当前源码结构。

增加或移动模块时，同步检查 `mod`、`#[path]`、条件导出和单元测试。目录与职责发生变化时更新直接引用它的导航、组件手册和架构图。
