//! Linux IPv4 sockaddr_in 布局与 socklen_t 输入输出约定。

use crate::user_copy::{copy_from_user_struct, copy_to_user, copy_to_user_struct};
use api_v0::ErrNo;
use zerocopy::{FromBytes, Immutable, IntoBytes};

#[repr(C)]
#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable)]
pub(super) struct SockAddrIn {
    pub sin_family : u16,
    /// 网络字节序端口。
    pub sin_port : u16,
    pub sin_addr : [u8; 4],
    sin_zero : [u8; 8],
}

const _ : () = assert!(core::mem::size_of::<SockAddrIn>() == 16);

impl SockAddrIn {
    pub fn new(ip : [u8; 4], port : u16) -> Self {
        Self { sin_family : 2,
               sin_port : port.to_be(),
               sin_addr : ip,
               sin_zero : [0; 8] }
    }

    /// 截断仅影响写入内容，返回值始终为完整地址所需的字节数。
    pub fn write_prefix(&self, ptr : usize, capacity : u32) -> Result<u32, ErrNo> {
        if capacity > i32::MAX as u32 {
            return Err(ErrNo::EINVAL);
        }
        let bytes = self.as_bytes();
        let len = bytes.len()
                       .min(capacity as usize);
        if copy_to_user(ptr, &bytes[..len])? != len {
            return Err(ErrNo::EFAULT);
        }
        Ok(bytes.len() as u32)
    }
}

/// 先捕获地址容量，避免阻塞接收后再次读取已可能变化的长度。
pub(super) struct AddressOutput {
    addr : usize,
    len_ptr : usize,
    capacity : u32,
}

impl AddressOutput {
    pub fn read(addr : usize, len_ptr : usize) -> Result<Self, ErrNo> {
        if addr == 0 {
            return Err(ErrNo::EFAULT);
        }
        let capacity = copy_from_user_struct::<u32>(len_ptr)?;
        if capacity > i32::MAX as u32 {
            return Err(ErrNo::EINVAL);
        }
        Ok(Self { addr,
                  len_ptr,
                  capacity })
    }

    pub fn optional(addr : usize, len_ptr : usize) -> Result<Option<Self>, ErrNo> {
        if addr == 0 {
            return Ok(None);
        }
        Self::read(addr, len_ptr).map(Some)
    }

    pub fn write(&self, ip : [u8; 4], port : u16) -> Result<(), ErrNo> {
        let size = SockAddrIn::new(ip, port).write_prefix(self.addr, self.capacity)?;
        copy_to_user_struct(self.len_ptr, &size)
    }
}
