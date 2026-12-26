# 编码与验证约定

参考[内核工作约定](../../../os/AGENTS.md)、[架构边界](architecture.md)和[常用 Rust 写法](../../offline-development/rust-patterns.md)。

## 组件与模块

- 新增实现时检查所属 workspace、依赖、feature 传播和条件导出。保留既有默认选择，避免把组件独立构建的默认项带回内核。
- `api-v0` 用 trait、明确类型与错误表达契约。聚合层统一选择实现和再导出，复杂逻辑按语义放到状态所有者。避免循环依赖。
- 移动模块时检查父子路径、兄弟模块可见性、`pub(crate) use` 及 `cfg` 对称性。原测试随状态移动，验证功能开启和关闭两种构建。

## Rust 与并发

- 遵循仓库格式，内核按 `no_std` 编写。堆可用后才能分配，用户控制的长度先限界、检查溢出，再做可失败分配。
- 地址、页号、寄存器和时间单位用明确类型。`unsafe` 局部化并说明有效范围、别名、生命周期和中断条件。
- 用户结构通过 `user_copy` 读写，显式初始化 ABI 填充。固定结构检查完整长度，流式读取只提交成功复制的部分。保留准确 errno。
- 持 FD 表锁取得对象租约，解锁后再操作。等待前释放对象锁，在调度临界区复查条件。生产方先更新状态并解锁，再唤醒。
  其他路径查[锁顺序表](../../offline-development/data-structure-lifetimes.md)，特别检查 `match` 临时 guard 和 `Drop` 的执行位置。
- 日志沿用组件的 `log` 或 runtime 宏和稳定前缀，记录操作、对象与错误。热路径诊断受 feature 或级别控制，避免锁内递归日志和分配。

## 自检、脚本和构建

- 纯逻辑用 `#[test]` 和[宿主测试](../../workflows/host-tests.md)。启动自检按组件的 `self_test` feature 接线，核对聚合导出及 [run_self_tests](../../../os/src/main.rs)，同时检查生产配置。
- 构建、运行和 QEMU 调试从 `os/` 的 [Makefile](../../tools/makefile.md) 进入。独立组件检查要确认 manifest、目标和依赖，没有实际启动过的路径如实记录。
- 脚本说明参数、输入、输出、生成物和失败状态。改变命令或默认行为时同步帮助文本与[对应文档](documentation.md)，运行最窄安全示例并检查 `git diff --check`。
