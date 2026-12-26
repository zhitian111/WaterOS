//! 板级设备只注册一次。注册表和 IRQ 路由在本次内核启动期间只追加，
//! 因此失败时保留原错误，不能在已经发布的设备上重新初始化 transport。

use api_v0::{DriverError, DriverResult};
use spin::Mutex;

#[derive(Clone, Copy)]
enum Phase {
    Cold,
    Probing,
    Finished(DriverResult<()>),
}

/// 每块板一个独立的初始化状态。锁只保护阶段转换，不覆盖设备访问。
pub struct Bringup(Mutex<Phase>);

impl Bringup {
    pub const fn new() -> Self { Self(Mutex::new(Phase::Cold)) }

    /// 首次调用负责探测并发布结果。完成后重用结果；并发或重入的探测返回 IoError。
    pub fn run(&self, probe : impl FnOnce() -> DriverResult<()>) -> DriverResult<()> {
        {
            let mut phase = self.0.lock();
            match *phase {
                Phase::Cold => *phase = Phase::Probing,
                Phase::Probing => return Err(DriverError::IoError),
                Phase::Finished(result) => return result,
            }
        }
        let result = probe();
        *self.0.lock() = Phase::Finished(result);
        result
    }

    /// 仅在注册及设备视图同步均成功后为真。
    pub fn ready(&self) -> bool { matches!(*self.0.lock(), Phase::Finished(Ok(()))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reentry_cannot_observe_partial_registration() {
        let init = Bringup::new();
        assert!(!init.ready());
        init.run(|| {
                assert!(!init.ready());
                assert_eq!(init.run(|| panic!("nested probe")),
                           Err(DriverError::IoError));
                Ok(())
            })
            .expect("probe");
        assert!(init.ready());
        assert_eq!(init.run(|| panic!("duplicate probe")),
                   Ok(()));
    }

    #[test]
    fn failed_probe_keeps_original_error_without_replaying_side_effects() {
        let init = Bringup::new();
        assert_eq!(init.run(|| Err(DriverError::InvalidDtb)),
                   Err(DriverError::InvalidDtb));
        assert!(!init.ready());
        assert_eq!(init.run(|| panic!("duplicate probe")),
                   Err(DriverError::InvalidDtb));
    }
}
