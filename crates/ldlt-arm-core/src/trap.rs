/*!
 * Architectural traps surfaced by the core.
 *
 * The core never performs I/O and never aborts the process.  Anything that
 * would stop the JS emulator (undefined instruction, memory fault) is returned
 * to the caller as a value.  Vector delivery itself is implemented by
 * [`crate::Cpu::deliver_trap`] / [`crate::Cpu::take_exception`]; a host runner
 * chooses when to vector a trap (for example it services [`Trap::Syscall`]
 * itself and resumes at `PC + 4`, while an undefined instruction is normally
 * vectored to the guest's Undefined handler).
 */

/// A reason an instruction could not retire normally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trap {
    /// The instruction word is not in the implemented A32 subset.
    Undefined,
    /// Fetching the instruction word failed.
    PrefetchAbort,
    /// A load or store failed.
    DataAbort,
    /// A breakpoint was requested by the host.
    Breakpoint,
    /// A word access was not word-aligned and alignment checking is enabled.
    Unaligned,
    /// `SVC #imm` was executed.  No architectural state is committed, so the
    /// host can service the call and resume at `PC + 4`; the payload is the
    /// 24-bit SVC immediate.
    Syscall(u32),
    /// A coprocessor transfer (`MCR`/`MRC`) reached the core.  The core does
    /// not model coprocessors itself; a runner supplies CP15 (and any other
    /// coprocessor) and resumes, or declines and vectors an Undefined
    /// instruction.  `read` is true for `MRC` (coprocessor -> ARM register)
    /// and false for `MCR` (ARM register -> coprocessor).
    Coprocessor {
        coproc: u8,
        opc1: u8,
        crn: u8,
        crm: u8,
        opc2: u8,
        rd: u8,
        read: bool,
    },
}

impl Trap {
    /// Stable lower-case name used by the JSON trace.
    pub const fn name(self) -> &'static str {
        match self {
            Trap::Undefined => "undefined",
            Trap::PrefetchAbort => "prefetch_abort",
            Trap::DataAbort => "data_abort",
            Trap::Breakpoint => "breakpoint",
            Trap::Unaligned => "unaligned",
            Trap::Syscall(_) => "syscall",
            Trap::Coprocessor { .. } => "coprocessor",
        }
    }
}
