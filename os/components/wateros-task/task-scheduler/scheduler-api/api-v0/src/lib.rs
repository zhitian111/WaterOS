//! 调度器使用的 TaskRegistry、CPUState、等待队列和切换原因。
//! 跨容器的状态迁移和 IPI 派发由多类调度器在同一次调度决策中协调。

#![no_std]

extern crate alloc;

mod cfs_queue;
mod cpu;
mod fifo_queue;
mod registry;
mod rr_queue;
mod wait_queues;
pub use cpu::*;
pub use registry::TaskRegistry;
pub use wait_queues::WaitQueues;
