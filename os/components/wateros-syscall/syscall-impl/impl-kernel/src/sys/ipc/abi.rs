//! SysV SHM、消息队列与信号量共用的 generic64 ipc64_perm 布局。

#[repr(C)]
#[derive(Clone, Copy, Default, zerocopy::FromBytes, zerocopy::IntoBytes, zerocopy::Immutable)]
pub(super) struct Ipc64Perm {
    pub key : i32,
    pub uid : u32,
    pub gid : u32,
    pub cuid : u32,
    pub cgid : u32,
    pub mode : u32,
    pub seq : u16,
    pub pad2 : u16,
    pub _pad_reserved : u32,
    pub unused1 : u64,
    pub unused2 : u64,
}

const _ : () = assert!(core::mem::size_of::<Ipc64Perm>() == 48);
const _ : () = assert!(core::mem::offset_of!(Ipc64Perm, seq) == 24);
