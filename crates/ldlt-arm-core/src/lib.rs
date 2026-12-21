/*!
 * `arm-core` — a `no_std` A32 emulator core skeleton for arm-js.
 *
 * This crate is the first Rust slice of the arm-js CPU port (backlog B16).
 * It is deliberately small and pure: no I/O, no allocation, no host clock, no
 * globals, and `#![forbid(unsafe_code)]`.  Everything the CPU needs from the
 * outside world crosses one of two traits:
 *
 * - [`bus::Bus`] for memory and memory-mapped devices;
 * - [`host::Host`] for time and optional trace hooks.
 *
 * The step loop is:
 *
 * ```text
 * fetch word at regs[15] -> decode -> check condition -> execute -> commit PC
 * ```
 *
 * Failures (an unsupported encoding, a bad address) are returned as
 * [`trap::Trap`] values.  The core never panics on guest input and never
 * aborts the process.
 *
 * Scope
 * -----
 * B16 covered a tight A32 subset (`MOV`/`MOVW`/`MOVT`, `ADD`/`SUB`/`CMP`,
 * `B`/`BL`, `LDR`/`STR` word immediate, `MUL`/`MLA`).  B17a expands that to
 * the instruction classes the freestanding UMPIRE clients use: the full
 * data-processing set, every shift form, the multiply families, bitfield and
 * extend operations, byte/halfword/signed/doubleword loads and stores, block
 * transfers, and `SVC` (reported as [`trap::Trap::Syscall`]).  Thumb, MMU,
 * CP15, exception/vector delivery, and devices remain B17–B20.
 */

#![no_std]
#![forbid(unsafe_code)]

pub mod bus;
pub mod cpu;
pub mod host;
pub mod mmu;
pub mod trap;
pub mod vfp;

#[cfg(test)]
extern crate std;

pub use bus::{Bus, Memory};
pub use cpu::{Cond, Cpsr, Cpu, Exception, Op, StepInfo, LR, PC};
pub use host::{Host, NullHost};
pub use mmu::{
    Access, Cp15, MmuFault, DOMAIN_FAULT_PAGE, DOMAIN_FAULT_SECTION, PERMISSION_FAULT_PAGE,
    PERMISSION_FAULT_SECTION, TRANS_FAULT_PAGE, TRANS_FAULT_SECTION,
};
pub use trap::Trap;
pub use vfp::Vfp;
