//! 统一导出多类调度器的创建、等待、切换和查询接口。
//! 调用方通过 wateros-task 协调进程关系和资源清理。

#![no_std]

pub use impl_multi_class::*;
