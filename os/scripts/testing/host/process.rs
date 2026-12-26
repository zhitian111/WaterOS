//! 进程表及其地址空间所有权。保留原 src/ 下的子模块解析规则。
#![no_std]

extern crate alloc;
extern crate task_api as api_v0;

#[path = "../../../components/wateros-task/task-impl/impl-core/src"]
#[allow(dead_code)]
mod task {
    pub mod address_space;
    pub mod process;
}

pub use task::{address_space, process};
