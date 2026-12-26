//! 两个 QEMU virt profile 共用的启动顺序。板级代码仅需提供 register_devices、
//! realtime_ns，具体 transport 由各自的 Cargo feature 选择。

use api_v0::{DriverResult, MachineDriver};
use common::bringup::Bringup;
use fs::devfs::active_impl as devfs;

pub(crate) mod publish;
pub mod test;

pub struct Machine;
static MACHINE : Machine = Machine;
static BOOT : Bringup = Bringup::new();

/// 取得本 profile 唯一的机器驱动。
pub fn machine() -> &'static dyn MachineDriver { &MACHINE }

impl MachineDriver for Machine {
    fn init_after_boot(&self) -> DriverResult<()> { init_after_boot() }

    fn realtime_ns(&self) -> DriverResult<Option<u64>> { crate::realtime_ns().map(Some) }

    fn test(&self) { test::test() }
}

/// 完成设备注册并同步 devfs 后才发布初始化结果。无盘启动及可选设备缺失不影响其余设备。
pub fn init_after_boot() -> DriverResult<()> {
    BOOT.run(|| {
            let unbound = crate::register::register_devices()?;
            character::register_builtin_character_devices();
            devfs::set_dt_unsupported_paths(unbound);
            let nodes = devfs::refresh();
            let blocks = block::block_device_count();
            let networks = network::network_device_count();
            let characters = character::character_device_count();
            log::info!("[driver] devices registered: block={blocks} network={networks} \
                        character={characters}");
            #[cfg(feature = "display")]
            log::info!("[driver] display devices registered: count={}",
                       display::display_device_count());
            #[cfg(feature = "input")]
            log::info!("[driver] input devices registered: count={}",
                       input::input_device_count());
            log::info!("[driver] devfs refreshed, nodes={nodes}");
            if blocks == 0 {
                log::info!("[driver] no block device registered; initramfs available");
            }
            if networks == 0 {
                log::info!("[driver] no network device registered");
            }
            Ok(())
        })
}
