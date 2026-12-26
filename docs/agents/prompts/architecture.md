# 组件边界与架构审查

先沿[运行时调用链](../../offline-development/architecture-and-call-chains.md)定位状态，再对照
[设计决策](../../decisions/README.md)和[组件检查表](../../offline-development/component-change-checklists.md)确认改动层次。

## 契约与实现

- `api-v0` 维护跨实现契约、数据类型和错误语义。先验证现有接口能否表达改动。变更时核对所有实现和调用者。
- 语义模块维护状态机、锁、资源和失败恢复。聚合 crate 选择实现并导出稳定名称。跨层需要反向通知时优先使用窄回调或 trait。
- 核对根清单、组件清单和 `cfg` 的实际选择。共享策略放公共实现，例如 MM 的 ELF、VMA 与 fault。ISA 细节放 arch 或对应页表实现，板级发现和接线放 platform 与 driver。
- 内核安装初始 ramfs 并发布 PID 1。换根、动态装载器兼容链接和评测队列留在[用户态启动脚本](../../../user/initramfs/)。

## 共享与并发

先查[资源归属、生命周期和锁顺序](../../offline-development/data-structure-lifetimes.md)，写明状态键、共享条件、发布点和最后释放者。
区分 TaskId、TID、PID、地址空间、FD 槽和打开文件描述。跟踪未发布回滚、exec、exit 和 wait 各自的职责。

记录实际锁顺序，包括错误分支和最后一次引用析构。区分允许的嵌套与先取快照再换锁。
阻塞、用户拷贝、设备 I/O 和调度唤醒要核对各自的解锁点。改动后用失败、并发和编号复用路径验证。
