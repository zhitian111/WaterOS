//! 只编译参数解码和用户 ABI 布局，mm::api 指向内核同一份 MM 契约。
#![no_std]

extern crate alloc;
pub extern crate mm_api as api;
extern crate self as mm;
extern crate syscall_api as api_v0;

#[allow(dead_code)]
#[path = "../../../components/wateros-syscall/syscall-impl/impl-kernel/src/user_copy/abi.rs"]
mod abi;
#[allow(dead_code)]
#[path = "../../../components/wateros-syscall/syscall-impl/impl-kernel/src/sys/mem/flags.rs"]
mod flags;
#[allow(dead_code)]
#[path = "../../../components/wateros-syscall/syscall-impl/impl-kernel/src/user_copy/path.rs"]
mod path;
