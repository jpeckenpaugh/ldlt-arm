/*!
 * `ldlt-arm-linux` — the reusable Linux boot layer for the deterministic
 * `ldlt-arm` A32 stack.
 *
 * The crate owns the pieces that are shared by the native `rbrix` runner and
 * the wasm32 browser machine:
 *
 * - [`profile`]: kernel boot profiles (Linux 2.6 through 6.19), initramfs load
 *   addresses, RAM tiers, and default RAM sizes;
 * - [`atags`]: the pre-device-tree ATAGS builder and command-line generation;
 * - [`dtb`]: device-tree magic validation plus memory-bank and initrd
 *   patchers;
 * - [`runner`]: a deterministic [`runner::Runner`] that owns a [`ldlt_arm_core::Cpu`]
 *   and a [`ldlt_arm_devs::Machine`] and implements the Linux trap policy.
 *
 * Everything is `#![no_std]` + `alloc` and `#![forbid(unsafe_code)]`. There is
 * deliberately no panic handler and no global allocator here: the host binary
 * and the wasm `cdylib` provide those.
 *
 * ```text
 * r0 = 0                 (must be zero)
 * r1 = 2272              (arch/arm/tools/mach-types: vexpress)
 * r2 = 0x0000_0100       (DTB, or ATAGS for a pre-DT kernel)
 * pc = 0x0000_8000       (raw ARM Image entry)
 * CPSR = SVC mode, I/F set, MMU off
 * ```
 */

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod atags;
pub mod dtb;
pub mod error;
pub mod profile;
pub mod runner;

#[cfg(test)]
extern crate std;

pub use atags::{build_atags, command_line as atags_command_line};
pub use dtb::{patch_dtb_initrd, patch_dtb_mem, validate_dtb, DTB_MAGIC};
pub use error::BootError;
/// Re-exported so wasm/native hosts can name the 9P `HostFs` seam without a
/// duplicate crate version.
pub use ldlt_arm9p;
pub use profile::{profile, BootProfile, BootProtocol, Kernel, PROFILES};
pub use runner::{
    BlobKind, Fault, IrqEvent, RunStatus, Runner, TrapCounts, ATAGS_BASE, DTB_BASE, IMAGE_BASE,
    INITRAMFS_BASE, MACHINE_ID, MAX_RAM_MB, MIN_RAM_MB, NS_PER_INSTRUCTION, POLL_STRIDE,
    UNDEFINED_REPEAT_LIMIT,
};
