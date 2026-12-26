//! 多个 Linux generic64 系统调用共用的用户数据布局。
//!
//! 布局与输入语义分开。utimensat 等接口允许特殊时间值，只有要求非负时长的调用
//! 才使用 duration_ns。所有数字宽度在两种 64 位目标上由下方布局断言固定。

use api_v0::ErrNo;
use zerocopy::{FromBytes, FromZeros, Immutable, IntoBytes};

/// 结构与数组只有完整复制后才能解释，流式 I/O 仍走原始字节进度接口。
pub(super) fn require_exact(copied : usize, expected : usize) -> Result<(), ErrNo> {
    if copied != expected {
        return Err(ErrNo::EFAULT);
    }
    Ok(())
}

pub(super) fn read_value<T : FromBytes + IntoBytes>(read : impl FnOnce(&mut [u8])
                                                           -> Result<usize, ErrNo>)
                                                    -> Result<T, ErrNo> {
    let mut value = T::new_zeroed();
    let bytes = value.as_mut_bytes();
    require_exact(read(bytes)?, bytes.len())?;
    Ok(value)
}

const NS_PER_SECOND : u128 = 1_000_000_000;
const US_PER_SECOND : u128 = 1_000_000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, FromBytes, IntoBytes, Immutable)]
pub(crate) struct UserTimespec {
    pub sec : isize,
    pub nsec : isize,
}

impl UserTimespec {
    /// 校验非负秒与纳秒分量。64 位有符号秒数换成纳秒一定能放入 u128。
    pub fn duration_ns(self) -> Result<u128, ErrNo> {
        if self.sec < 0 || !(0..1_000_000_000).contains(&self.nsec) {
            return Err(ErrNo::EINVAL);
        }
        Ok(self.sec as u128 * NS_PER_SECOND + self.nsec as u128)
    }

    pub fn from_ns(ns : u128) -> Self {
        Self { sec : isize::try_from(ns / NS_PER_SECOND).unwrap_or(isize::MAX),
               nsec : (ns % NS_PER_SECOND) as isize }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, FromBytes, IntoBytes, Immutable)]
pub(crate) struct UserTimeVal {
    pub sec : isize,
    pub usec : isize,
}

impl UserTimeVal {
    pub fn duration_ns(self) -> Result<u128, ErrNo> {
        if self.sec < 0 || !(0..1_000_000).contains(&self.usec) {
            return Err(ErrNo::EINVAL);
        }
        Ok(self.sec as u128 * NS_PER_SECOND + self.usec as u128 * 1_000)
    }

    fn from_us(us : u128) -> Self {
        Self { sec : isize::try_from(us / US_PER_SECOND).unwrap_or(isize::MAX),
               usec : (us % US_PER_SECOND) as isize }
    }

    /// 读取当前时刻时截断亚微秒部分。
    pub fn from_ns(ns : u128) -> Self { Self::from_us(ns / 1_000) }

    /// 仍然生效的定时器剩余不足一微秒时必须返回非零值。
    pub fn from_remaining_ns(ns : u128) -> Self { Self::from_us(ns.div_ceil(1_000)) }
}

#[repr(C)]
#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable)]
pub(crate) struct UserIoVec {
    pub base : usize,
    pub len : usize,
}

const _ : () = {
    assert!(core::mem::size_of::<UserTimespec>() == 16);
    assert!(core::mem::size_of::<UserTimeVal>() == 16);
    assert!(core::mem::size_of::<UserIoVec>() == 16);
};

/// siginfo_t 的前 16 字节为公共头，信号和 waitid 根据各自事件填充 payload。
#[repr(C)]
#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable)]
pub(crate) struct UserSigInfo {
    pub signo : i32,
    pub errno : i32,
    pub code : i32,
    pub pad : i32,
    pub payload : [u8; 112],
}

const _ : () = assert!(core::mem::size_of::<UserSigInfo>() == 128);

impl UserSigInfo {
    pub fn for_signal(sig : usize) -> Self {
        Self { signo : sig as i32,
               ..Self::new_zeroed() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_fields_are_signed_and_subseconds_are_bounded() {
        assert_eq!(UserTimespec { sec : -1, nsec : 0 }.duration_ns(),
                   Err(ErrNo::EINVAL));
        assert_eq!(UserTimespec { sec : 0,
                                  nsec : 1_000_000_000 }.duration_ns(),
                   Err(ErrNo::EINVAL));
        assert_eq!(UserTimeVal { sec : 0, usec : -1 }.duration_ns(),
                   Err(ErrNo::EINVAL));
        assert_eq!(UserTimeVal { sec : 0,
                                 usec : 1_000_000 }.duration_ns(),
                   Err(ErrNo::EINVAL));
        let latest = UserTimespec { sec : isize::MAX,
                                    nsec : 999_999_999 };
        assert_eq!(UserTimespec::from_ns(latest.duration_ns()
                                               .unwrap()),
                   latest);
    }

    #[test]
    fn readings_truncate_and_remaining_time_rounds_up() {
        assert_eq!(UserTimeVal::from_ns(1),
                   UserTimeVal::default());
        assert_eq!(UserTimeVal::from_remaining_ns(1).duration_ns(),
                   Ok(1_000));
        assert_eq!(UserTimeVal::from_remaining_ns(999_999_999),
                   UserTimeVal { sec : 1, usec : 0 });
    }

    #[test]
    fn incomplete_structs_never_reach_callers() {
        assert_eq!(read_value::<u32>(|bytes| {
                       bytes[0] = 1;
                       Ok(1)
                   }),
                   Err(ErrNo::EFAULT));
        assert_eq!(read_value::<u32>(|_| Err(ErrNo::ENOMEM)),
                   Err(ErrNo::ENOMEM));
        assert_eq!(read_value::<u32>(|bytes| {
                       bytes.copy_from_slice(&0x11223344u32.to_ne_bytes());
                       Ok(bytes.len())
                   }),
                   Ok(0x11223344));
    }
}
