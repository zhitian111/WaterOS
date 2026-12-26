//! 低 32 位 Linux capability 编号与进程权限快照。

/// 已接入授权检查的能力，以及保留的管理能力。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Capability {
    Chown = 0,
    DacOverride = 1,
    DacReadSearch = 2,
    Fowner = 3,
    Fsetid = 4,
    Kill = 5,
    Setgid = 6,
    Setuid = 7,
    Setpcap = 8,
    NetBindService = 10,
    IpcOwner = 15,
    SysChroot = 18,
    SysPtrace = 19,
    SysPacct = 20,
    SysAdmin = 21,
    SysBoot = 22,
    SysNice = 23,
    SysResource = 24,
    SysTime = 25,
    Mknod = 27,
}

impl Capability {
    /// 对应 capget/capset 的第一个 32 位字。
    pub const fn bit(self) -> u32 { 1u32 << (self as u8) }
}

/// 进程共享的能力集合。effective ⊆ permitted ⊆ bounding，inheritable ⊆ bounding。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessCaps {
    pub effective : u32,
    pub permitted : u32,
    pub inheritable : u32,
    pub bounding : u32,
}

impl ProcessCaps {
    /// capget/capset、prctl 和 procfs 共同支持的最高编号。
    pub const CAP_LAST_CAP : u32 = u32::BITS - 1;
    const INITIAL : u32 = Capability::Chown.bit() |
                          Capability::DacOverride.bit() |
                          Capability::DacReadSearch.bit() |
                          Capability::Fowner.bit() |
                          Capability::Fsetid.bit() |
                          Capability::Kill.bit() |
                          Capability::Setgid.bit() |
                          Capability::Setuid.bit() |
                          Capability::Setpcap.bit() |
                          Capability::NetBindService.bit() |
                          Capability::IpcOwner.bit() |
                          Capability::SysChroot.bit() |
                          Capability::SysPtrace.bit() |
                          Capability::SysPacct.bit() |
                          Capability::SysAdmin.bit() |
                          Capability::SysBoot.bit() |
                          Capability::SysNice.bit() |
                          Capability::SysResource.bit() |
                          Capability::SysTime.bit() |
                          Capability::Mknod.bit();

    /// 首个用户任务的能力，包含原来依赖 UID 0 的文件权限。
    pub const ROOT : Self = Self { effective : Self::INITIAL,
                                   permitted : Self::INITIAL,
                                   inheritable : 0,
                                   bounding : u32::MAX };
}
