/*!
 * `arm-devs` — the Versatile Express device model for the Rust A32 core.
 *
 * The JS reference (`js/vexpress.js`) implements these devices as browser
 * objects with string-keyed register maps.  This crate is the Rust port of the
 * subset Linux 3.10 needs to reach userspace:
 *
 * - flat RAM,
 * - the system registers (SYS_ID, 24 MHz clock, config interface),
 * - the SP810 system controller,
 * - a PL011 UART,
 * - the SP804 dual timer,
 * - the GIC (distributor + CPU interface),
 * - a legacy virtio-mmio 9P device (when a share is installed)
 *   or a silent virtio-mmio stub otherwise,
 * - an optional legacy virtio-mmio network device (when a MAC is installed).
 *
 * Everything is `no_std` + `alloc` and `#![forbid(unsafe_code)]`.  Device
 * accesses are total: unknown guest-chosen offsets read as zero and writes are
 * ignored rather than panicking.  Time is supplied by the caller through
 * [`machine::Machine::poll`]; the crate never reads a host clock.
 */

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod brix_gpu;
pub mod gic;
pub mod machine;
pub mod ram;
pub mod sysctl;
pub mod sysreg;
pub mod timer;
pub mod uart;
pub mod virtio9p;
pub mod virtio_net;

#[cfg(test)]
extern crate std;

pub use brix_gpu::BrixGpu;
pub use gic::Gic;
pub use machine::Machine;
pub use ram::{Ram, RAM_HIGH_BASE, RAM_LOW_MAX};
pub use sysctl::SysCtrl;
pub use sysreg::SysRegs;
pub use timer::Timer;
pub use uart::Uart;
pub use virtio9p::{Virtio9p, VIRTIO_IRQ};
pub use virtio_net::{VirtioNet, VIRTIO_NET_IRQ};
