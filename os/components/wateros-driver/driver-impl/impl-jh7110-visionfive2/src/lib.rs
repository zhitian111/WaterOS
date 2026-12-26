//! VisionFive 2 / JH7110 机器驱动：DTB 优先的设备发现与延迟硬件激活（fail-closed）。

#![no_std]
extern crate alloc;

pub mod gmac;
pub mod mmc;
pub mod plic;
pub mod rtc;
pub mod syscrg;
pub mod topology;
pub mod uart;

use api_v0::{DriverResult, MachineDriver};
use common::bringup::Bringup;

static BOOT : Bringup = Bringup::new();
pub struct Machine;
static MACHINE : Machine = Machine;

pub fn machine() -> &'static dyn MachineDriver { &MACHINE }

#[cfg(target_arch = "riscv64")]
fn platform_dtb_pa() -> usize { platform::dtb_pa() }
#[cfg(not(target_arch = "riscv64"))]
fn platform_dtb_pa() -> usize { 0 }

impl MachineDriver for Machine {
    fn init_after_boot(&self) -> DriverResult<()> {
        BOOT.run(|| {
                let board = topology::discover(platform_dtb_pa())?;
                topology::store(board.clone());
                if let Some(console) = board.console_uart {
                    let index = uart::register(console);
                    log::info!("[driver][visionfive2] registered console uart #{} base={:#x} \
                                layout={:?}",
                               index,
                               console.mmio.base,
                               console.layout);
                } else {
                    log::warn!("[driver][visionfive2] DTB has no supported /chosen console UART; \
                                early console remains available");
                }
                character::register_builtin_character_devices();
                if let Some(plic) = board.plic {
                    log::info!("[driver][visionfive2] PLIC discovered base={:#x} size={:#x} \
                                sources={} contexts={}; source activation requires an explicit \
                                IRQ handler",
                               plic.mmio.base,
                               plic.mmio.size,
                               plic.sources,
                               plic.contexts.len());
                }
                for host in &board.mmc_hosts {
                    let plan = mmc::bring_up_plan(host);
                    log::info!("[driver][visionfive2] MMC bring-up plan base={:#x} irq={} \
                                width={} max_hz={:?} blockers={:?}; activation=UNVERIFIED",
                               plan.host.mmio.base,
                               plan.host.irq,
                               plan.host.bus_width,
                               plan.host
                                   .max_frequency_hz,
                               plan.blockers);
                    match mmc::activate_and_register_readonly(host) {
                        Ok(index) => log::info!("[driver][visionfive2] MMC host base={:#x} \
                                                 activated; registered block device #{}",
                                                host.mmio.base,
                                                index),
                        Err(err) => log::error!("[driver][visionfive2] MMC host base={:#x} \
                                                 activation failed: {}",
                                                host.mmio.base,
                                                err),
                    }
                }
                match gmac::register_from_dtb(platform_dtb_pa()) {
                    Ok(index) => log::info!("[driver][visionfive2] GMAC registered as network \
                                             device #{}",
                                            index),
                    Err(error) => log::warn!("[driver][visionfive2] GMAC probe failed: {:?}; \
                                              network remains unavailable",
                                             error),
                }
                Ok(())
            })
    }

    fn realtime_ns(&self) -> DriverResult<Option<u64>> {
        rtc::realtime_ns(platform_dtb_pa()).map(Some)
    }

    fn test(&self) {
        topology::with_topology(|topology| {
            log::info!("[driver][visionfive2] topology={:?}; hardware MMIO/IRQ status=UNVERIFIED",
                       topology)
        });
        syscrg::test();
        uart::test();
        rtc::test();
        gmac::test();
    }
}

#[cfg(feature = "self_test")]
pub fn self_test() { MACHINE.test(); }
