//! ELF 头部、装载段和 VMA 的纯逻辑。实际装页及 TLB 刷新需在目标架构验证。
#![no_std]

extern crate alloc;
extern crate mm_api as api_v0;

#[allow(dead_code)]
#[path = "../../../components/wateros-mm/mm-impl/common/src/elf/header.rs"]
mod header;
#[allow(dead_code)]
#[path = "../../../components/wateros-mm/mm-impl/common/src/vma.rs"]
mod vma;
