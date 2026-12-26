//! Linux itimerspec 以纳秒表示间隔和初次到期时间。两个字段都合法后才更新计时器。

use crate::user_copy::UserTimespec;
use api_v0::ErrNo;
use ipc::signal::IntervalTimerSpec;
use zerocopy::{FromBytes, Immutable, IntoBytes};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, FromBytes, IntoBytes, Immutable)]
pub(super) struct UserItimerSpec {
    interval : UserTimespec,
    value : UserTimespec,
}

const _ : () = assert!(core::mem::size_of::<UserItimerSpec>() == 32);

impl UserItimerSpec {
    pub fn decode(self) -> Result<IntervalTimerSpec, ErrNo> {
        Ok(IntervalTimerSpec { interval_ns : self.interval
                                                 .duration_ns()?,
                               value_ns : self.value
                                              .duration_ns()? })
    }
}

impl From<IntervalTimerSpec> for UserItimerSpec {
    fn from(spec : IntervalTimerSpec) -> Self {
        Self { interval : UserTimespec::from_ns(spec.interval_ns),
               value : UserTimespec::from_ns(spec.value_ns) }
    }
}
