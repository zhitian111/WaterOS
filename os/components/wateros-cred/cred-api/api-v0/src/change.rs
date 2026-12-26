//! 凭证更新请求与领域错误。用户指针、ABI 哨兵和 errno 均由 syscall 层处理。

use super::{Gid, Uid};

/// `set*id` 的三种操作。`None` 对应 setre*/setres* 的“不变”参数。
#[derive(Clone, Copy, Debug)]
pub enum IdChange<T> {
    Set(T),
    SetRe(Option<T>, Option<T>),
    SetRes(Option<T>, Option<T>, Option<T>),
}

/// 一项必须在同一份凭证上检查并提交的操作。
#[derive(Clone, Copy, Debug)]
pub enum CredentialChange<'a> {
    User(IdChange<Uid>),
    Group(IdChange<Gid>),
    Supplementary(&'a [Gid]),
    CapSet {
        effective : u32,
        permitted : u32,
        inheritable : u32,
    },
    DropBounding(u32),
    KeepCaps(bool),
    /// PR_SET_SECUREBITS 解码出的 KEEP_CAPS，额外要求 SETPCAP。
    SecureKeepCaps(bool),
    /// 仅当前线程置位，不能清除。
    NoNewPrivs,
}

/// 凭证后端的拒绝原因。失败时保持原凭证不变。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialError {
    MissingTask,
    PermissionDenied,
    InvalidArgument,
}

/// 最终加载的可执行文件属性。普通脚本使用解释器的属性。
#[derive(Clone, Copy, Debug)]
pub struct ExecFile {
    pub uid : Uid,
    pub gid : Gid,
    pub mode : u32,
}
