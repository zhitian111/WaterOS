//! 用户结构的精确读写。输入必须能接受任意位模式，输出必须没有隐式填充。
//! 当前地址空间和调用方捕获的地址空间共用相同的布局、长度与错误检查。

use super::{copy_from_user, copy_from_user_in_aspace, copy_to_user, mm_user_copy_errno};
use alloc::vec::Vec;
use api_v0::ErrNo;
use mm::api::addr::VirtAddr;
use mm::api::user_access::UserMemoryOps;
use mm::ActiveUserMemoryOps;
use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::abi::{read_value, require_exact};

pub(crate) fn copy_from_user_struct<T : FromBytes + IntoBytes>(ptr : usize) -> Result<T, ErrNo> {
    read_value(|bytes| copy_from_user(bytes, ptr))
}

pub(crate) fn copy_from_user_struct_in_aspace<T : FromBytes + IntoBytes>(handle : usize,
                                                                         ptr : usize)
                                                                         -> Result<T, ErrNo> {
    read_value(|bytes| copy_from_user_in_aspace(handle, bytes, ptr))
}

pub(crate) fn copy_to_user_struct<T : IntoBytes + Immutable>(ptr : usize,
                                                             value : &T)
                                                             -> Result<(), ErrNo> {
    let bytes = value.as_bytes();
    require_exact(copy_to_user(ptr, bytes)?, bytes.len())
}

pub(crate) fn copy_to_user_struct_in_aspace<T : IntoBytes + Immutable>(handle : usize,
                                                                       ptr : usize,
                                                                       value : &T)
                                                                       -> Result<(), ErrNo> {
    if ptr == 0 || handle == 0 {
        return Err(ErrNo::EFAULT);
    }
    let bytes = value.as_bytes();
    // 显式句柄可用于调度器锁内，错误路径也不能回查当前任务。
    let copied = ActiveUserMemoryOps::new(handle).copy_to_user(VirtAddr(ptr), bytes)
                                                 .map_err(mm_user_copy_errno)?;
    require_exact(copied, bytes.len())
}

/// 一次捕获用户数组。先检查总大小和最后一个字节，再尝试分配内核缓冲区。
pub(crate) fn copy_from_user_array<T : FromBytes + IntoBytes + Copy>(ptr : usize,
                                                                     count : usize)
                                                                     -> Result<Vec<T>, ErrNo> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let len = core::mem::size_of::<T>().checked_mul(count)
                                       .ok_or(ErrNo::EFAULT)?;
    if ptr == 0 ||
       len == 0 ||
       len > isize::MAX as usize ||
       ptr.checked_add(len - 1)
          .is_none()
    {
        return Err(ErrNo::EFAULT);
    }
    let mut values = Vec::new();
    values.try_reserve_exact(count)
          .map_err(|_| ErrNo::ENOMEM)?;
    values.resize(count, T::new_zeroed());
    require_exact(copy_from_user(values.as_mut_slice()
                                       .as_mut_bytes(),
                                 ptr)?,
                  len)?;
    Ok(values)
}
