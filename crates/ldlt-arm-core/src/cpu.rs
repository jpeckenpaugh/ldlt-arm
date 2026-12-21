/*!
 * A32 CPU state and step loop.
 *
 * The core is deliberately pure: no I/O, no allocation, no host clock, and
 * `#![forbid(unsafe_code)]`.  Guest-visible failures are returned as
 * [`Trap`] values; the core never panics on guest input.
 *
 * Implemented classes (B16 + B17a)
 * --------------------------------
 * - All 16 A32 conditions.
 * - Data processing: immediate, register, and register-shifted-register
 *   forms for all 16 opcodes, including `MOVW`/`MOVT`.
 * - Shifts: LSL/LSR/ASR/ROR/RRX, immediate and by register (`Rs[7:0]`).
 * - Multiplies: `MUL`, `MLA`, `MLS`, `UMULL`/`UMLAL`/`SMULL`/`SMLAL`, and the
 *   `SMUL<x><y>` halfword family.
 * - Bit manipulation: `CLZ`, `UXTB`/`UXTH`/`SXTB`/`SXTH`, `BFI`/`BFC`,
 *   `UBFX`/`SBFX`, `PKHBT`/`PKHTB`, `REV`/`REV16`/`REVSH`.
 * - Branches: `B`/`BL`/`BX`/`BLX` with PC+8 reads and PC+4 link values.
 * - Loads/stores: word/byte/halfword/signed, immediate and register, pre/post
 *   index and writeback, `LDRD`/`STRD`, literal-pool loads.
 * - Block transfers: `LDM`/`STM` IA/IB/DA/DB with writeback, `PUSH`/`POP`.
 * - `SVC` reports [`Trap::Syscall`] without committing architectural state so
 *   a host shim can service it and resume at `PC + 4`.
 *
 * Execution-model closure (B17b)
 * ------------------------------
 * - CPU modes and register banking (USR/SYS, FIQ, IRQ, SVC, ABT, UND, MON),
 *   including the FIQ `r8`–`r12` bank.
 * - `MRS`/`MSR` (immediate and register) for CPSR and SPSR, with the
 *   user-mode control-field restriction.
 * - Exception entry via [`Cpu::take_irq`], [`Cpu::take_fiq`],
 *   [`Cpu::take_exception`] and [`Cpu::deliver_trap`]; exception return via
 *   `SUBS PC, LR, #imm` and `LDM ... {.., pc}^`.
 * - Synchronisation primitives `SWP`/`SWPB` and the `LDREX`/`STREX` family
 *   (single-core: the monitor always passes), plus `CLREX`.
 * - DSP saturation (`QADD`/`QSUB`/`QDADD`/`QDSUB`, `SSAT`/`USAT` and the
 *   16-bit variants), dual multiply-accumulate (`SMLAD`/`SMLSD`/
 *   `SMLALD`/`SMLSLD`), `SEL`, `RBIT`, and the `PLD` hint.
 * - `BKPT` reports [`Trap::Breakpoint`]; CP15 is handled directly and other
 *   coprocessors report [`Trap::Coprocessor`].
 * - VFPv3 (CP10/CP11): S0-S31/D0-D31, FPSCR/FPEXC/ID registers, scalar and
 *   multiple loads/stores, data processing, compare, conversions, and
 *   CPACR/FPEXC gating for the kernel's lazy context-switch path.  NEON
 *   instructions trap as Undefined until a future NEON slice.
 *
 * Thumb and device integration remain later slices.
 */

use crate::bus::Bus;
use crate::mmu::{Access, Cp15};
use crate::trap::Trap;
use crate::vfp::Vfp;

/// The program counter register index.
pub const PC: usize = 15;
/// The link register index.
pub const LR: usize = 14;

/// Processor mode values (CPSR `M[4:0]`).
pub const USR_MODE: u8 = 0x10;
pub const FIQ_MODE: u8 = 0x11;
pub const IRQ_MODE: u8 = 0x12;
pub const SVC_MODE: u8 = 0x13;
pub const MON_MODE: u8 = 0x16;
pub const ABT_MODE: u8 = 0x17;
pub const UND_MODE: u8 = 0x1b;
pub const SYS_MODE: u8 = 0x1f;

/// A guest exception class.  The vector offset is relative to `Cpu::vbar`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exception {
    Reset,
    Undefined,
    Svc,
    PrefetchAbort,
    DataAbort,
    Irq,
    Fiq,
}

impl Exception {
    /// Offset within the exception vector table.
    pub const fn offset(self) -> u32 {
        match self {
            Exception::Reset => 0x00,
            Exception::Undefined => 0x04,
            Exception::Svc => 0x08,
            Exception::PrefetchAbort => 0x0c,
            Exception::DataAbort => 0x10,
            Exception::Irq => 0x18,
            Exception::Fiq => 0x1c,
        }
    }

    /// Value added to the faulting PC to form the mode's link register.
    pub const fn lr_offset(self) -> u32 {
        match self {
            Exception::Reset => 0,
            Exception::DataAbort => 8,
            _ => 4,
        }
    }

    /// Processor mode entered by the exception.
    pub const fn mode(self) -> u8 {
        match self {
            Exception::Reset | Exception::Svc => SVC_MODE,
            Exception::Undefined => UND_MODE,
            Exception::PrefetchAbort | Exception::DataAbort => ABT_MODE,
            Exception::Irq => IRQ_MODE,
            Exception::Fiq => FIQ_MODE,
        }
    }
}

/// Banked `r13`/`r14` and saved PSR for one processor mode.
#[derive(Debug, Clone, Copy, Default)]
struct Bank {
    sp: u32,
    lr: u32,
    spsr: u32,
}

/// A condition-code field value (bits 31:28).
pub type Cond = u8;

/// Which instruction the decoder recognised.  Used by the trace and tests; it
/// is a stable classification, not an ISA-wide mnemonic table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// A zero word or `MOV r0, r0`, treated as a no-op like the JS core.
    Nop,
    Movw,
    Movt,
    And,
    Eor,
    Sub,
    Rsb,
    Add,
    Adc,
    Sbc,
    Rsc,
    Tst,
    Teq,
    Cmp,
    Cmn,
    Orr,
    Mov,
    Bic,
    Mvn,
    Mul,
    Mla,
    Mls,
    Umull,
    Umlal,
    Smull,
    Smlal,
    Smulxy,
    Smlaxy,
    Clz,
    Uxtb,
    Uxth,
    Sxtb,
    Sxth,
    Bfi,
    Bfc,
    Ubfx,
    Sbfx,
    Pkhbt,
    Pkhtb,
    Rev,
    Rev16,
    Revsh,
    B,
    Bl,
    Bx,
    Blx,
    Ldr,
    Str,
    Ldrb,
    Strb,
    Ldrh,
    Strh,
    Ldrsb,
    Ldrsh,
    Ldrd,
    Strd,
    Ldm,
    Stm,
    Svc,
    Cps,
    Barrier,
    Ldrt,
    Strt,
    Ldrbt,
    Strbt,
    Uxtab,
    Uxtah,
    Sxtab,
    Sxtah,
    Mrs,
    Msr,
    Qadd,
    Qsub,
    Qdadd,
    Qdsub,
    Ssat,
    Usat,
    Ssat16,
    Usat16,
    Smlad,
    Smlsd,
    Smlald,
    Smlsld,
    Smmla,
    Smmls,
    Sel,
    Rbit,
    Pld,
    Bkpt,
    Swp,
    Swpb,
    Ldrex,
    Strex,
    Ldrexb,
    Strexb,
    Ldrexh,
    Strexh,
    Ldrexd,
    Strexd,
    Clrex,
    Mcr,
    Mrc,
    /// VFP data-processing instruction (CP10/CP11).
    Vfp,
    /// VFP load/store or 64-bit VFP/core register transfer.
    VfpLoadStore,
}

impl Op {
    pub const fn name(self) -> &'static str {
        match self {
            Op::Nop => "nop",
            Op::Movw => "movw",
            Op::Movt => "movt",
            Op::And => "and",
            Op::Eor => "eor",
            Op::Sub => "sub",
            Op::Rsb => "rsb",
            Op::Add => "add",
            Op::Adc => "adc",
            Op::Sbc => "sbc",
            Op::Rsc => "rsc",
            Op::Tst => "tst",
            Op::Teq => "teq",
            Op::Cmp => "cmp",
            Op::Cmn => "cmn",
            Op::Orr => "orr",
            Op::Mov => "mov",
            Op::Bic => "bic",
            Op::Mvn => "mvn",
            Op::Mul => "mul",
            Op::Mla => "mla",
            Op::Mls => "mls",
            Op::Umull => "umull",
            Op::Umlal => "umlal",
            Op::Smull => "smull",
            Op::Smlal => "smlal",
            Op::Smulxy => "smulxy",
            Op::Smlaxy => "smlaxy",
            Op::Clz => "clz",
            Op::Uxtb => "uxtb",
            Op::Uxth => "uxth",
            Op::Sxtb => "sxtb",
            Op::Sxth => "sxth",
            Op::Bfi => "bfi",
            Op::Bfc => "bfc",
            Op::Ubfx => "ubfx",
            Op::Sbfx => "sbfx",
            Op::Pkhbt => "pkhbt",
            Op::Pkhtb => "pkhtb",
            Op::Rev => "rev",
            Op::Rev16 => "rev16",
            Op::Revsh => "revsh",
            Op::B => "b",
            Op::Bl => "bl",
            Op::Bx => "bx",
            Op::Blx => "blx",
            Op::Ldr => "ldr",
            Op::Str => "str",
            Op::Ldrb => "ldrb",
            Op::Strb => "strb",
            Op::Ldrh => "ldrh",
            Op::Strh => "strh",
            Op::Ldrsb => "ldrsb",
            Op::Ldrsh => "ldrsh",
            Op::Ldrd => "ldrd",
            Op::Strd => "strd",
            Op::Ldm => "ldm",
            Op::Stm => "stm",
            Op::Svc => "svc",
            Op::Cps => "cps",
            Op::Barrier => "barrier",
            Op::Ldrt => "ldrt",
            Op::Strt => "strt",
            Op::Ldrbt => "ldrbt",
            Op::Strbt => "strbt",
            Op::Uxtab => "uxtab",
            Op::Uxtah => "uxtah",
            Op::Sxtab => "sxtab",
            Op::Sxtah => "sxtah",
            Op::Mrs => "mrs",
            Op::Msr => "msr",
            Op::Qadd => "qadd",
            Op::Qsub => "qsub",
            Op::Qdadd => "qdadd",
            Op::Qdsub => "qdsub",
            Op::Ssat => "ssat",
            Op::Usat => "usat",
            Op::Ssat16 => "ssat16",
            Op::Usat16 => "usat16",
            Op::Smlad => "smlad",
            Op::Smlsd => "smlsd",
            Op::Smlald => "smlald",
            Op::Smlsld => "smlsld",
            Op::Smmla => "smmla",
            Op::Smmls => "smmls",
            Op::Sel => "sel",
            Op::Rbit => "rbit",
            Op::Pld => "pld",
            Op::Bkpt => "bkpt",
            Op::Swp => "swp",
            Op::Swpb => "swpb",
            Op::Ldrex => "ldrex",
            Op::Strex => "strex",
            Op::Ldrexb => "ldrexb",
            Op::Strexb => "strexb",
            Op::Ldrexh => "ldrexh",
            Op::Strexh => "strexh",
            Op::Ldrexd => "ldrexd",
            Op::Strexd => "strexd",
            Op::Clrex => "clrex",
            Op::Mcr => "mcr",
            Op::Mrc => "mrc",
            Op::Vfp => "vfp",
            Op::VfpLoadStore => "vfp_load_store",
        }
    }
}

/// The architectural program status register fields this slice models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cpsr {
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
    /// Sticky saturation flag (bit 27).
    pub q: bool,
    /// The four GE flags (bits 19:16), used by `SEL`.
    pub ge: u8,
    pub i: bool,
    pub f: bool,
    pub t: bool,
    pub mode: u8,
}

impl Default for Cpsr {
    fn default() -> Self {
        Self {
            n: false,
            z: false,
            c: false,
            v: false,
            q: false,
            ge: 0,
            i: false,
            f: false,
            t: false,
            mode: SVC_MODE,
        }
    }
}

impl Cpsr {
    pub const fn to_u32(&self) -> u32 {
        let mut value = (self.mode & 0x1f) as u32;
        if self.n {
            value |= 1 << 31;
        }
        if self.z {
            value |= 1 << 30;
        }
        if self.c {
            value |= 1 << 29;
        }
        if self.v {
            value |= 1 << 28;
        }
        if self.q {
            value |= 1 << 27;
        }
        value |= ((self.ge & 0xf) as u32) << 16;
        if self.i {
            value |= 1 << 7;
        }
        if self.f {
            value |= 1 << 6;
        }
        if self.t {
            value |= 1 << 5;
        }
        value
    }

    pub const fn from_u32(value: u32) -> Self {
        Self {
            n: value & (1 << 31) != 0,
            z: value & (1 << 30) != 0,
            c: value & (1 << 29) != 0,
            v: value & (1 << 28) != 0,
            q: value & (1 << 27) != 0,
            ge: ((value >> 16) & 0xf) as u8,
            i: value & (1 << 7) != 0,
            f: value & (1 << 6) != 0,
            t: value & (1 << 5) != 0,
            mode: (value & 0x1f) as u8,
        }
    }
}

/// One retired instruction, returned by [`Cpu::step`] for tracing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepInfo {
    pub inst: u32,
    pub op: Op,
}

/// A32 CPU state.
#[derive(Debug, Clone)]
pub struct Cpu {
    /// r0–r15 for the *current* mode.  During execution `regs[15]` is the
    /// address of the current instruction; reads of r15 return
    /// `regs[15] + 8`, matching ARM.  Switching modes swaps the banked
    /// registers into this array.
    pub regs: [u32; 16],
    pub cpsr: Cpsr,
    /// Exception vector base address (CP15 VBAR).  High vectors are a later
    /// CP15 concern; the runner can write this directly for now.
    pub vbar: u32,
    /// CP15 system control coprocessor and MMU state.
    pub cp15: Cp15,
    /// VFPv3 register file and system registers.
    pub vfp: Vfp,
    /// Banked SP/LR/SPSR, indexed by [`Cpu::mode_index`].
    banks: [Bank; 7],
    /// FIQ banked r8–r12.
    fiq_regs: [u32; 5],
    /// Non-FIQ (shared) r8–r12, saved while FIQ is active.
    shared_regs: [u32; 5],
    next_pc: Option<u32>,
    carry_out: bool,
    overflow: bool,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    pub const fn new() -> Self {
        Self {
            regs: [0; 16],
            cpsr: Cpsr {
                n: false,
                z: false,
                c: false,
                v: false,
                q: false,
                ge: 0,
                i: false,
                f: false,
                t: false,
                mode: SVC_MODE,
            },
            vbar: 0,
            cp15: Cp15::new(),
            vfp: Vfp::new(),
            banks: [Bank {
                sp: 0,
                lr: 0,
                spsr: 0,
            }; 7],
            fiq_regs: [0; 5],
            shared_regs: [0; 5],
            next_pc: None,
            carry_out: false,
            overflow: false,
        }
    }

    /// Map a processor mode to its bank slot.  System mode shares the user
    /// bank; every other mode has its own.
    const fn mode_index(mode: u8) -> usize {
        match mode {
            FIQ_MODE => 1,
            IRQ_MODE => 2,
            SVC_MODE => 3,
            MON_MODE => 4,
            ABT_MODE => 5,
            UND_MODE => 6,
            _ => 0, // USR and SYS
        }
    }

    const fn is_good_mode(mode: u8) -> bool {
        matches!(
            mode,
            USR_MODE | FIQ_MODE | IRQ_MODE | SVC_MODE | MON_MODE | ABT_MODE | UND_MODE | SYS_MODE
        )
    }

    /// Current processor mode (CPSR `M[4:0]`).
    #[inline]
    pub fn mode(&self) -> u8 {
        self.cpsr.mode
    }

    /// The current mode's SPSR, or `None` in User/System mode.
    #[inline]
    pub fn spsr(&self) -> Option<u32> {
        self.read_spsr(self.cpsr.mode)
    }

    /// Read a specific mode's SPSR, or `None` for User/System mode.
    pub fn read_spsr(&self, mode: u8) -> Option<u32> {
        match mode {
            USR_MODE | SYS_MODE => None,
            m if Self::is_good_mode(m) => Some(self.banks[Self::mode_index(m)].spsr),
            _ => None,
        }
    }

    /// Write the current mode's SPSR if it has one.
    pub fn set_spsr(&mut self, value: u32) {
        if !matches!(self.cpsr.mode, USR_MODE | SYS_MODE) {
            let index = Self::mode_index(self.cpsr.mode);
            self.banks[index].spsr = value;
        }
    }

    /// Read a user-mode register for `LDM (user)`/`STM (user)`.  In a
    /// privileged mode this reaches the banked user SP/LR (and the shared
    /// r8–r12 when the current mode is FIQ).
    fn user_reg(&self, index: usize) -> u32 {
        match index {
            13 | 14 if !matches!(self.cpsr.mode, USR_MODE | SYS_MODE) => {
                if index == 13 {
                    self.banks[0].sp
                } else {
                    self.banks[0].lr
                }
            }
            8..=12 if self.cpsr.mode == FIQ_MODE => self.shared_regs[index - 8],
            _ => self.read_reg(index),
        }
    }

    /// Write a user-mode register for `LDM (user)`.
    fn set_user_reg(&mut self, index: usize, value: u32) {
        match index {
            13 | 14 if !matches!(self.cpsr.mode, USR_MODE | SYS_MODE) => {
                if index == 13 {
                    self.banks[0].sp = value;
                } else {
                    self.banks[0].lr = value;
                }
            }
            8..=12 if self.cpsr.mode == FIQ_MODE => self.shared_regs[index - 8] = value,
            _ => self.write_reg(index, value),
        }
    }

    /// Switch processor mode, saving and restoring the banked registers.
    ///
    /// `regs` always holds the current mode's registers, so this swaps SP/LR
    /// (and FIQ's r8–r12) in and out of the active array.
    pub fn change_mode(&mut self, mode: u8) {
        if !Self::is_good_mode(mode) {
            return;
        }
        let old = self.cpsr.mode;
        if old == mode {
            return;
        }
        let old_fiq = old == FIQ_MODE;
        let new_fiq = mode == FIQ_MODE;
        if old_fiq && !new_fiq {
            self.fiq_regs.copy_from_slice(&self.regs[8..13]);
            self.regs[8..13].copy_from_slice(&self.shared_regs);
        } else if !old_fiq && new_fiq {
            self.shared_regs.copy_from_slice(&self.regs[8..13]);
            self.regs[8..13].copy_from_slice(&self.fiq_regs);
        }
        let old_index = Self::mode_index(old);
        self.banks[old_index].sp = self.regs[13];
        self.banks[old_index].lr = self.regs[14];
        let new_index = Self::mode_index(mode);
        self.regs[13] = self.banks[new_index].sp;
        self.regs[14] = self.banks[new_index].lr;
        self.cpsr.mode = mode;
    }

    /// Take an IRQ: save state, enter IRQ mode, and branch to `vbar + 0x18`.
    pub fn take_irq(&mut self) {
        self.take_exception(Exception::Irq);
    }

    /// Take an FIQ: save state, enter FIQ mode, and branch to `vbar + 0x1c`.
    pub fn take_fiq(&mut self) {
        self.take_exception(Exception::Fiq);
    }

    /// Deliver one architectural exception.
    ///
    /// Saves the current CPSR into the target mode's SPSR, sets LR with the
    /// architecturally required offset, enters the target mode, and jumps to
    /// `vbar + offset`.  Never panics and never touches memory.
    pub fn take_exception(&mut self, kind: Exception) {
        let target = kind.mode();
        let lr = self.regs[PC].wrapping_add(kind.lr_offset());
        let index = Self::mode_index(target);
        self.banks[index].spsr = self.cpsr.to_u32();
        self.change_mode(target);
        self.regs[LR] = lr;
        self.cpsr.mode = target;
        self.cpsr.i = true;
        if kind == Exception::Fiq {
            self.cpsr.f = true;
        }
        // CP15's SCTLR.V selects low (0x0) or high (0xffff_0000) vectors.
        // An explicit non-zero `vbar` is a manual override used before CP15
        // has been programmed.
        let base = if self.vbar != 0 {
            self.vbar
        } else {
            self.cp15.vector_base()
        };
        self.set_pc(base.wrapping_add(kind.offset()));
    }

    /// Vector a trap returned by [`Cpu::step`] and return the exception class
    /// used.  A runner that services `Syscall` itself should not call this for
    /// that trap.
    pub fn deliver_trap(&mut self, trap: Trap) -> Exception {
        let kind = match trap {
            Trap::Undefined => Exception::Undefined,
            Trap::PrefetchAbort => Exception::PrefetchAbort,
            Trap::DataAbort => Exception::DataAbort,
            Trap::Unaligned => Exception::DataAbort,
            Trap::Breakpoint => Exception::PrefetchAbort,
            Trap::Syscall(_) => Exception::Svc,
            Trap::Coprocessor { .. } => Exception::Undefined,
        };
        self.take_exception(kind);
        kind
    }

    /// The current instruction address (the value of r15 while stepping).
    #[inline]
    pub fn pc(&self) -> u32 {
        self.regs[PC]
    }

    /// Set the PC directly (reset / loader / syscall-resume convenience).
    pub fn set_pc(&mut self, pc: u32) {
        self.regs[PC] = pc;
        self.next_pc = None;
    }

    /// Resume at `pc` after servicing a trapped instruction.
    pub fn resume_at(&mut self, pc: u32) {
        self.set_pc(pc);
    }

    /// Fetch, decode, and execute one instruction.
    ///
    /// On success the PC has been committed (branch target or `pc + 4`) and
    /// the fetched word plus decoded class are returned.  On a trap the PC is
    /// left at the faulting instruction and no architectural state is
    /// committed.
    pub fn step<B: Bus + ?Sized>(&mut self, bus: &mut B) -> Result<StepInfo, Trap> {
        let pc = self.regs[PC];
        let privileged = Cp15::is_privileged(u32::from(self.cpsr.mode));
        let fetch = self.translate_as(bus, pc, Access::Execute, privileged)?;
        let inst = bus.read_u32(fetch).map_err(|_| Trap::PrefetchAbort)?;
        self.next_pc = None;
        let op = self.execute(bus, inst, pc)?;
        self.regs[PC] = self.next_pc.take().unwrap_or_else(|| pc.wrapping_add(4));
        Ok(StepInfo { inst, op })
    }

    /// Translate a data/fetch address through CP15.  When translation is off
    /// this is the identity.  Faults become the matching abort trap.
    fn translate_as<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        vaddr: u32,
        access: Access,
        privileged: bool,
    ) -> Result<u32, Trap> {
        if !self.cp15.translation_enabled() {
            return Ok(vaddr);
        }
        self.cp15
            .translate(bus, vaddr, access, privileged)
            .map_err(|_| match access {
                Access::Execute => Trap::PrefetchAbort,
                _ => Trap::DataAbort,
            })
    }

    /// Translate a normal (current-mode privileged) data address.
    fn translate<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        vaddr: u32,
        access: Access,
    ) -> Result<u32, Trap> {
        let privileged = Cp15::is_privileged(u32::from(self.cpsr.mode));
        self.translate_as(bus, vaddr, access, privileged)
    }

    /// Register value as seen by an instruction (r15 reads as PC+8).
    #[inline]
    pub fn read_reg(&self, r: usize) -> u32 {
        if r == PC {
            self.regs[PC].wrapping_add(8)
        } else {
            self.regs[r]
        }
    }

    #[inline]
    fn write_reg(&mut self, r: usize, value: u32) {
        if r == PC {
            self.next_pc = Some(value);
        } else {
            self.regs[r] = value;
        }
    }

    fn execute<B: Bus + ?Sized>(&mut self, bus: &mut B, inst: u32, pc: u32) -> Result<Op, Trap> {
        // The JS core's `is_valid()` deliberately treats these two words as
        // no-ops before decoding.  Mirror that so the differential trace stays
        // comparable when a program runs through zeroed memory.
        if inst == 0 || inst == 0xe1a0_0000 {
            return Ok(Op::Nop);
        }

        let op = Self::decode(inst)?;
        let cond = (inst >> 28) as Cond;
        // `PLD`/`PLDW`, `CLREX`, `CPS`, and the barrier hints live in the
        // unconditional encoding space.
        if matches!(op, Op::Pld | Op::Clrex | Op::Cps | Op::Barrier)
            || Self::condition_passed(cond, self.cpsr)
        {
            self.exec(bus, op, inst, pc)?;
        }
        Ok(op)
    }

    /// Decode an instruction word into the implemented subset.
    fn decode(inst: u32) -> Result<Op, Trap> {
        let cond = (inst >> 28) as Cond;
        // 0b1111 is the unconditional/advanced-SIMD space.  PLD and CLREX are
        // the pieces we model; everything else here (for example BLX
        // immediate) is left for a later slice.
        if cond == 0xf {
            if inst & 0x0fff_ffff == 0x057f_f01f {
                return Ok(Op::Clrex);
            }
            // DSB/DMB/ISB: bits[31:8] fixed, bits[7:4] select the barrier
            // flavor, and bits[3:0] are the shareability option.  Linux uses
            // non-0xf options such as `dsb ishst` (0xf57ff04a), so compare
            // the fixed field and the flavor nibble rather than the option.
            if inst & 0xffff_ff00 == 0xf57f_f000 {
                let flavor = (inst >> 4) & 0xf;
                if (4..=6).contains(&flavor) {
                    return Ok(Op::Barrier);
                }
            }
            // PLD/PLDW immediate and register forms.  Bit22 selects PLDW.
            if inst & 0x0f30_f000 == 0x0510_f000 || inst & 0x0f30_f000 == 0x0710_f000 {
                return Ok(Op::Pld);
            }
            // CPS: bits[27:20]=0001_0000, bit16=0, bits[15:9]=0, bit5=0.
            if inst & 0x0ff1_fe20 == 0x0100_0000 {
                return Ok(Op::Cps);
            }
            return Self::decode_neon(inst);
        }

        // Status-register and DSP extras live in otherwise-unallocated or
        // invalid data-processing encodings, so test them before the generic
        // data-processing/multiply decode.
        if let Some(op) = Self::decode_status(inst) {
            return Ok(op);
        }

        // Coprocessor space: bits[27:24] == 1110.  Bit4 == 1 selects
        // MCR/MRC (including VFP system-register and scalar moves); bit4 == 0
        // with CP10/CP11 is VFP data processing.
        if inst & 0x0f00_0000 == 0x0e00_0000 {
            if inst & 0x10 != 0 {
                return Ok(if inst & 0x0010_0000 != 0 {
                    Op::Mrc
                } else {
                    Op::Mcr
                });
            }
            let coproc = (inst >> 8) & 0xf;
            if coproc == 10 || coproc == 11 {
                return Ok(Op::Vfp);
            }
            return Err(Trap::Undefined);
        }

        // VFP load/store, load/store multiple, and 64-bit VFP/core moves:
        // bits[27:25] == 110 with CP10/CP11.  Other coprocessors in this
        // space are not modeled.
        if inst & 0x0e00_0000 == 0x0c00_0000 {
            let coproc = (inst >> 8) & 0xf;
            if coproc == 10 || coproc == 11 {
                return Ok(Op::VfpLoadStore);
            }
            return Err(Trap::Undefined);
        }

        // SVC: bits[27:24] == 1111.
        if inst & 0x0f00_0000 == 0x0f00_0000 {
            return Ok(Op::Svc);
        }

        // B / BL: bits[27:25] == 101.
        if inst & 0x0e00_0000 == 0x0a00_0000 {
            return Ok(if inst & 0x0100_0000 != 0 {
                Op::Bl
            } else {
                Op::B
            });
        }

        // LDM / STM: bits[27:25] == 100.
        if inst & 0x0e00_0000 == 0x0800_0000 {
            return Ok(if inst & 0x0010_0000 != 0 {
                Op::Ldm
            } else {
                Op::Stm
            });
        }

        // Single data transfer, bits[27:26] == 01.
        if inst & 0x0c00_0000 == 0x0400_0000 {
            let byte = inst & 0x0040_0000 != 0;
            let load = inst & 0x0010_0000 != 0;
            // The unprivileged (T) forms are post-index (P=0) with W=1.
            let unprivileged = inst & 0x0100_0000 == 0 && inst & 0x0020_0000 != 0;
            if inst & 0x0200_0000 == 0 {
                // Immediate offset.
                return Ok(if unprivileged {
                    match (byte, load) {
                        (false, false) => Op::Strt,
                        (false, true) => Op::Ldrt,
                        (true, false) => Op::Strbt,
                        (true, true) => Op::Ldrbt,
                    }
                } else {
                    match (byte, load) {
                        (false, false) => Op::Str,
                        (false, true) => Op::Ldr,
                        (true, false) => Op::Strb,
                        (true, true) => Op::Ldrb,
                    }
                });
            }
            if inst & 0x10 == 0 {
                // Register offset.
                return Ok(if unprivileged {
                    match (byte, load) {
                        (false, false) => Op::Strt,
                        (false, true) => Op::Ldrt,
                        (true, false) => Op::Strbt,
                        (true, true) => Op::Ldrbt,
                    }
                } else {
                    match (byte, load) {
                        (false, false) => Op::Str,
                        (false, true) => Op::Ldr,
                        (true, false) => Op::Strb,
                        (true, true) => Op::Ldrb,
                    }
                });
            }
            // bit4 set: media instructions.
            return Self::decode_media(inst);
        }

        // Data-processing (immediate): bits[27:26] == 00, bit25 == 1.
        if inst & 0x0e00_0000 == 0x0200_0000 {
            let opcode = (inst >> 21) & 0xf;
            let set_flags = inst & (1 << 20) != 0;
            if opcode == 0b1000 && !set_flags {
                return Ok(Op::Movw);
            }
            if opcode == 0b1010 && !set_flags {
                return Ok(Op::Movt);
            }
            return Self::decode_dp(opcode, set_flags);
        }

        // bits[27:25] == 000.
        if inst & 0x0e00_0000 == 0 {
            // Halfword multiply family: bits[27:20] == 0001_0110 and
            // bits[7:4] = 1xy0 (x = bit6, y = bit5).  These sit in the
            // data-processing (register) block, not the bit4==1 block.
            if inst & 0x0ff0_0090 == 0x0160_0080 {
                return Ok(Op::Smulxy);
            }

            // Halfword multiply-accumulate family: bits[27:20] == 0001_0000
            // and bits[7:4] = 1xy0.  SMLABB/SMLABT/SMLATB/SMLATT.
            if inst & 0x0ff0_0090 == 0x0100_0080 {
                return Ok(Op::Smlaxy);
            }

            if inst & 0x10 == 0 {
                // Data-processing (register): bit4 == 0.
                let opcode = (inst >> 21) & 0xf;
                let set_flags = inst & (1 << 20) != 0;
                return Self::decode_dp(opcode, set_flags);
            }

            // bit4 == 1: miscellaneous, multiply, extra load/store, or
            // register-shifted-register data processing.

            // BX / BLX (register).
            if inst & 0x0fff_fff0 == 0x012f_ff10 {
                return Ok(Op::Bx);
            }
            if inst & 0x0fff_fff0 == 0x012f_ff30 {
                return Ok(Op::Blx);
            }
            // CLZ.
            if inst & 0x0fff_0ff0 == 0x016f_0f10 {
                return Ok(Op::Clz);
            }

            // Multiply and multiply-accumulate (bits[7:4] == 1001).
            match inst & 0x0fe0_00f0 {
                0x0000_0090 => return Ok(Op::Mul),
                0x0020_0090 => return Ok(Op::Mla),
                0x0060_0090 => return Ok(Op::Mls),
                0x0080_0090 => return Ok(Op::Umull),
                0x00a0_0090 => return Ok(Op::Umlal),
                0x00c0_0090 => return Ok(Op::Smull),
                0x00e0_0090 => return Ok(Op::Smlal),
                _ => {}
            }

            // Extra load/store: bits[7:4] in {1011, 1101, 1111}.
            match (inst >> 4) & 0xf {
                0xb => {
                    return Ok(if inst & 0x0010_0000 != 0 {
                        Op::Ldrh
                    } else {
                        Op::Strh
                    });
                }
                0xd => {
                    return Ok(if inst & 0x0010_0000 != 0 {
                        Op::Ldrsb
                    } else {
                        Op::Ldrd
                    });
                }
                0xf => {
                    return Ok(if inst & 0x0010_0000 != 0 {
                        Op::Ldrsh
                    } else {
                        Op::Strd
                    });
                }
                _ => {}
            }

            // Data-processing (register-shifted register): bit7 == 0.
            if inst & 0x80 == 0 {
                let opcode = (inst >> 21) & 0xf;
                let set_flags = inst & (1 << 20) != 0;
                return Self::decode_dp(opcode, set_flags);
            }
        }

        Err(Trap::Undefined)
    }

    /// Status-register, synchronisation, saturation, and hint encodings that
    /// live in otherwise-invalid data-processing words.  Returns `None` when
    /// the word is not one of these classes.
    fn decode_status(inst: u32) -> Option<Op> {
        // MRS: bits[27:24]=0001, bit23=0, bits[21:20]=00, bits[19:16]=1111,
        // bits[11:0]=0.  Bit22 selects SPSR over CPSR.
        if inst & 0x0fbf_0fff == 0x010f_0000 {
            return Some(Op::Mrs);
        }
        // MSR (register): bits[27:24]=0001, bit23=0, bits[21:20]=10,
        // bits[15:12]=1111, bits[11:4]=0.
        if inst & 0x0fb0_fff0 == 0x0120_f000 {
            return Some(Op::Msr);
        }
        // MSR (immediate): bits[27:24]=0011, bit23=0, bits[21:20]=10,
        // bits[15:12]=1111.
        if inst & 0x0fb0_f000 == 0x0320_f000 {
            return Some(Op::Msr);
        }
        // QADD/QSUB/QDADD/QDSUB: bits[27:24]=0001, bit23=0, bit20=0,
        // bits[11:8]=0, bits[7:4]=0101.
        if inst & 0x0f90_0ff0 == 0x0100_0050 {
            return Some(match (inst >> 21) & 3 {
                0 => Op::Qadd,
                1 => Op::Qsub,
                2 => Op::Qdadd,
                _ => Op::Qdsub,
            });
        }
        // SWP/SWPB: bits[27:24]=0001, bit23=0, bits[21:20]=00,
        // bits[11:8]=0000, bits[7:4]=1001.  Bit22 is the byte selector.
        if inst & 0x0fb0_0ff0 == 0x0100_0090 {
            return Some(if inst & 0x0040_0000 != 0 {
                Op::Swpb
            } else {
                Op::Swp
            });
        }
        // Exclusive load/store family.  The roomy patterns share the
        // bits[27:20] opcode and the bits[11:4] fixed field; test the
        // narrower (byte/half/double) forms first so a word load cannot be
        // mistaken for one of them.
        if inst & 0x0ff0_0fff == 0x01d0_0f9f {
            return Some(Op::Ldrexb);
        }
        if inst & 0x0ff0_0ff0 == 0x01c0_0f90 {
            return Some(Op::Strexb);
        }
        if inst & 0x0ff0_0fff == 0x01f0_0f9f {
            return Some(Op::Ldrexh);
        }
        if inst & 0x0ff0_0ff0 == 0x01e0_0f90 {
            return Some(Op::Strexh);
        }
        if inst & 0x0ff0_0fff == 0x01b0_0f9f {
            return Some(Op::Ldrexd);
        }
        if inst & 0x0ff0_0ff0 == 0x01a0_0f90 {
            return Some(Op::Strexd);
        }
        if inst & 0x0ff0_0fff == 0x0190_0f9f {
            return Some(Op::Ldrex);
        }
        if inst & 0x0ff0_0ff0 == 0x0180_0f90 {
            return Some(Op::Strex);
        }
        // BKPT: bits[27:20]=0001_0010, bits[7:4]=0111.
        if inst & 0x0ff0_00f0 == 0x0120_0070 {
            return Some(Op::Bkpt);
        }
        None
    }

    /// Advanced SIMD (NEON) occupies the unconditional instruction space and
    /// some CP10/CP11 slots.  It is intentionally a clean Undefined trap
    /// until a NEON engine is added; keeping this hook separate from the VFP
    /// decoder makes that extension localized.
    fn decode_neon(_inst: u32) -> Result<Op, Trap> {
        Err(Trap::Undefined)
    }

    fn decode_dp(opcode: u32, set_flags: bool) -> Result<Op, Trap> {
        Ok(match opcode {
            0b0000 => Op::And,
            0b0001 => Op::Eor,
            0b0010 => Op::Sub,
            0b0011 => Op::Rsb,
            0b0100 => Op::Add,
            0b0101 => Op::Adc,
            0b0110 => Op::Sbc,
            0b0111 => Op::Rsc,
            0b1000..=0b1011 if !set_flags => return Err(Trap::Undefined),
            0b1000 => Op::Tst,
            0b1001 => Op::Teq,
            0b1010 => Op::Cmp,
            0b1011 => Op::Cmn,
            0b1100 => Op::Orr,
            0b1101 => Op::Mov,
            0b1110 => Op::Bic,
            0b1111 => Op::Mvn,
            _ => return Err(Trap::Undefined),
        })
    }

    fn decode_media(inst: u32) -> Result<Op, Trap> {
        // Extend / extend-and-add family.  Bits[19:16]=1111 is the plain
        // extend; any other Rn is the accumulating form.
        let rn = (inst >> 16) & 0xf;
        match inst & 0x0ff0_03f0 {
            0x06e0_0070 => {
                return Ok(if rn == 0xf { Op::Uxtb } else { Op::Uxtab });
            }
            0x06f0_0070 => {
                return Ok(if rn == 0xf { Op::Uxth } else { Op::Uxtah });
            }
            0x06a0_0070 => {
                return Ok(if rn == 0xf { Op::Sxtb } else { Op::Sxtab });
            }
            0x06b0_0070 => {
                return Ok(if rn == 0xf { Op::Sxth } else { Op::Sxtah });
            }
            _ => {}
        }
        match inst & 0x0fe0_0070 {
            0x07c0_0010 => {
                return Ok(if inst & 0xf == 0xf { Op::Bfc } else { Op::Bfi });
            }
            0x07e0_0050 => return Ok(Op::Ubfx),
            0x07a0_0050 => return Ok(Op::Sbfx),
            _ => {}
        }
        match inst & 0x0ff0_0070 {
            0x0680_0010 => return Ok(Op::Pkhbt),
            0x0680_0050 => return Ok(Op::Pkhtb),
            _ => {}
        }
        // SSAT/USAT: bits[27:21] = 0110101/0110111, bit5=0, bit4=1.
        if inst & 0x0fe0_0030 == 0x06a0_0010 {
            return Ok(Op::Ssat);
        }
        if inst & 0x0fe0_0030 == 0x06e0_0010 {
            return Ok(Op::Usat);
        }
        // SSAT16/USAT16: the same class with bit5=1 and bits[11:8]=1111.
        // Bit20 is the top sat_imm bit, which must be zero here (RBIT shares
        // the rest of this encoding with sat_imm = 31).
        if inst & 0x0ff0_0f30 == 0x06a0_0f30 {
            return Ok(Op::Ssat16);
        }
        if inst & 0x0ff0_0f30 == 0x06e0_0f30 {
            return Ok(Op::Usat16);
        }
        // Signed most-significant-word multiply / multiply-accumulate /
        // multiply-subtract: bits[27:20] = 01110101, bits[7:4] selects
        // accumulate (1/3 with round bit 5) or subtract (D/F).
        if inst & 0x0ff0_00d0 == 0x0750_0010 {
            return Ok(Op::Smmla);
        }
        if inst & 0x0ff0_00d0 == 0x0750_00d0 {
            return Ok(Op::Smmls);
        }
        // Signed dual multiplies: bits[27:23] = 01110.
        if inst & 0x0ff0_00f0 == 0x0700_0010 {
            return Ok(Op::Smlad);
        }
        if inst & 0x0ff0_00f0 == 0x0700_0050 {
            return Ok(Op::Smlsd);
        }
        if inst & 0x0ff0_00f0 == 0x0740_0010 {
            return Ok(Op::Smlald);
        }
        if inst & 0x0ff0_00f0 == 0x0740_0050 {
            return Ok(Op::Smlsld);
        }
        // SEL: bits[27:23] = 01101, bits[11:4] = 1111_1011.
        if inst & 0x0ff0_0ff0 == 0x0680_0fb0 {
            return Ok(Op::Sel);
        }
        // RBIT: bits[27:20] = 0110_1111, bits[19:16] = 1111,
        // bits[11:4] = 1111_0011.
        if inst & 0x0fff_0ff0 == 0x06ff_0f30 {
            return Ok(Op::Rbit);
        }
        match inst & 0x0fff_0ff0 {
            0x06bf_0f30 => Ok(Op::Rev),
            0x06bf_0fb0 => Ok(Op::Rev16),
            0x06ff_0fb0 => Ok(Op::Revsh),
            _ => Err(Trap::Undefined),
        }
    }

    fn condition_passed(cond: Cond, cpsr: Cpsr) -> bool {
        let result = match cond >> 1 {
            0 => cpsr.z,
            1 => cpsr.c,
            2 => cpsr.n,
            3 => cpsr.v,
            4 => cpsr.c && !cpsr.z,
            5 => cpsr.n == cpsr.v,
            6 => cpsr.n == cpsr.v && !cpsr.z,
            7 => true,
            _ => false,
        };
        if cond & 1 != 0 {
            !result
        } else {
            result
        }
    }

    fn exec<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        op: Op,
        inst: u32,
        pc: u32,
    ) -> Result<(), Trap> {
        match op {
            Op::Nop => {}
            Op::Svc => return Err(Trap::Syscall(inst & 0x00ff_ffff)),
            Op::Cps => self.exec_cps(inst),
            Op::Barrier => {}
            Op::Movw => {
                let rd = ((inst >> 12) & 0xf) as usize;
                let imm16 = (((inst >> 16) & 0xf) << 12) | (inst & 0xfff);
                self.write_reg(rd, imm16);
            }
            Op::Movt => {
                let rd = ((inst >> 12) & 0xf) as usize;
                let imm16 = (((inst >> 16) & 0xf) << 12) | (inst & 0xfff);
                let old = self.read_reg(rd);
                self.regs[rd] = (old & 0xffff) | (imm16 << 16);
            }
            Op::And
            | Op::Eor
            | Op::Sub
            | Op::Rsb
            | Op::Add
            | Op::Adc
            | Op::Sbc
            | Op::Rsc
            | Op::Tst
            | Op::Teq
            | Op::Cmp
            | Op::Cmn
            | Op::Orr
            | Op::Mov
            | Op::Bic
            | Op::Mvn => self.exec_dp(inst, op)?,
            Op::Mul | Op::Mla | Op::Mls => self.exec_mul(inst, op),
            Op::Umull | Op::Umlal | Op::Smull | Op::Smlal => self.exec_mul_long(inst, op),
            Op::Smulxy => self.exec_smulxy(inst),
            Op::Smlaxy => self.exec_smlaxy(inst),
            Op::Clz => {
                let rd = ((inst >> 12) & 0xf) as usize;
                let rm = (inst & 0xf) as usize;
                let value = self.read_reg(rm);
                self.regs[rd] = value.leading_zeros();
            }
            Op::Mrs => self.exec_mrs(inst)?,
            Op::Msr => self.exec_msr(inst),
            Op::Qadd | Op::Qsub | Op::Qdadd | Op::Qdsub => self.exec_qadd(inst, op),
            Op::Ssat | Op::Usat => self.exec_sat(inst, op),
            Op::Ssat16 | Op::Usat16 => self.exec_sat16(inst, op),
            Op::Smlad | Op::Smlsd | Op::Smlald | Op::Smlsld => self.exec_smlad(inst, op),
            Op::Smmla | Op::Smmls => self.exec_smml(inst, op),
            Op::Sel => self.exec_sel(inst),
            Op::Rbit => {
                let rd = ((inst >> 12) & 0xf) as usize;
                let rm = (inst & 0xf) as usize;
                self.regs[rd] = self.read_reg(rm).reverse_bits();
            }
            Op::Pld => {}
            Op::Bkpt => return Err(Trap::Breakpoint),
            Op::Swp | Op::Swpb => self.exec_swp(bus, inst, op)?,
            Op::Ldrex
            | Op::Strex
            | Op::Ldrexb
            | Op::Strexb
            | Op::Ldrexh
            | Op::Strexh
            | Op::Ldrexd
            | Op::Strexd => self.exec_exclusive(bus, inst, op)?,
            Op::Clrex => {}
            Op::Mcr | Op::Mrc => self.exec_coprocessor(inst, op)?,
            Op::Vfp => self.exec_vfp_data(inst)?,
            Op::VfpLoadStore => self.exec_vfp_load_store(bus, inst)?,
            Op::Uxtb | Op::Uxth | Op::Sxtb | Op::Sxth => self.exec_extend(inst, op),
            Op::Uxtab | Op::Uxtah | Op::Sxtab | Op::Sxtah => self.exec_extend_add(inst, op),
            Op::Bfi | Op::Bfc | Op::Ubfx | Op::Sbfx => self.exec_bitfield(inst, op)?,
            Op::Pkhbt | Op::Pkhtb => self.exec_pack(inst, op),
            Op::Rev | Op::Rev16 | Op::Revsh => {
                let rd = ((inst >> 12) & 0xf) as usize;
                let rm = (inst & 0xf) as usize;
                let value = self.read_reg(rm);
                self.regs[rd] = match op {
                    Op::Rev => value.swap_bytes(),
                    Op::Rev16 => value.swap_bytes().rotate_right(16),
                    _ => (value as u16).swap_bytes() as i16 as i32 as u32,
                };
            }
            Op::B | Op::Bl => {
                let imm26 = (inst & 0x00ff_ffff) << 2;
                let imm32 = if imm26 & 0x0200_0000 != 0 {
                    imm26 | 0xfc00_0000
                } else {
                    imm26
                };
                if op == Op::Bl {
                    self.write_reg(LR, pc.wrapping_add(4));
                }
                self.next_pc = Some(pc.wrapping_add(8).wrapping_add(imm32));
            }
            Op::Bx | Op::Blx => {
                let rm = (inst & 0xf) as usize;
                let target = self.read_reg(rm);
                if op == Op::Blx {
                    self.write_reg(LR, pc.wrapping_add(4));
                }
                // Only ARM state is modeled; BX to a Thumb address would need
                // a mode switch, so clear the interworking bit.
                self.next_pc = Some(target & !1);
            }
            Op::Ldr
            | Op::Str
            | Op::Ldrb
            | Op::Strb
            | Op::Ldrt
            | Op::Strt
            | Op::Ldrbt
            | Op::Strbt => self.exec_single(bus, inst, op)?,
            Op::Ldrh | Op::Strh | Op::Ldrsb | Op::Ldrsh | Op::Ldrd | Op::Strd => {
                self.exec_extra(bus, inst, op)?
            }
            Op::Ldm | Op::Stm => self.exec_block(bus, inst, op)?,
        }
        Ok(())
    }

    // --- coprocessor and VFP --------------------------------------------------

    /// CP15 access, VFP system registers / scalar moves, and the fallback
    /// coprocessor trap for everything else.
    fn exec_coprocessor(&mut self, inst: u32, op: Op) -> Result<(), Trap> {
        let coproc = ((inst >> 8) & 0xf) as u8;
        let opc1 = ((inst >> 21) & 0x7) as u8;
        let crn = ((inst >> 16) & 0xf) as u8;
        let crm = (inst & 0xf) as u8;
        let opc2 = ((inst >> 5) & 0x7) as u8;
        let rd = ((inst >> 12) & 0xf) as u8;
        let read = op == Op::Mrc;

        if coproc == 15 {
            if read {
                match self.cp15.read(crn, opc1, crm, opc2) {
                    Some(value) => {
                        if rd == 15 {
                            self.cpsr.n = value >> 31 != 0;
                            self.cpsr.z = value >> 30 & 1 != 0;
                            self.cpsr.c = value >> 29 & 1 != 0;
                            self.cpsr.v = value >> 28 & 1 != 0;
                        } else {
                            self.write_reg(rd as usize, value);
                        }
                    }
                    None => return Err(Trap::Undefined),
                }
            } else {
                let value = self.read_reg(rd as usize);
                if !self.cp15.write(crn, opc1, crm, opc2, value) {
                    return Err(Trap::Undefined);
                }
            }
            return Ok(());
        }

        if coproc == 10 || coproc == 11 {
            let privileged = Cp15::is_privileged(u32::from(self.cpsr.mode));
            if !self.cp15.coprocessor_access(coproc, privileged) {
                return Err(Trap::Undefined);
            }

            // VMRS/VMSR: MRC/MCR p10, opc1=7, Rt, CRn, c0, 0.
            // FPEXC and the ID registers are privileged-only and remain
            // accessible while FPEXC.EN is clear (Linux reads them during
            // vfp_init).  FPSCR/FPINST transfers are gated by FPEXC.EN so a
            // lazy user VFP instruction traps through the handler.
            if coproc == 10 && opc1 == 7 && crm == 0 && opc2 == 0 && inst & 0x10 != 0 {
                let privileged = Cp15::is_privileged(u32::from(self.cpsr.mode));
                if matches!(crn, 0 | 6 | 7 | 8 | 9 | 10) && !privileged {
                    return Err(Trap::Undefined);
                }
                if matches!(crn, 1 | 9 | 10) && !self.vfp.enabled() {
                    return Err(Trap::Undefined);
                }
                if read {
                    match self.vfp.read_sysreg(crn) {
                        Some(value) => {
                            if rd == 15 {
                                self.cpsr.n = value >> 31 != 0;
                                self.cpsr.z = value >> 30 & 1 != 0;
                                self.cpsr.c = value >> 29 & 1 != 0;
                                self.cpsr.v = value >> 28 & 1 != 0;
                            } else {
                                self.write_reg(rd as usize, value);
                            }
                        }
                        None => return Err(Trap::Undefined),
                    }
                } else {
                    let value = if rd == 15 {
                        self.cpsr.to_u32()
                    } else {
                        self.read_reg(rd as usize)
                    };
                    if !self.vfp.write_sysreg(crn, value) {
                        return Err(Trap::Undefined);
                    }
                }
                return Ok(());
            }

            // VMOV single/Rt: MRC/MCR p10, opc1=0, CRn=S>>1, bit7=S&1.
            if coproc == 10 && opc1 == 0 && crm == 0 && (opc2 & 3) == 0 && inst & 0x10 != 0 {
                if !self.vfp.enabled() {
                    return Err(Trap::Undefined);
                }
                let s = (u32::from(crn) << 1) | ((inst >> 7) & 1);
                if read {
                    let value = self.vfp.s(s);
                    self.write_reg(rd as usize, value);
                } else {
                    let value = self.read_reg(rd as usize);
                    self.vfp.set_s(s, value);
                }
                return Ok(());
            }

            // Any other CP10/CP11 transfer is either an unimplemented VFP
            // system register or NEON scalar/scalar-element activity.
            return Err(Trap::Undefined);
        }

        Err(Trap::Coprocessor {
            coproc,
            opc1,
            crn,
            crm,
            opc2,
            rd,
            read,
        })
    }

    fn vfp_gate(&self, coproc: u8, require_fpexc: bool) -> Result<(), Trap> {
        let privileged = Cp15::is_privileged(u32::from(self.cpsr.mode));
        if !self.cp15.coprocessor_access(coproc, privileged) {
            return Err(Trap::Undefined);
        }
        if require_fpexc && !self.vfp.enabled() {
            return Err(Trap::Undefined);
        }
        Ok(())
    }

    fn exec_vfp_data(&mut self, inst: u32) -> Result<(), Trap> {
        let coproc = ((inst >> 8) & 0xf) as u8;
        if coproc != 10 && coproc != 11 {
            return Err(Trap::Undefined);
        }
        self.vfp_gate(coproc, true)?;
        self.vfp.execute_data(inst)
    }

    fn vfp_load_u32<B: Bus + ?Sized>(&mut self, bus: &mut B, address: u32) -> Result<u32, Trap> {
        let paddr = self.translate(bus, address, Access::Read)?;
        bus.read_u32(paddr).map_err(|_| Trap::DataAbort)
    }

    fn vfp_store_u32<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        address: u32,
        value: u32,
    ) -> Result<(), Trap> {
        let paddr = self.translate(bus, address, Access::Write)?;
        bus.write_u32(paddr, value).map_err(|_| Trap::DataAbort)
    }

    fn exec_vfp_load_store<B: Bus + ?Sized>(&mut self, bus: &mut B, inst: u32) -> Result<(), Trap> {
        let coproc = ((inst >> 8) & 0xf) as u8;
        if coproc != 10 && coproc != 11 {
            return Err(Trap::Undefined);
        }
        self.vfp_gate(coproc, true)?;
        let double = coproc == 11;
        let p = (inst >> 24) & 1 != 0;
        let u = (inst >> 23) & 1 != 0;
        let wb = (inst >> 21) & 1 != 0;
        let load = (inst >> 20) & 1 != 0;
        let dbit = (inst >> 22) & 1;
        let rn = ((inst >> 16) & 0xf) as usize;
        let vd = (inst >> 12) & 0xf;
        let base_reg = if double {
            (dbit << 4) | vd
        } else {
            (vd << 1) | dbit
        };

        if p && !wb {
            // VLDR / VSTR with immediate offset.
            let base = self.read_reg(rn);
            let offset = (inst & 0xff) << 2;
            let address = if u {
                base.wrapping_add(offset)
            } else {
                base.wrapping_sub(offset)
            };
            if load {
                if double {
                    let low = self.vfp_load_u32(bus, address)?;
                    let high = self.vfp_load_u32(bus, address.wrapping_add(4))?;
                    self.vfp
                        .set_d(base_reg, (u64::from(high) << 32) | u64::from(low));
                } else {
                    let value = self.vfp_load_u32(bus, address)?;
                    self.vfp.set_s(base_reg, value);
                }
            } else if double {
                let value = self.vfp.d(base_reg);
                self.vfp_store_u32(bus, address, value as u32)?;
                self.vfp_store_u32(bus, address.wrapping_add(4), (value >> 32) as u32)?;
            } else {
                let value = self.vfp.s(base_reg);
                self.vfp_store_u32(bus, address, value)?;
            }
            return Ok(());
        }

        if !p && u {
            // VLDMIA / VSTMIA (and VPOP when Rn == SP and W == 1).
            return self.vfp_multiple(bus, inst, rn, double, base_reg, load, wb, false);
        }
        if p && !u && wb {
            // VLDMDB / VSTMDB (and VPUSH when Rn == SP).
            return self.vfp_multiple(bus, inst, rn, double, base_reg, load, wb, true);
        }
        if !p && !u && !wb {
            // 64-bit VMOV between two core registers and one D register or
            // a consecutive pair of S registers.  The fixed bit22 must be 1.
            if dbit == 0 || inst & 0xc0 != 0 || inst & 0x10 == 0 {
                return Err(Trap::Undefined);
            }
            let rt = ((inst >> 12) & 0xf) as usize;
            let rt2 = ((inst >> 16) & 0xf) as usize;
            if double {
                let dreg = (((inst >> 5) & 1) << 4) | (inst & 0xf);
                if load {
                    let value = self.vfp.d(dreg);
                    self.write_reg(rt, value as u32);
                    self.write_reg(rt2, (value >> 32) as u32);
                } else {
                    let low = self.read_reg(rt);
                    let high = self.read_reg(rt2);
                    self.vfp
                        .set_d(dreg, (u64::from(high) << 32) | u64::from(low));
                }
            } else {
                let sreg = ((inst & 0xf) << 1) | ((inst >> 5) & 1);
                if sreg >= 31 {
                    return Err(Trap::Undefined);
                }
                if load {
                    let low = self.vfp.s(sreg);
                    let high = self.vfp.s(sreg + 1);
                    self.write_reg(rt, low);
                    self.write_reg(rt2, high);
                } else {
                    let low = self.read_reg(rt);
                    let high = self.read_reg(rt2);
                    self.vfp.set_s(sreg, low);
                    self.vfp.set_s(sreg + 1, high);
                }
            }
            return Ok(());
        }
        Err(Trap::Undefined)
    }

    #[allow(clippy::too_many_arguments)]
    fn vfp_multiple<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        inst: u32,
        rn: usize,
        double: bool,
        start_reg: u32,
        load: bool,
        writeback: bool,
        decrement_before: bool,
    ) -> Result<(), Trap> {
        let imm8 = inst & 0xff;
        if imm8 == 0 {
            return Err(Trap::Undefined);
        }
        let count = if double {
            if imm8 & 1 != 0 {
                return Err(Trap::Undefined);
            }
            imm8 / 2
        } else {
            imm8
        };
        if start_reg + count > 32 {
            return Err(Trap::Undefined);
        }
        let base = self.read_reg(rn);
        let bytes = imm8.wrapping_mul(4);
        let (mut address, new_base) = if decrement_before {
            let start = base.wrapping_sub(bytes);
            (start, start)
        } else {
            (base, base.wrapping_add(bytes))
        };
        let step = if double { 8 } else { 4 };
        if load {
            // Complete all accesses before committing registers so a data
            // abort leaves the VFP file and base register untouched.
            let mut loaded = [0u64; 32];
            for i in 0..count {
                if double {
                    let low = self.vfp_load_u32(bus, address)?;
                    let high = self.vfp_load_u32(bus, address.wrapping_add(4))?;
                    loaded[i as usize] = (u64::from(high) << 32) | u64::from(low);
                } else {
                    loaded[i as usize] = u64::from(self.vfp_load_u32(bus, address)?);
                }
                address = address.wrapping_add(step);
            }
            for i in 0..count {
                if double {
                    self.vfp.set_d(start_reg + i, loaded[i as usize]);
                } else {
                    self.vfp.set_s(start_reg + i, loaded[i as usize] as u32);
                }
            }
        } else {
            for i in 0..count {
                if double {
                    let value = self.vfp.d(start_reg + i);
                    self.vfp_store_u32(bus, address, value as u32)?;
                    self.vfp_store_u32(bus, address.wrapping_add(4), (value >> 32) as u32)?;
                } else {
                    let value = self.vfp.s(start_reg + i);
                    self.vfp_store_u32(bus, address, value)?;
                }
                address = address.wrapping_add(step);
            }
        }
        if writeback {
            self.write_reg(rn, new_base);
        }
        Ok(())
    }

    // --- data processing ------------------------------------------------------

    fn exec_dp(&mut self, inst: u32, op: Op) -> Result<(), Trap> {
        let imm_form = inst & 0x0200_0000 != 0;
        let opcode = (inst >> 21) & 0xf;
        let set_flags =
            inst & (1 << 20) != 0 || matches!(op, Op::Tst | Op::Teq | Op::Cmp | Op::Cmn);
        let rn = ((inst >> 16) & 0xf) as usize;
        let rd = ((inst >> 12) & 0xf) as usize;

        let carry_in = u32::from(self.cpsr.c);
        let operand2 = if imm_form {
            self.expand_imm_c(inst & 0xfff, self.cpsr.c)
        } else if inst & 0x10 != 0 {
            // Register-shifted register: Rs[7:0] is the shift amount.
            let rs = ((inst >> 8) & 0xf) as usize;
            let rm = (inst & 0xf) as usize;
            let kind = Self::decode_reg_shift((inst >> 5) & 3);
            let amount = self.read_reg(rs) & 0xff;
            let value = self.read_reg(rm);
            self.shift_c(value, kind, amount, carry_in)
        } else {
            let rm = (inst & 0xf) as usize;
            let imm5 = (inst >> 7) & 0x1f;
            let kind = Self::decode_imm_shift_kind((inst >> 5) & 3, imm5);
            let amount = Self::imm_shift_amount((inst >> 5) & 3, imm5);
            let value = self.read_reg(rm);
            self.shift_c(value, kind, amount, carry_in)
        };

        let lhs = self.read_reg(rn);
        let (result, write) = match opcode {
            0b0000 => (lhs & operand2, true),
            0b0001 => (lhs ^ operand2, true),
            0b0010 => (self.add_with_carry(lhs, !operand2, 1), true),
            0b0011 => (self.add_with_carry(!lhs, operand2, 1), true),
            0b0100 => (self.add_with_carry(lhs, operand2, 0), true),
            0b0101 => (self.add_with_carry(lhs, operand2, carry_in), true),
            0b0110 => (self.add_with_carry(lhs, !operand2, carry_in), true),
            0b0111 => (self.add_with_carry(!lhs, operand2, carry_in), true),
            0b1000 => (lhs & operand2, false),
            0b1001 => (lhs ^ operand2, false),
            0b1010 => (self.add_with_carry(lhs, !operand2, 1), false),
            0b1011 => (self.add_with_carry(lhs, operand2, 0), false),
            0b1100 => (lhs | operand2, true),
            0b1101 => (operand2, true),
            0b1110 => (lhs & !operand2, true),
            0b1111 => (!operand2, true),
            _ => unreachable!(),
        };

        if write {
            if rd == PC && set_flags && !matches!(self.cpsr.mode, USR_MODE | SYS_MODE) {
                // Exception return: `SUBS PC, LR, #imm`, `MOVS PC, LR`, etc.
                // The target address is already in `result`; load the CPSR
                // from the current mode's SPSR and switch modes.
                let spsr = self.banks[Self::mode_index(self.cpsr.mode)].spsr;
                self.next_pc = Some(result & !1);
                self.restore_cpsr(spsr);
                return Ok(());
            }
            self.write_reg(rd, result);
        }
        if set_flags && !(write && rd == PC) {
            self.set_apsr(result, matches!(opcode, 0b0010..=0b0111 | 0b1010 | 0b1011));
        }
        Ok(())
    }

    /// Load the CPSR (and banked registers) from an SPSR value.
    fn restore_cpsr(&mut self, value: u32) {
        let mut new = Cpsr::from_u32(value);
        if !Self::is_good_mode(new.mode) {
            new.mode = self.cpsr.mode;
        }
        self.change_mode(new.mode);
        self.cpsr = new;
    }

    fn exec_mul(&mut self, inst: u32, op: Op) {
        let set_flags = inst & (1 << 20) != 0;
        let rd = ((inst >> 16) & 0xf) as usize;
        let rn = ((inst >> 12) & 0xf) as usize;
        let rs = ((inst >> 8) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let lhs = self.read_reg(rm);
        let rhs = self.read_reg(rs);
        let result = match op {
            Op::Mul => lhs.wrapping_mul(rhs),
            Op::Mla => lhs.wrapping_mul(rhs).wrapping_add(self.read_reg(rn)),
            _ => self.read_reg(rn).wrapping_sub(lhs.wrapping_mul(rhs)),
        };
        self.regs[rd] = result;
        if set_flags {
            self.cpsr.n = result >> 31 != 0;
            self.cpsr.z = result == 0;
        }
    }

    fn exec_mul_long(&mut self, inst: u32, op: Op) {
        let set_flags = inst & (1 << 20) != 0;
        let rd_hi = ((inst >> 16) & 0xf) as usize;
        let rd_lo = ((inst >> 12) & 0xf) as usize;
        let rs = ((inst >> 8) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let a = self.read_reg(rm);
        let b = self.read_reg(rs);
        let (result, accumulate) = match op {
            Op::Umull => ((u64::from(a) * u64::from(b)), false),
            Op::Umlal => ((u64::from(a) * u64::from(b)), true),
            Op::Smull => (((i64::from(a as i32) * i64::from(b as i32)) as u64), false),
            _ => (((i64::from(a as i32) * i64::from(b as i32)) as u64), true),
        };
        let result = if accumulate {
            let old = (u64::from(self.regs[rd_hi]) << 32) | u64::from(self.regs[rd_lo]);
            result.wrapping_add(old)
        } else {
            result
        };
        self.regs[rd_hi] = (result >> 32) as u32;
        self.regs[rd_lo] = result as u32;
        if set_flags {
            self.cpsr.n = (result >> 63) != 0;
            self.cpsr.z = result == 0;
        }
    }

    fn exec_smulxy(&mut self, inst: u32) {
        let rd = ((inst >> 16) & 0xf) as usize;
        let rs = ((inst >> 8) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let x = (inst >> 6) & 1 != 0;
        let y = (inst >> 5) & 1 != 0;
        let m = self.read_reg(rm);
        let s = self.read_reg(rs);
        let half = |v: u32, top: bool| -> i32 {
            if top {
                (v >> 16) as u16 as i16 as i32
            } else {
                v as u16 as i16 as i32
            }
        };
        let result = half(m, x).wrapping_mul(half(s, y)) as u32;
        self.regs[rd] = result;
    }

    fn exec_smlaxy(&mut self, inst: u32) {
        let rd = ((inst >> 16) & 0xf) as usize;
        let rm = ((inst >> 12) & 0xf) as usize;
        let rs = ((inst >> 8) & 0xf) as usize;
        let rn = (inst & 0xf) as usize;
        let x = (inst >> 6) & 1 != 0;
        let y = (inst >> 5) & 1 != 0;
        let n = self.read_reg(rn);
        let s = self.read_reg(rs);
        let half = |v: u32, top: bool| -> i32 {
            if top {
                (v >> 16) as u16 as i16 as i32
            } else {
                v as u16 as i16 as i32
            }
        };
        let product = half(n, x).wrapping_mul(half(s, y));
        self.regs[rd] = product.wrapping_add(self.read_reg(rm) as i32) as u32;
    }

    fn exec_extend(&mut self, inst: u32, op: Op) {
        let rd = ((inst >> 12) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let rotate = ((inst >> 10) & 3) * 8;
        let rotated = self.read_reg(rm).rotate_right(rotate);
        self.regs[rd] = match op {
            Op::Uxtb => rotated & 0xff,
            Op::Uxth => rotated & 0xffff,
            Op::Sxtb => rotated as u8 as i8 as i32 as u32,
            _ => rotated as u16 as i16 as i32 as u32,
        };
    }

    /// `UXTAB`/`UXTAH`/`SXTAB`/`SXTAH`: extend (with rotate), then add Rn.
    fn exec_extend_add(&mut self, inst: u32, op: Op) {
        let rn = ((inst >> 16) & 0xf) as usize;
        let rd = ((inst >> 12) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let rotate = ((inst >> 10) & 3) * 8;
        let rotated = self.read_reg(rm).rotate_right(rotate);
        let extended = match op {
            Op::Uxtab => rotated & 0xff,
            Op::Uxtah => rotated & 0xffff,
            Op::Sxtab => rotated as u8 as i8 as i32 as u32,
            _ => rotated as u16 as i16 as i32 as u32,
        };
        self.regs[rd] = self.read_reg(rn).wrapping_add(extended);
    }

    /// `CPS` (change processor state): enable/disable A/I/F and optionally
    /// switch mode.  The A bit is not modelled.
    fn exec_cps(&mut self, inst: u32) {
        let imod = (inst >> 18) & 3;
        let change_mode = inst & (1 << 17) != 0;
        let mode = (inst & 0x1f) as u8;
        if change_mode && Self::is_good_mode(mode) && mode != self.cpsr.mode {
            self.change_mode(mode);
        }
        let i = inst & (1 << 7) != 0;
        let f = inst & (1 << 6) != 0;
        match imod {
            0b10 => {
                if i {
                    self.cpsr.i = false;
                }
                if f {
                    self.cpsr.f = false;
                }
            }
            0b11 => {
                if i {
                    self.cpsr.i = true;
                }
                if f {
                    self.cpsr.f = true;
                }
            }
            _ => {}
        }
    }

    fn exec_bitfield(&mut self, inst: u32, op: Op) -> Result<(), Trap> {
        let rd = ((inst >> 12) & 0xf) as usize;
        let rn = (inst & 0xf) as usize;
        let lsb = (inst >> 7) & 0x1f;
        match op {
            Op::Bfi | Op::Bfc => {
                let msb = (inst >> 16) & 0x1f;
                if msb < lsb {
                    return Err(Trap::Undefined);
                }
                let width = msb - lsb + 1;
                let mask = Self::mask(width, lsb);
                let old = self.read_reg(rd);
                let inserted = if op == Op::Bfc {
                    0
                } else {
                    self.read_reg(rn) << lsb
                };
                self.regs[rd] = (old & !mask) | (inserted & mask);
            }
            Op::Ubfx | Op::Sbfx => {
                let width = ((inst >> 16) & 0x1f) + 1;
                if lsb + width > 32 {
                    return Err(Trap::Undefined);
                }
                let mask = Self::mask(width, 0);
                let value = (self.read_reg(rn) >> lsb) & mask;
                self.regs[rd] = if op == Op::Sbfx && width < 32 && value & (1 << (width - 1)) != 0 {
                    value | !mask
                } else {
                    value
                };
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn exec_pack(&mut self, inst: u32, op: Op) {
        let rn = ((inst >> 16) & 0xf) as usize;
        let rd = ((inst >> 12) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let shift = (inst >> 7) & 0x1f;
        let n = self.read_reg(rn);
        let m = self.read_reg(rm);
        self.regs[rd] = if op == Op::Pkhbt {
            (n & 0xffff) | ((m << shift) & 0xffff_0000)
        } else {
            let amount = if shift == 0 { 32 } else { shift };
            let shifted = if amount == 32 {
                (m as i32 >> 31) as u32
            } else {
                (m as i32 >> amount) as u32
            };
            (n & 0xffff_0000) | (shifted & 0xffff)
        };
    }

    // --- status, DSP, synchronisation ----------------------------------------

    fn exec_mrs(&mut self, inst: u32) -> Result<(), Trap> {
        let rd = ((inst >> 12) & 0xf) as usize;
        let value = if inst & (1 << 22) != 0 {
            match self.spsr() {
                Some(value) => value,
                // Reading SPSR in User/System mode is unpredictable.
                None => return Err(Trap::Undefined),
            }
        } else {
            self.cpsr.to_u32()
        };
        self.write_reg(rd, value);
        Ok(())
    }

    fn exec_msr(&mut self, inst: u32) {
        let use_spsr = inst & (1 << 22) != 0;
        let mask = (inst >> 16) & 0xf;
        let value = if inst & 0x0200_0000 != 0 {
            let imm8 = inst & 0xff;
            imm8.rotate_right(((inst >> 8) & 0xf) * 2)
        } else {
            let rm = (inst & 0xf) as usize;
            self.read_reg(rm)
        };
        if use_spsr {
            self.write_spsr_fields(mask, value);
        } else {
            self.write_cpsr_fields(mask, value);
        }
    }

    /// Apply an `MSR` field mask to the CPSR.  The control field (I/F/T/mode)
    /// is ignored in User mode; System mode is privileged.
    fn write_cpsr_fields(&mut self, mask: u32, value: u32) {
        let new = Cpsr::from_u32(value);
        let privileged = self.cpsr.mode != USR_MODE;
        if mask & 1 != 0 && privileged {
            if Self::is_good_mode(new.mode) && new.mode != self.cpsr.mode {
                self.change_mode(new.mode);
            }
            self.cpsr.i = new.i;
            self.cpsr.f = new.f;
            self.cpsr.t = new.t;
        }
        // mask & 2 would carry the E/A bits, which are not modelled yet.
        if mask & 4 != 0 {
            self.cpsr.ge = new.ge;
        }
        if mask & 8 != 0 {
            self.cpsr.n = new.n;
            self.cpsr.z = new.z;
            self.cpsr.c = new.c;
            self.cpsr.v = new.v;
            self.cpsr.q = new.q;
        }
    }

    fn write_spsr_fields(&mut self, mask: u32, value: u32) {
        if matches!(self.cpsr.mode, USR_MODE | SYS_MODE) {
            return;
        }
        let index = Self::mode_index(self.cpsr.mode);
        let old = self.banks[index].spsr;
        let new = Cpsr::from_u32(value);
        let mut merged = Cpsr::from_u32(old);
        if mask & 1 != 0 && Self::is_good_mode(new.mode) {
            merged.mode = new.mode;
            merged.i = new.i;
            merged.f = new.f;
            merged.t = new.t;
        }
        if mask & 4 != 0 {
            merged.ge = new.ge;
        }
        if mask & 8 != 0 {
            merged.n = new.n;
            merged.z = new.z;
            merged.c = new.c;
            merged.v = new.v;
            merged.q = new.q;
        }
        self.banks[index].spsr = merged.to_u32();
    }

    fn sat_signed(value: i64, bits: u32) -> (u32, bool) {
        let (min, max) = if bits >= 32 {
            (i64::from(i32::MIN), i64::from(i32::MAX))
        } else {
            (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1)
        };
        if value < min {
            (min as i32 as u32, true)
        } else if value > max {
            (max as i32 as u32, true)
        } else {
            (value as i32 as u32, false)
        }
    }

    fn sat_unsigned(value: i64, bits: u32) -> (u32, bool) {
        if bits == 0 {
            return (0, value != 0);
        }
        let max = if bits >= 32 {
            i64::from(u32::MAX)
        } else {
            (1i64 << bits) - 1
        };
        if value < 0 {
            (0, true)
        } else if value > max {
            (max as u32, true)
        } else {
            (value as u32, false)
        }
    }

    fn exec_qadd(&mut self, inst: u32, op: Op) {
        let rn = ((inst >> 16) & 0xf) as usize;
        let rd = ((inst >> 12) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let n = self.read_reg(rn) as i32 as i64;
        let m = self.read_reg(rm) as i32 as i64;
        let (value, saturated) = match op {
            Op::Qadd => Self::sat_signed(n + m, 32),
            Op::Qsub => Self::sat_signed(n - m, 32),
            Op::Qdadd => {
                let (doubled, sat_double) = Self::sat_signed(m * 2, 32);
                let (result, sat_add) = Self::sat_signed(n + doubled as i32 as i64, 32);
                (result, sat_double || sat_add)
            }
            _ => {
                let (doubled, sat_double) = Self::sat_signed(m * 2, 32);
                let (result, sat_sub) = Self::sat_signed(n - doubled as i32 as i64, 32);
                (result, sat_double || sat_sub)
            }
        };
        self.regs[rd] = value;
        if saturated {
            self.cpsr.q = true;
        }
    }

    fn exec_sat(&mut self, inst: u32, op: Op) {
        let rd = ((inst >> 12) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let sat_imm = (inst >> 16) & 0x1f;
        let imm5 = (inst >> 7) & 0x1f;
        let asr = inst & (1 << 6) != 0;
        let raw = self.read_reg(rm);
        let shifted: i64 = if asr {
            let amount = if imm5 == 0 { 32 } else { imm5 };
            let value = raw as i32;
            if amount >= 32 {
                i64::from(value >> 31)
            } else {
                i64::from(value >> amount)
            }
        } else {
            // LSL is a 32-bit operation; sign-extend after the wrap.
            i64::from((raw << imm5) as i32)
        };
        let (result, saturated) = if op == Op::Ssat {
            Self::sat_signed(shifted, sat_imm + 1)
        } else {
            Self::sat_unsigned(shifted, sat_imm)
        };
        self.regs[rd] = result;
        if saturated {
            self.cpsr.q = true;
        }
    }

    fn exec_sat16(&mut self, inst: u32, op: Op) {
        let rd = ((inst >> 12) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let sat_imm = (inst >> 16) & 0x1f;
        let value = self.read_reg(rm);
        let lo = i64::from(value as u16 as i16);
        let hi = i64::from((value >> 16) as u16 as i16);
        let (lo_value, lo_sat) = if op == Op::Ssat16 {
            Self::sat_signed(lo, sat_imm + 1)
        } else {
            Self::sat_unsigned(lo, sat_imm)
        };
        let (hi_value, hi_sat) = if op == Op::Ssat16 {
            Self::sat_signed(hi, sat_imm + 1)
        } else {
            Self::sat_unsigned(hi, sat_imm)
        };
        self.regs[rd] = (lo_value & 0xffff) | ((hi_value & 0xffff) << 16);
        if lo_sat || hi_sat {
            self.cpsr.q = true;
        }
    }

    fn exec_smlad(&mut self, inst: u32, op: Op) {
        let rn = (inst & 0xf) as usize;
        let rm = ((inst >> 8) & 0xf) as usize;
        let ra = ((inst >> 12) & 0xf) as usize;
        let rd = ((inst >> 16) & 0xf) as usize;
        let n = self.read_reg(rn);
        let m = self.read_reg(rm);
        let lo_n = i64::from(n as u16 as i16);
        let hi_n = i64::from((n >> 16) as u16 as i16);
        let lo_m = i64::from(m as u16 as i16);
        let hi_m = i64::from((m >> 16) as u16 as i16);
        match op {
            Op::Smlad | Op::Smlsd => {
                let product = if op == Op::Smlad {
                    lo_n * lo_m + hi_n * hi_m
                } else {
                    lo_n * lo_m - hi_n * hi_m
                };
                let sum = product + i64::from(self.read_reg(ra) as i32);
                self.regs[rd] = sum as u32;
                // Q is set when the 32-bit result cannot represent the sum.
                if sum != i64::from(sum as i32) {
                    self.cpsr.q = true;
                }
            }
            _ => {
                let product = if op == Op::Smlald {
                    lo_n * lo_m + hi_n * hi_m
                } else {
                    lo_n * lo_m - hi_n * hi_m
                };
                let old = (u64::from(self.read_reg(rd)) << 32) | u64::from(self.read_reg(ra));
                let result = (old as i64).wrapping_add(product) as u64;
                self.regs[rd] = (result >> 32) as u32;
                self.regs[ra] = result as u32;
            }
        }
    }

    fn exec_smml(&mut self, inst: u32, op: Op) {
        let rd = ((inst >> 16) & 0xf) as usize;
        let ra = ((inst >> 12) & 0xf) as usize;
        let rm = ((inst >> 8) & 0xf) as usize;
        let rn = (inst & 0xf) as usize;
        let rounded = inst & 0x20 != 0;
        let n = i64::from(self.read_reg(rn) as i32);
        let m = i64::from(self.read_reg(rm) as i32);
        let product = n.wrapping_mul(m);
        // Ra == PC encodes the no-addend aliases SMMUL/SMMULR and the
        // corresponding SMMLS forms.
        let accumulator = if ra == 15 {
            0i64
        } else {
            ((u64::from(self.read_reg(ra))) << 32) as i64
        };
        let mut value = if op == Op::Smmla {
            accumulator.wrapping_add(product)
        } else {
            accumulator.wrapping_sub(product)
        };
        if rounded {
            value = value.wrapping_add(0x8000_0000);
        }
        self.regs[rd] = (value >> 32) as u32;
    }

    fn exec_sel(&mut self, inst: u32) {
        let rn = ((inst >> 16) & 0xf) as usize;
        let rd = ((inst >> 12) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let n = self.read_reg(rn);
        let m = self.read_reg(rm);
        let mut result = 0u32;
        for i in 0..4 {
            let source = if (self.cpsr.ge >> i) & 1 != 0 { n } else { m };
            result |= source & (0xffu32 << (8 * i));
        }
        self.regs[rd] = result;
    }

    fn exec_swp<B: Bus + ?Sized>(&mut self, bus: &mut B, inst: u32, op: Op) -> Result<(), Trap> {
        let rn = ((inst >> 16) & 0xf) as usize;
        let rd = ((inst >> 12) & 0xf) as usize;
        let rm = (inst & 0xf) as usize;
        let virtual_address = self.read_reg(rn);
        let address = self.translate(bus, virtual_address, Access::Write)?;
        let value = self.read_reg(rm);
        // Read the old value before writing, as the source register may equal
        // the destination register.
        let old = if op == Op::Swpb {
            let old = bus.read_u8(address).map_err(|_| Trap::DataAbort)?;
            bus.write_u8(address, value as u8)
                .map_err(|_| Trap::DataAbort)?;
            u32::from(old)
        } else {
            let old = bus.read_u32(address).map_err(|_| Trap::DataAbort)?;
            bus.write_u32(address, value).map_err(|_| Trap::DataAbort)?;
            old
        };
        self.regs[rd] = old;
        Ok(())
    }

    /// `LDREX`/`STREX` family.  Single-core: the exclusive monitor is modelled
    /// as always passing, so `STREX` reports success (`Rd = 0`).
    fn exec_exclusive<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        inst: u32,
        op: Op,
    ) -> Result<(), Trap> {
        let rn = ((inst >> 16) & 0xf) as usize;
        let virtual_address = self.read_reg(rn);
        match op {
            Op::Strexd => {
                let rd = ((inst >> 12) & 0xf) as usize;
                let rt = (inst & 0xf) as usize;
                let lo = self.read_reg(rt);
                let hi = if rt + 1 < 16 {
                    self.read_reg(rt + 1)
                } else {
                    0
                };
                let low = self.translate(bus, virtual_address, Access::Write)?;
                let high = self.translate(bus, virtual_address.wrapping_add(4), Access::Write)?;
                bus.write_u32(low, lo).map_err(|_| Trap::DataAbort)?;
                bus.write_u32(high, hi).map_err(|_| Trap::DataAbort)?;
                self.regs[rd] = 0;
            }
            Op::Strex | Op::Strexb | Op::Strexh => {
                let rd = ((inst >> 12) & 0xf) as usize;
                let rt = (inst & 0xf) as usize;
                let value = self.read_reg(rt);
                let address = self.translate(bus, virtual_address, Access::Write)?;
                match op {
                    Op::Strexb => bus
                        .write_u8(address, value as u8)
                        .map_err(|_| Trap::DataAbort)?,
                    Op::Strexh => {
                        bus.write_u16(address, value as u16)
                            .map_err(|_| Trap::DataAbort)?;
                    }
                    _ => bus.write_u32(address, value).map_err(|_| Trap::DataAbort)?,
                }
                self.regs[rd] = 0;
            }
            Op::Ldrexd => {
                let rt = ((inst >> 12) & 0xf) as usize;
                let low = self.translate(bus, virtual_address, Access::Read)?;
                let high = self.translate(bus, virtual_address.wrapping_add(4), Access::Read)?;
                let lo = bus.read_u32(low).map_err(|_| Trap::DataAbort)?;
                let hi = bus.read_u32(high).map_err(|_| Trap::DataAbort)?;
                self.write_reg(rt, lo);
                if rt + 1 < 16 {
                    self.write_reg(rt + 1, hi);
                }
            }
            Op::Ldrex | Op::Ldrexb | Op::Ldrexh => {
                let rt = ((inst >> 12) & 0xf) as usize;
                let address = self.translate(bus, virtual_address, Access::Read)?;
                let value = match op {
                    Op::Ldrexb => u32::from(bus.read_u8(address).map_err(|_| Trap::DataAbort)?),
                    Op::Ldrexh => u32::from(bus.read_u16(address).map_err(|_| Trap::DataAbort)?),
                    _ => bus.read_u32(address).map_err(|_| Trap::DataAbort)?,
                };
                self.write_reg(rt, value);
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    // --- loads and stores -----------------------------------------------------

    fn exec_single<B: Bus + ?Sized>(&mut self, bus: &mut B, inst: u32, op: Op) -> Result<(), Trap> {
        let pre_index = inst & (1 << 24) != 0;
        let add = inst & (1 << 23) != 0;
        // For single data transfer, bit25 == 0 selects an immediate offset.
        let imm_form = inst & 0x0200_0000 == 0;
        let writeback = !pre_index || inst & (1 << 21) != 0;
        let load = matches!(op, Op::Ldr | Op::Ldrb | Op::Ldrt | Op::Ldrbt);
        let byte = matches!(op, Op::Ldrb | Op::Strb | Op::Ldrbt | Op::Strbt);
        // The T forms use user-mode permissions for translation regardless of
        // the current processor mode.
        let user = matches!(op, Op::Ldrt | Op::Strt | Op::Ldrbt | Op::Strbt);
        let rn = ((inst >> 16) & 0xf) as usize;
        let rt = ((inst >> 12) & 0xf) as usize;

        let offset = if imm_form {
            inst & 0xfff
        } else {
            let rm = (inst & 0xf) as usize;
            let imm5 = (inst >> 7) & 0x1f;
            let kind = Self::decode_imm_shift_kind((inst >> 5) & 3, imm5);
            let amount = Self::imm_shift_amount((inst >> 5) & 3, imm5);
            let value = self.read_reg(rm);
            let carry = u32::from(self.cpsr.c);
            self.shift_c(value, kind, amount, carry)
        };

        let base = self.read_reg(rn);
        let offset_addr = if add {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        let virtual_address = if pre_index { offset_addr } else { base };
        let access = if load { Access::Read } else { Access::Write };
        let address = if user {
            self.translate_as(bus, virtual_address, access, false)?
        } else {
            self.translate(bus, virtual_address, access)?
        };

        if load {
            let data = if byte {
                u32::from(bus.read_u8(address).map_err(|_| Trap::DataAbort)?)
            } else {
                bus.read_u32(address).map_err(|_| Trap::DataAbort)?
            };
            if writeback {
                self.write_reg(rn, offset_addr);
            }
            self.write_reg(rt, data);
        } else {
            let value = self.read_reg(rt);
            if byte {
                bus.write_u8(address, value as u8)
                    .map_err(|_| Trap::DataAbort)?;
            } else {
                bus.write_u32(address, value).map_err(|_| Trap::DataAbort)?;
            }
            if writeback {
                self.write_reg(rn, offset_addr);
            }
        }
        Ok(())
    }

    fn exec_extra<B: Bus + ?Sized>(&mut self, bus: &mut B, inst: u32, op: Op) -> Result<(), Trap> {
        let pre_index = inst & (1 << 24) != 0;
        let add = inst & (1 << 23) != 0;
        let imm_form = inst & (1 << 22) != 0;
        let writeback = !pre_index || inst & (1 << 21) != 0;
        let rn = ((inst >> 16) & 0xf) as usize;
        let rt = ((inst >> 12) & 0xf) as usize;

        let offset = if imm_form {
            (((inst >> 8) & 0xf) << 4) | (inst & 0xf)
        } else {
            let rm = (inst & 0xf) as usize;
            self.read_reg(rm)
        };

        let base = self.read_reg(rn);
        let offset_addr = if add {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        let address = if pre_index { offset_addr } else { base };

        match op {
            Op::Ldrh | Op::Strh => {
                if op == Op::Ldrh {
                    let paddr = self.translate(bus, address, Access::Read)?;
                    let data = u32::from(bus.read_u16(paddr).map_err(|_| Trap::DataAbort)?);
                    if writeback {
                        self.write_reg(rn, offset_addr);
                    }
                    self.write_reg(rt, data);
                } else {
                    let paddr = self.translate(bus, address, Access::Write)?;
                    let value = self.read_reg(rt);
                    bus.write_u16(paddr, value as u16)
                        .map_err(|_| Trap::DataAbort)?;
                    if writeback {
                        self.write_reg(rn, offset_addr);
                    }
                }
            }
            Op::Ldrsb => {
                let paddr = self.translate(bus, address, Access::Read)?;
                let data = bus.read_u8(paddr).map_err(|_| Trap::DataAbort)? as i8 as i32 as u32;
                if writeback {
                    self.write_reg(rn, offset_addr);
                }
                self.write_reg(rt, data);
            }
            Op::Ldrsh => {
                let paddr = self.translate(bus, address, Access::Read)?;
                let data = bus.read_u16(paddr).map_err(|_| Trap::DataAbort)? as i16 as i32 as u32;
                if writeback {
                    self.write_reg(rn, offset_addr);
                }
                self.write_reg(rt, data);
            }
            Op::Ldrd => {
                let low = self.translate(bus, address, Access::Read)?;
                let high = self.translate(bus, address.wrapping_add(4), Access::Read)?;
                let lo = bus.read_u32(low).map_err(|_| Trap::DataAbort)?;
                let hi = bus.read_u32(high).map_err(|_| Trap::DataAbort)?;
                if writeback {
                    self.write_reg(rn, offset_addr);
                }
                self.write_reg(rt, lo);
                if rt + 1 < 16 {
                    self.write_reg(rt + 1, hi);
                }
            }
            Op::Strd => {
                let lo = self.read_reg(rt);
                let hi = self.read_reg(rt + 1);
                let low = self.translate(bus, address, Access::Write)?;
                let high = self.translate(bus, address.wrapping_add(4), Access::Write)?;
                bus.write_u32(low, lo).map_err(|_| Trap::DataAbort)?;
                bus.write_u32(high, hi).map_err(|_| Trap::DataAbort)?;
                if writeback {
                    self.write_reg(rn, offset_addr);
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn exec_block<B: Bus + ?Sized>(&mut self, bus: &mut B, inst: u32, op: Op) -> Result<(), Trap> {
        let pre_index = inst & (1 << 24) != 0;
        let add = inst & (1 << 23) != 0;
        let writeback = inst & (1 << 21) != 0;
        let load = op == Op::Ldm;
        let rn = ((inst >> 16) & 0xf) as usize;
        let list = inst & 0xffff;
        let count = list.count_ones();
        if count == 0 {
            return Ok(());
        }

        let base = self.read_reg(rn);
        let bytes = count.wrapping_mul(4);
        let (start, new_base) = match (pre_index, add) {
            (false, true) => (base, base.wrapping_add(bytes)), // IA
            (true, true) => (base.wrapping_add(4), base.wrapping_add(bytes)), // IB
            (false, false) => (
                base.wrapping_sub(bytes.wrapping_sub(4)),
                base.wrapping_sub(bytes),
            ), // DA
            (true, false) => (base.wrapping_sub(bytes), base.wrapping_sub(bytes)), // DB
        };

        let base_in_list = (list >> rn) & 1 != 0;
        let user_bank = inst & (1 << 22) != 0;
        let exception_return = user_bank && load && (list >> PC) & 1 != 0;
        let mut address = start;

        if load {
            let mut loaded = [None; 16];
            for (i, slot) in loaded.iter_mut().enumerate() {
                if (list >> i) & 1 != 0 {
                    let paddr = self.translate(bus, address, Access::Read)?;
                    *slot = Some(bus.read_u32(paddr).map_err(|_| Trap::DataAbort)?);
                    address = address.wrapping_add(4);
                }
            }
            if writeback && !base_in_list {
                self.write_reg(rn, new_base);
            }
            for (i, value) in loaded.iter().enumerate() {
                if let Some(value) = value {
                    if i == PC {
                        self.next_pc = Some(*value & !1);
                    } else if user_bank && !exception_return {
                        // LDM (user): the loaded registers go to the user bank.
                        self.set_user_reg(i, *value);
                    } else {
                        self.regs[i] = *value;
                    }
                }
            }
            // `LDM ... {.., pc}^` returns from an exception: restore the CPSR
            // from the current mode's SPSR.
            if exception_return && !matches!(self.cpsr.mode, USR_MODE | SYS_MODE) {
                let spsr = self.banks[Self::mode_index(self.cpsr.mode)].spsr;
                self.restore_cpsr(spsr);
            }
        } else {
            for i in 0..16 {
                if (list >> i) & 1 != 0 {
                    let value = if user_bank {
                        self.user_reg(i)
                    } else {
                        self.read_reg(i)
                    };
                    let paddr = self.translate(bus, address, Access::Write)?;
                    bus.write_u32(paddr, value).map_err(|_| Trap::DataAbort)?;
                    address = address.wrapping_add(4);
                }
            }
            if writeback {
                self.write_reg(rn, new_base);
            }
        }
        Ok(())
    }

    // --- flag / shift helpers -------------------------------------------------

    fn mask(width: u32, lsb: u32) -> u32 {
        if width >= 32 {
            u32::MAX
        } else {
            ((1u32 << width) - 1) << lsb
        }
    }

    fn set_apsr(&mut self, value: u32, set_overflow: bool) {
        self.cpsr.n = value >> 31 != 0;
        self.cpsr.z = value == 0;
        self.cpsr.c = self.carry_out;
        if set_overflow {
            self.cpsr.v = self.overflow;
        }
    }

    fn add_with_carry(&mut self, x: u32, y: u32, carry_in: u32) -> u32 {
        let unsigned_sum = u64::from(x) + u64::from(y) + u64::from(carry_in);
        let result = unsigned_sum as u32;
        self.carry_out = unsigned_sum > u64::from(u32::MAX);
        let signed_sum = i64::from(x as i32) + i64::from(y as i32) + i64::from(carry_in);
        self.overflow = i64::from(result as i32) != signed_sum;
        result
    }

    fn expand_imm_c(&mut self, imm12: u32, carry_in: bool) -> u32 {
        let unrotated = imm12 & 0xff;
        let amount = 2 * ((imm12 >> 8) & 0xf);
        if amount == 0 {
            self.carry_out = carry_in;
            return unrotated;
        }
        self.ror_c(unrotated, amount)
    }

    fn ror_c(&mut self, value: u32, amount: u32) -> u32 {
        let result = value.rotate_right(amount & 0x1f);
        self.carry_out = result >> 31 != 0;
        result
    }

    /// Classify an immediate shift: 0/1/2 are LSL/LSR/ASR, 3 is RRX, and 4
    /// is ROR (mirrors the JS core's split).
    fn decode_imm_shift_kind(shift_type: u32, imm5: u32) -> u32 {
        match shift_type {
            0 => 0,
            1 | 2 => shift_type,
            _ => {
                if imm5 == 0 {
                    3
                } else {
                    4
                }
            }
        }
    }

    /// The amount for an immediate shift.  LSL #0 and ROR #0 (RRX) use the
    /// special values 0 and 1 respectively; LSR/ASR #0 encode a shift of 32.
    fn imm_shift_amount(shift_type: u32, imm5: u32) -> u32 {
        match shift_type {
            0 => imm5,
            1 | 2 => {
                if imm5 == 0 {
                    32
                } else {
                    imm5
                }
            }
            _ => {
                if imm5 == 0 {
                    1
                } else {
                    imm5
                }
            }
        }
    }

    /// Register-specified shifts have no RRX form; type 3 is ROR.
    fn decode_reg_shift(shift_type: u32) -> u32 {
        if shift_type == 3 {
            4
        } else {
            shift_type
        }
    }

    fn shift_c(&mut self, value: u32, kind: u32, amount: u32, carry_in: u32) -> u32 {
        if amount == 0 {
            self.carry_out = carry_in != 0;
            return value;
        }
        match kind {
            0 => {
                // LSL
                if amount < 32 {
                    self.carry_out = (value >> (32 - amount)) & 1 != 0;
                    value << amount
                } else {
                    self.carry_out = amount == 32 && value & 1 != 0;
                    0
                }
            }
            1 => {
                // LSR
                if amount < 32 {
                    self.carry_out = (value >> (amount - 1)) & 1 != 0;
                    value >> amount
                } else if amount == 32 {
                    self.carry_out = value >> 31 != 0;
                    0
                } else {
                    self.carry_out = false;
                    0
                }
            }
            2 => {
                // ASR
                if amount < 32 {
                    self.carry_out = (value >> (amount - 1)) & 1 != 0;
                    ((value as i32) >> amount) as u32
                } else {
                    self.carry_out = value >> 31 != 0;
                    ((value as i32) >> 31) as u32
                }
            }
            3 => {
                // RRX
                self.carry_out = value & 1 != 0;
                (carry_in << 31) | (value >> 1)
            }
            _ => {
                // ROR
                self.ror_c(value, amount)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Memory;

    const BASE: u32 = 0x100;

    fn run(words: &[u32], steps: usize, regs: &[(usize, u32)], cpsr: u32) -> (Cpu, Memory<0x1000>) {
        let mut cpu = Cpu::new();
        cpu.cpsr = Cpsr::from_u32(cpsr);
        for &(index, value) in regs {
            cpu.regs[index] = value;
        }
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, words);
        for _ in 0..steps {
            cpu.step(&mut mem).expect("instruction must retire");
        }
        (cpu, mem)
    }

    fn run_vfp<F: FnOnce(&mut Cpu)>(
        words: &[u32],
        steps: usize,
        cpsr: u32,
        setup: F,
    ) -> (Cpu, Memory<0x1000>) {
        let mut cpu = Cpu::new();
        cpu.cp15.write(1, 0, 0, 2, 0x00f0_0000);
        cpu.vfp.fpexc = crate::vfp::FPEXC_EN;
        cpu.cpsr = Cpsr::from_u32(cpsr);
        setup(&mut cpu);
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, words);
        for _ in 0..steps {
            cpu.step(&mut mem).expect("instruction must retire");
        }
        (cpu, mem)
    }

    #[test]
    fn movw_movt_build_constant() {
        let (cpu, _) = run(&[0xe301_0234, 0xe345_0678], 2, &[], 0x13);
        assert_eq!(cpu.regs[0], 0x5678_1234);
        assert_eq!(cpu.regs[PC], BASE + 8);
    }

    #[test]
    fn mov_immediate_sets_flags_and_rotation_carry() {
        // MOVS r0, #0xff ror 8  -> 0xff000000, C = 1
        // MOVS r1, #1 ror 24    -> 0x00000100, C = 0
        let (cpu, _) = run(
            &[0xe3b0_04ff, 0xe3b0_1c01],
            2,
            &[],
            0x3000_0013, // C=1, V=1, SVC
        );
        assert_eq!(cpu.regs[0], 0xff00_0000);
        assert_eq!(cpu.regs[1], 0x0000_0100);
        assert_eq!(cpu.cpsr.to_u32(), 0x1000_0013); // N=0 Z=0 C=0 V=1
    }

    #[test]
    fn add_immediate_sets_carry_and_overflow() {
        // ADDS r2, r0, r1 with 0xffffffff + 1 -> 0, C=1, Z=1
        // ADDS r5, r3, r4 with 0x7fffffff + 1 -> 0x80000000, N=1, V=1
        let (cpu, _) = run(
            &[0xe090_2001, 0xe093_5004],
            2,
            &[(0, 0xffff_ffff), (1, 1), (3, 0x7fff_ffff), (4, 1)],
            0x13,
        );
        assert_eq!(cpu.regs[2], 0);
        assert_eq!(cpu.regs[5], 0x8000_0000);
        assert_eq!(cpu.cpsr.to_u32(), 0x9000_0013); // N=1 C=0 V=1 Z=0
    }

    #[test]
    fn sub_and_cmp_report_borrow() {
        // SUBS r2, r0, r1 (0 - 1) -> 0xffffffff, C=0 (borrow), N=1
        // CMP r0, r1 -> same flags
        let (cpu, _) = run(&[0xe050_2001, 0xe150_0001], 2, &[(0, 0), (1, 1)], 0x13);
        assert_eq!(cpu.regs[2], 0xffff_ffff);
        assert_eq!(cpu.cpsr.to_u32(), 0x8000_0013); // N=1 Z=0 C=0 V=0
    }

    #[test]
    fn add_register_with_immediate_shift() {
        // ADD r0, r1, r2 LSL #3 -> 3 + (5 << 3) = 43
        // SUB r3, r4, r5 LSR #2 -> 0x10 - (0x20 >> 2) = 8
        let (cpu, _) = run(
            &[0xe081_0182, 0xe044_3125],
            2,
            &[(1, 3), (2, 5), (4, 0x10), (5, 0x20)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 43);
        assert_eq!(cpu.regs[3], 8);
        assert_eq!(cpu.cpsr.to_u32(), 0x13); // no S bits: flags unchanged
    }

    #[test]
    fn adc_sbc_rsb_flag_semantics() {
        // C=0: ADC 10+3+0=13; SBC 10-3-1=6; RSB 10-3=7.
        let (cpu, _) = run(
            &[0xe0a0_2001, 0xe0c0_3001, 0xe061_4000],
            3,
            &[(0, 10), (1, 3)],
            0x13,
        );
        assert_eq!(cpu.regs[2], 13);
        assert_eq!(cpu.regs[3], 6);
        assert_eq!(cpu.regs[4], 7);
        assert_eq!(cpu.cpsr.to_u32(), 0x13);

        // With C=1: ADC 10+3+1=14; SBC 10-3-0=7; RSBS yields no borrow (C=1).
        let (cpu, _) = run(
            &[0xe0a0_2001, 0xe0c0_3001, 0xe071_4000],
            3,
            &[(0, 10), (1, 3)],
            0x2000_0013,
        );
        assert_eq!(cpu.regs[2], 14);
        assert_eq!(cpu.regs[3], 7);
        assert_eq!(cpu.cpsr.to_u32(), 0x2000_0013);
    }

    #[test]
    fn logical_ops_set_nz_and_preserve_v() {
        // ANDS r0, r1, r2 -> 0x0f, C from shift (RRX); ORR/MVN/EOR/BIC.
        let (cpu, _) = run(
            &[
                0xe011_0002, // ANDS r0, r1, r2
                0xe181_3002, // ORR  r3, r1, r2
                0xe1e0_4000, // MVN  r4, r0
                0xe021_5000, // EOR  r5, r1, r0
                0xe1c0_6002, // BIC  r6, r0, r2
            ],
            5,
            &[(1, 0x00ff), (2, 0x000f)],
            0x1000_0013, // V=1
        );
        assert_eq!(cpu.regs[0], 0x0f);
        assert_eq!(cpu.regs[3], 0x00ff);
        assert_eq!(cpu.regs[4], !0x0f);
        assert_eq!(cpu.regs[5], 0x00f0);
        assert_eq!(cpu.regs[6], 0);
        assert!(!cpu.cpsr.n);
        assert!(!cpu.cpsr.z); // the last flag-setter is ANDS (0x0f)
        assert!(cpu.cpsr.v); // logical ops preserve V
    }

    #[test]
    fn mul_sets_nz_and_leaves_cv() {
        // MULS r0, r1, r2 -> 2 * 3 = 6 (Z=0)
        // MUL  r3, r4, r5 -> 3 * 4 = 12
        let (cpu, _) = run(
            &[0xe010_0291, 0xe003_0594],
            2,
            &[(1, 2), (2, 3), (4, 3), (5, 4)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 6);
        assert_eq!(cpu.regs[3], 12);
        assert_eq!(cpu.cpsr.to_u32(), 0x13);
    }

    #[test]
    fn mul_zero_product_sets_z() {
        // ARMv7: MULS with a zero product sets Z.  The JS core has a Z-flag
        // bug here (it compares a Number64 object to 0), so this case is
        // intentionally excluded from the differential corpus.
        let (cpu, _) = run(&[0xe010_0291], 1, &[(1, 0x1_0000), (2, 0x1_0000)], 0x13);
        assert_eq!(cpu.regs[0], 0);
        assert_eq!(cpu.cpsr.to_u32(), 0x4000_0013); // Z=1
    }

    #[test]
    fn mla_mls_and_long_multiplies() {
        // MLS r12, r0, r1, r2 -> r2 - r0*r1 = 5 - 2*3 = -1
        // UMULL r0,r1, r8,r3 -> 0xffffffff * 3 = 0x2fffffffd
        // SMULL r4,r5, r6,r7 -> -1 * 3 = -3
        let (cpu, _) = run(
            &[0xe06c_2190, 0xe081_0398, 0xe0c5_4796],
            3,
            &[
                (0, 2),
                (1, 3),
                (2, 5),
                (3, 3),
                (6, 0xffff_ffff),
                (7, 3),
                (8, 0xffff_ffff),
            ],
            0x13,
        );
        assert_eq!(cpu.regs[12], 0xffff_ffff);
        assert_eq!(cpu.regs[0], 0xffff_fffd);
        assert_eq!(cpu.regs[1], 0x0000_0002);
        assert_eq!(cpu.regs[4], 0xffff_fffd);
        assert_eq!(cpu.regs[5], 0xffff_ffff);
    }

    #[test]
    fn smulbb_multiplies_bottom_halves() {
        // SMULBB r4, r5, r6 with r5 = 0x0002_0003, r6 = 0x0004_0005 -> 3*5=15
        let (cpu, _) = run(
            &[0xe164_0685],
            1,
            &[(5, 0x0002_0003), (6, 0x0004_0005)],
            0x13,
        );
        assert_eq!(cpu.regs[4], 15);
    }

    #[test]
    fn smlabb_accumulates_bottom_halves() {
        // SMLABB r0, r0, r3, r4 with r0=5, r3=7, r4=3 -> 5*7 + 3 = 38
        let (cpu, _) = run(&[0xe100_4380], 1, &[(0, 5), (3, 7), (4, 3)], 0x13);
        assert_eq!(cpu.regs[0], 38);
    }

    #[test]
    fn smlabt_uses_top_half_of_the_first_operand() {
        // SMLABT r4, r5, r6, r7 with r5=0x0002_0003,
        // r6=4, r7=5 -> 2*4 + 5 = 13
        let (cpu, _) = run(&[0xe104_76c5], 1, &[(5, 0x0002_0003), (6, 4), (7, 5)], 0x13);
        assert_eq!(cpu.regs[4], 13);
    }

    #[test]
    fn clz_counts_leading_zeros() {
        let (cpu, _) = run(&[0xe16f_0f11, 0xe16f_2f10], 2, &[(1, 1)], 0x13);
        assert_eq!(cpu.regs[0], 31);
        assert_eq!(cpu.regs[2], 27); // 0x1f -> 27 leading zeros
    }

    #[test]
    fn uxtb_uxth_sxtb_sxth_and_rotation() {
        // UXTB r0, r1          (r1 = 0x80ff -> 0xff)
        // SXTB r2, r1          -> -1
        // UXTH r3, r1, ror #16 -> 0x80ff
        // SXTH r4, r1          -> -32513 (0x80ff)
        let (cpu, _) = run(
            &[0xe6ef_0071, 0xe6af_2071, 0xe6ff_3871, 0xe6bf_4071],
            4,
            &[(1, 0x1234_80ff)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0xff);
        assert_eq!(cpu.regs[2], 0xffff_ffff);
        assert_eq!(cpu.regs[3], 0x1234);
        assert_eq!(cpu.regs[4], 0xffff_80ff);
    }

    #[test]
    fn bfi_bfc_ubfx_sbfx() {
        // BFI  r0, r1, #8, #8   (r0 = 0, r1 = 0xab -> 0xab00)
        // BFC  r0, #4, #4       -> clears bits 7:4 -> 0xab00
        // UBFX r2, r3, #4, #8   (r3 = 0x1234 -> 0x23)
        // SBFX r4, r3, #4, #4   (0x1234 -> bits 7:4 = 3 -> +3)
        // SBFX r5, r3, #4, #8   (0x23 -> +0x23)
        let (cpu, _) = run(
            &[
                0xe7cf_0411,
                0xe7c7_021f,
                0xe7e7_2253,
                0xe7a3_4253,
                0xe7a7_5253,
            ],
            5,
            &[(1, 0xab), (3, 0x1234)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0xab00);
        assert_eq!(cpu.regs[2], 0x23);
        assert_eq!(cpu.regs[4], 3);
        assert_eq!(cpu.regs[5], 0x23);
    }

    #[test]
    fn load_store_byte_halfword_signed_and_double() {
        // STRB/STRH/STRD then LDRB/LDRSB/LDRH/LDRSH/LDRD.
        let (cpu, mut mem) = run(
            &[
                0xe5c0_1001, // STRB r1, [r0, #1]
                0xe1c0_20b2, // STRH r2, [r0, #2]
                0xe1c0_40f8, // STRD r4, [r0, #8]
                0xe5d0_3001, // LDRB r3, [r0, #1]
                0xe1d0_50d2, // LDRSB r5, [r0, #2]
                0xe1d0_60b2, // LDRH r6, [r0, #2]
                0xe1d0_70f2, // LDRSH r7, [r0, #2]
                0xe1c0_80d8, // LDRD r8, [r0, #8]
            ],
            8,
            &[
                (0, 0x200),
                (1, 0xff),
                (2, 0x8001),
                (4, 0x1122_3344),
                (5, 0x5566_7788),
            ],
            0x13,
        );
        assert_eq!(cpu.regs[3], 0xff);
        assert_eq!(cpu.regs[5], 1); // LDRSB reads a byte (0x01)
        assert_eq!(cpu.regs[6], 0x8001);
        assert_eq!(cpu.regs[7], 0xffff_8001);
        assert_eq!(cpu.regs[8], 0x1122_3344);
        assert_eq!(cpu.regs[9], 0x5566_7788);
        assert_eq!(mem.read_u8(0x201).unwrap(), 0xff);
        assert_eq!(mem.read_u32(0x208).unwrap(), 0x1122_3344);
        assert_eq!(mem.read_u32(0x20c).unwrap(), 0x5566_7788);
    }

    #[test]
    fn ldm_stm_all_addressing_modes() {
        let words = [
            0xe880_0006, // STMIA r0, {r1,r2}
            0xe890_0018, // LDMIA r0, {r3,r4}
            0xe980_0006, // STMIB r0, {r1,r2}
            0xe990_0060, // LDMIB r0, {r5,r6}
            0xe800_0006, // STMDA r0, {r1,r2}
            0xe810_0180, // LDMDA r0, {r7,r8}
            0xe900_0006, // STMDB r0, {r1,r2}
            0xe910_0600, // LDMDB r0, {r9,r10}
        ];
        let (cpu, _) = run(&words, 8, &[(0, 0x400), (1, 0x11), (2, 0x22)], 0x13);
        assert_eq!((cpu.regs[3], cpu.regs[4]), (0x11, 0x22));
        assert_eq!((cpu.regs[5], cpu.regs[6]), (0x11, 0x22));
        assert_eq!((cpu.regs[7], cpu.regs[8]), (0x11, 0x22));
        assert_eq!((cpu.regs[9], cpu.regs[10]), (0x11, 0x22));
        assert_eq!(cpu.regs[0], 0x400); // no writeback
    }

    #[test]
    fn ldm_stm_writeback_and_push_pop() {
        let (cpu, mut mem) = run(
            &[
                0xe8a0_0006, // STMIA r0!, {r1,r2}   -> r0 = 0x408
                0xe920_0006, // STMDB r0!, {r1,r2}   -> r0 = 0x400
                0xe92d_0006, // PUSH {r1,r2}         -> SP = 0x1f8
                0xe8bd_0006, // POP  {r1,r2}         -> SP = 0x200
            ],
            4,
            &[(0, 0x400), (1, 0x11), (2, 0x22), (13, 0x200)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0x400);
        assert_eq!(cpu.regs[13], 0x200);
        assert_eq!(mem.read_u32(0x400).unwrap(), 0x11);
        assert_eq!(mem.read_u32(0x404).unwrap(), 0x22);
        assert_eq!(mem.read_u32(0x1f8).unwrap(), 0x11);
        assert_eq!(mem.read_u32(0x1fc).unwrap(), 0x22);
    }

    #[test]
    fn ldr_pc_and_bx_branch() {
        // BX r1 where r1 points at the second word.
        let (cpu, _) = run(&[0xe12f_ff11, 0xe3a0_2007], 2, &[(1, BASE + 4)], 0x13);
        assert_eq!(cpu.regs[2], 7);
        assert_eq!(cpu.regs[PC], BASE + 8);
    }

    #[test]
    fn svc_traps_without_corrupting_state() {
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        cpu.regs[0] = 0x1234;
        cpu.regs[7] = 4;
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xef00_0000]);
        assert_eq!(cpu.step(&mut mem), Err(Trap::Syscall(0)));
        assert_eq!(cpu.regs[0], 0x1234);
        assert_eq!(cpu.regs[7], 4);
        assert_eq!(cpu.regs[PC], BASE);
        cpu.regs[0] = 9;
        cpu.resume_at(BASE + 4);
        assert_eq!(cpu.regs[PC], BASE + 4);
    }

    #[test]
    fn conditional_branch_taken_skips_word() {
        // BEQ +0 at 0x108 targets PC+8 = 0x110, skipping 0x10c.
        let (cpu, _) = run(
            &[
                0xe3a0_0000, // MOV r0, #0
                0xe350_0000, // CMP r0, #0  (Z=1)
                0x0a00_0000, // BEQ 0x110
                0xe3a0_1001, // MOV r1, #1 (skipped)
                0xe3a0_2002, // MOV r2, #2
            ],
            4,
            &[],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0);
        assert_eq!(cpu.regs[1], 0);
        assert_eq!(cpu.regs[2], 2);
        assert_eq!(cpu.regs[PC], BASE + 0x14);
    }

    #[test]
    fn conditional_execution_respects_flags() {
        // MOVS r0,#0 sets Z; MOVEQ runs, MOVNE does not.
        let (cpu, _) = run(&[0xe3b0_0000, 0x03a0_1002, 0x13a0_2003], 3, &[], 0x13);
        assert_eq!(cpu.regs[1], 2);
        assert_eq!(cpu.regs[2], 0);
    }

    #[test]
    fn bl_links_and_b_branches_back() {
        // 0x100 BL 0x108 -> LR=0x104
        // 0x108 MOV r0,#1; 0x10c MOV r1,#2; 0x110 B 0x104; 0x104 MOV r2,#3
        let (cpu, _) = run(
            &[
                0xeb00_0000,
                0xe3a0_2003,
                0xe3a0_0001,
                0xe3a0_1002,
                0xeaff_fffb,
            ],
            5,
            &[],
            0x13,
        );
        assert_eq!(cpu.regs[LR], BASE + 4);
        assert_eq!(cpu.regs[0], 1);
        assert_eq!(cpu.regs[1], 2);
        assert_eq!(cpu.regs[2], 3);
        assert_eq!(cpu.regs[PC], BASE + 8);
    }

    #[test]
    fn ldr_str_immediate_pre_post_writeback() {
        // STR r0,[r1,#4]; LDR r2,[r1,#4]; LDR r3,[r1],#4; STR r2,[r1,#-4]!
        let (cpu, mem) = run(
            &[
                0xe3a0_00aa,
                0xe581_0004,
                0xe591_2004,
                0xe491_3004,
                0xe521_2004,
            ],
            5,
            &[(1, 0x200)],
            0x13,
        );
        assert_eq!(cpu.regs[1], 0x200);
        assert_eq!(cpu.regs[2], 0xaa);
        assert_eq!(cpu.regs[3], 0);

        let mut check = mem;
        assert_eq!(check.read_u32(0x200).unwrap(), 0xaa);
        assert_eq!(check.read_u32(0x204).unwrap(), 0xaa);
    }

    #[test]
    fn literal_pool_load_uses_pc_plus_eight() {
        // LDR r0, [pc, #4] at 0x100 -> reads 0x10c.
        let (cpu, _) = run(
            &[0xe59f_0004, 0xe1a0_0000, 0xe1a0_0000, 0xdead_beef],
            1,
            &[],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0xdead_beef);
    }

    #[test]
    fn register_shift_amount_uses_low_byte() {
        // ADD r0, r1, r2 LSR r3 with r3 = 0x100 + 4 -> shift amount 4.
        let (cpu, _) = run(&[0xe081_0332], 1, &[(1, 0), (2, 0x1000), (3, 0x104)], 0x13);
        assert_eq!(cpu.regs[0], 0x100);
    }

    #[test]
    fn unsupported_instruction_traps_without_advancing() {
        // An unallocated media encoding is outside the implemented subset.
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xe600_0010]);
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.regs[PC], BASE);
    }

    #[test]
    fn cp10_vfp_traps_until_cpacr_and_fpexc_are_enabled() {
        // MCR p10, 0, r0, c1, c0, 0 -> vmov s2, r0.  With CPACR access denied
        // it is an Undefined instruction and commits nothing.
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        cpu.regs[0] = 0x3f80_0000;
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xee01_0a10]);
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.regs[PC], BASE);
        assert_eq!(cpu.vfp.s(2), 0);

        // CPACR enabled but FPEXC.EN clear still traps.
        assert!(cpu.cp15.write(1, 0, 0, 2, 0x00f0_0000));
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.vfp.s(2), 0);

        // Enabling FPEXC.EN makes the same instruction execute.
        cpu.vfp.fpexc = crate::vfp::FPEXC_EN;
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.vfp.s(2), 0x3f80_0000);
        assert_eq!(cpu.regs[PC], BASE + 4);

        // MRC p10, 0, r0, c1, c0, 0 -> vmov r0, s2 reads it back.
        cpu.set_pc(BASE + 4);
        cpu.regs[0] = 0;
        mem.load_words(BASE + 4, &[0xee11_0a10]);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[0], 0x3f80_0000);
    }

    #[test]
    fn other_coprocessors_still_report_coprocessor_trap() {
        // MRC p14, 0, r0, c0, c0, 0 is not modeled by the core and stays a
        // coprocessor trap for the runner.
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xee10_0e10]);
        assert_eq!(
            cpu.step(&mut mem),
            Err(Trap::Coprocessor {
                coproc: 14,
                opc1: 0,
                crn: 0,
                crm: 0,
                opc2: 0,
                rd: 0,
                read: true,
            })
        );
        assert_eq!(cpu.regs[PC], BASE);
    }

    #[test]
    fn vfp_lazy_trap_then_kernel_enables_cpacr_and_fpexc() {
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        cpu.regs[0] = crate::vfp::FPEXC_EN;
        cpu.vfp.set_s(1, 1.5f32.to_bits());
        cpu.vfp.set_s(2, 2.5f32.to_bits());
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xee30_0a81]); // vadd.f32 s0, s1, s2
        mem.load_words(BASE + 0x20, &[0xeee8_0a10]); // vmsr fpexc, r0

        // First use traps like Linux's lazy VFP handler expects.
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.regs[PC], BASE);
        assert_eq!(cpu.vfp.s(0), 0);

        // Kernel side: grant CP10/CP11 full access, then write FPEXC.EN.
        assert!(cpu.cp15.write(1, 0, 0, 2, 0x00f0_0000));
        cpu.set_pc(BASE + 0x20);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.vfp.fpexc, crate::vfp::FPEXC_EN);
        assert_eq!(cpu.regs[PC], BASE + 0x24);

        // Retry the faulting instruction now succeeds.
        cpu.set_pc(BASE);
        cpu.step(&mut mem).unwrap();
        assert_eq!(f32::from_bits(cpu.vfp.s(0)), 4.0);
    }

    #[test]
    fn vfp_cpacr_privileged_only_access() {
        // Both CP10/CP11 fields = 0b01 (privileged only).
        let mut cpu = Cpu::new();
        assert!(cpu.cp15.write(1, 0, 0, 2, 0x0050_0000));
        cpu.vfp.fpexc = crate::vfp::FPEXC_EN;
        cpu.regs[0] = 0x1234_5678;
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xee00_0a10]); // vmov s0, r0
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.vfp.s(0), 0x1234_5678);

        cpu.change_mode(USR_MODE);
        cpu.regs[0] = 0xffff_0000;
        cpu.set_pc(BASE);
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.vfp.s(0), 0x1234_5678);
        assert_eq!(cpu.regs[PC], BASE);
    }

    #[test]
    fn vfp_system_registers_and_flags() {
        let (cpu, _) = run_vfp(
            &[
                0xeef0_0a10, // vmrs r0, fpsid
                0xeef7_1a10, // vmrs r1, mvfr0
                0xeef6_2a10, // vmrs r2, mvfr1
                0xeef8_3a10, // vmrs r3, fpexc
                0xeee1_4a10, // vmsr fpscr, r4
                0xeef1_5a10, // vmrs r5, fpscr
                0xeef1_fa10, // vmrs APSR_nzcv, fpscr
            ],
            7,
            0x13,
            |cpu| {
                cpu.regs[4] = 0x90c0_0000; // N=1, Z=0, C=0, V=1, round-zero
            },
        );
        assert_eq!(cpu.regs[0], crate::vfp::FPSID);
        assert_eq!(cpu.regs[1], crate::vfp::MVFR0);
        assert_eq!(cpu.regs[2], crate::vfp::MVFR1);
        assert_eq!(cpu.regs[3], crate::vfp::FPEXC_EN);
        assert_eq!(cpu.regs[5], 0x90c0_0000);
        assert!(cpu.cpsr.n && !cpu.cpsr.z && !cpu.cpsr.c && cpu.cpsr.v);
        assert_eq!(cpu.vfp.fpscr & 0x00c0_0000, 0x00c0_0000);

        // FPSID advertises ARM implementer + VFPv3 architecture; MVFR0 says
        // VFPv3-D32 (A_SIMD=2, SP=2, DP=2), MVFR1 does not advertise NEON.
        assert_eq!(crate::vfp::FPSID >> 24, 0x41);
        assert_eq!((crate::vfp::FPSID >> 16) & 0x7f, 3);
        assert_eq!(crate::vfp::MVFR0 & 0xf, 2);
        assert_eq!((crate::vfp::MVFR0 >> 4) & 0xf, 2);
        assert_eq!((crate::vfp::MVFR0 >> 8) & 0xf, 2);
        assert_ne!(crate::vfp::MVFR1 & 0x000f_ff00, 0x0001_1100);

        // Writes to read-only VFP identification registers are ignored.
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        cpu.vfp.fpexc = crate::vfp::FPEXC_EN;
        assert!(cpu.cp15.write(1, 0, 0, 2, 0x00f0_0000));
        cpu.regs[0] = 0xdead_beef;
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xeee0_0a10]); // vmsr fpsid, r0
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.vfp.read_sysreg(0), Some(crate::vfp::FPSID));
        assert_eq!(cpu.regs[PC], BASE + 4);
    }

    #[test]
    fn vfp_sysreg_fpexc_and_fpscr_lazy_gating() {
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        assert!(cpu.cp15.write(1, 0, 0, 2, 0x00f0_0000));
        cpu.regs[0] = 0x1234;
        let mut mem = Memory::<0x1000>::new();
        // With EN clear, FPSID/MVFR/FPEXC reads still work ...
        mem.load_words(BASE, &[0xeef8_0a10, 0xeef0_1a10]); // vmrs r0,fpexc; vmrs r1,fpsid
        cpu.step(&mut mem).unwrap();
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[0], 0);
        assert_eq!(cpu.regs[1], crate::vfp::FPSID);
        // ... but FPSCR transfers trap until the handler enables FPEXC.EN.
        cpu.set_pc(BASE + 8);
        mem.load_words(BASE + 8, &[0xeef1_2a10]); // vmrs r2, fpscr
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.regs[PC], BASE + 8);
        cpu.vfp.fpexc = crate::vfp::FPEXC_EN;
        cpu.regs[2] = 0x5555;
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[2], 0);

        // ID/FPEXC registers are privileged-only in VFPv3.
        cpu.change_mode(USR_MODE);
        cpu.set_pc(BASE + 12);
        mem.load_words(BASE + 12, &[0xeef0_1a10]); // vmrs r1, fpsid in USR
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
    }

    #[test]
    fn vfp_vmov_core_registers_and_high_registers() {
        let (cpu, _) = run_vfp(
            &[
                0xee00_0a10, // vmov s0, r0
                0xee10_1a10, // vmov r1, s0
                0xee0f_0a90, // vmov s31, r0
                0xee1f_2a90, // vmov r2, s31
            ],
            4,
            0x13,
            |cpu| cpu.regs[0] = 0xc049_0fdb, // -pi bits
        );
        assert_eq!(cpu.regs[1], 0xc049_0fdb);
        assert_eq!(cpu.regs[2], 0xc049_0fdb);
        assert_eq!(cpu.vfp.s(0), 0xc049_0fdb);
        assert_eq!(cpu.vfp.s(31), 0xc049_0fdb);

        let (cpu, _) = run_vfp(
            &[
                0xec41_0b10, // vmov d0, r0, r1
                0xec53_2b10, // vmov r2, r3, d0  (r2 low, r3 high)
            ],
            2,
            0x13,
            |cpu| {
                cpu.regs[0] = 0x1122_3344;
                cpu.regs[1] = 0x5566_7788;
            },
        );
        assert_eq!(cpu.vfp.d(0), 0x5566_7788_1122_3344);
        assert_eq!(cpu.regs[2], 0x1122_3344);
        assert_eq!(cpu.regs[3], 0x5566_7788);

        // Two single-precision registers and two core registers.
        let (cpu, _) = run_vfp(
            &[
                0xec41_0a10, // vmov s0, s1, r0, r1
                0xec53_2a10, // vmov r2, r3, s0, s1
            ],
            2,
            0x13,
            |cpu| {
                cpu.regs[0] = 0x3f80_0000;
                cpu.regs[1] = 0x4000_0000;
            },
        );
        assert_eq!(cpu.vfp.s(0), 0x3f80_0000);
        assert_eq!(cpu.vfp.s(1), 0x4000_0000);
        assert_eq!(cpu.regs[2], 0x3f80_0000);
        assert_eq!(cpu.regs[3], 0x4000_0000);

        // High register encodings: s29,s30,s31 and d29,d30,d31.
        let (cpu, _) = run_vfp(
            &[0xee7f_ea2f, 0xee7e_dbaf], // vadd.f32 s29,s30,s31; vadd.f64 d29,d30,d31
            2,
            0x13,
            |cpu| {
                cpu.vfp.set_s(30, 1.5f32.to_bits());
                cpu.vfp.set_s(31, 2.5f32.to_bits());
                cpu.vfp.set_d(30, 3.25f64.to_bits());
                cpu.vfp.set_d(31, 4.75f64.to_bits());
            },
        );
        assert_eq!(f32::from_bits(cpu.vfp.s(29)), 4.0);
        assert_eq!(f64::from_bits(cpu.vfp.d(29)), 8.0);
        // Verify aliasing: s30/s31 are not D14/D15.
        assert_eq!(cpu.vfp.s(31), 2.5f32.to_bits());
    }

    #[test]
    fn vfp_load_store_scalar_and_multiple() {
        let (cpu, mut mem) = run_vfp(
            &[
                0xed80_0a00, // vstr s0, [r0]
                0xedc0_0a01, // vstr s1, [r0, #4]
                0xed80_0b02, // vstr d0, [r0, #8]
                0xed90_2a00, // vldr s4, [r0]
                0xedd0_2a01, // vldr s5, [r0, #4]
                0xed90_6b02, // vldr d6, [r0, #8]
                0xec90_0a04, // vldmia r0, {s0-s3}
                0xeca1_0a04, // vstmia r1!, {s0-s3}
            ],
            8,
            0x13,
            |cpu| {
                cpu.regs[0] = 0x400;
                cpu.regs[1] = 0x600;
                cpu.vfp.set_s(0, 0x3f80_0000);
                cpu.vfp.set_s(1, 0x4000_0000);
                cpu.vfp.set_s(4, 0);
                cpu.vfp.set_s(5, 0);
            },
        );
        assert_eq!(mem.read_u32(0x400).unwrap(), 0x3f80_0000);
        assert_eq!(mem.read_u32(0x404).unwrap(), 0x4000_0000);
        assert_eq!(mem.read_u32(0x408).unwrap(), 0x3f80_0000);
        assert_eq!(mem.read_u32(0x40c).unwrap(), 0x4000_0000);
        // vldr s4/s5 from [r0]/[r0,#4] and d6 from [r0,#8].
        assert_eq!(cpu.vfp.s(4), 0x3f80_0000);
        assert_eq!(cpu.vfp.s(5), 0x4000_0000);
        assert_eq!(cpu.vfp.d(6), 0x4000_0000_3f80_0000);
        // The final vstmia copied s0..s3 to 0x600 with writeback.
        assert_eq!(mem.read_u32(0x600).unwrap(), 0x3f80_0000);
        assert_eq!(mem.read_u32(0x604).unwrap(), 0x4000_0000);
        assert_eq!(mem.read_u32(0x60c).unwrap(), 0x4000_0000);
        assert_eq!(cpu.regs[1], 0x610);

        // Negative scalar offset and VPUSH/VPOP with writeback.
        let (cpu, mut mem) = run_vfp(
            &[
                0xed2d_0b04, // vpush {d0-d1}
                0xecbd_2b04, // vpop {d2-d3}
            ],
            2,
            0x13,
            |cpu| {
                cpu.regs[13] = 0x800;
                cpu.vfp.set_d(0, 0x1122_3344_5566_7788);
                cpu.vfp.set_d(1, 0x99aa_bbcc_ddee_ff00);
            },
        );
        assert_eq!(cpu.regs[13], 0x800);
        assert_eq!(mem.read_u32(0x7f0).unwrap(), 0x5566_7788);
        assert_eq!(mem.read_u32(0x7f4).unwrap(), 0x1122_3344);
        assert_eq!(mem.read_u32(0x7f8).unwrap(), 0xddee_ff00);
        assert_eq!(mem.read_u32(0x7fc).unwrap(), 0x99aa_bbcc);
        assert_eq!(cpu.vfp.d(2), 0x1122_3344_5566_7788);
        assert_eq!(cpu.vfp.d(3), 0x99aa_bbcc_ddee_ff00);
    }

    #[test]
    fn vfp_vmov_immediate_and_unary_ops() {
        let (cpu, _) = run_vfp(
            &[
                0xeeb7_0a00, // vmov.f32 s0, #1.0
                0xeef8_0a00, // vmov.f32 s1, #-2.0
                0xeef7_0b00, // vmov.f64 d16, #1.0
                0xeeb0_1a60, // vmov.f32 s2, s1
                0xeeb0_0ae0, // vabs.f32 s0, s1
                0xeeb1_0a60, // vneg.f32 s0, s1
            ],
            6,
            0x13,
            |_| {},
        );
        assert_eq!(f32::from_bits(cpu.vfp.s(0)), 2.0); // -(-2)
        assert_eq!(f32::from_bits(cpu.vfp.s(1)), -2.0);
        assert_eq!(f32::from_bits(cpu.vfp.s(2)), -2.0);
        assert_eq!(f64::from_bits(cpu.vfp.d(16)), 1.0);

        let (cpu, _) = run_vfp(
            &[
                0xeeb1_0ae0, // vsqrt.f32 s0, s1
                0xeeb0_2bc1, // vabs.f64 d2, d1
                0xeeb1_4bc3, // vsqrt.f64 d4, d3
            ],
            3,
            0x13,
            |cpu| {
                cpu.vfp.set_s(1, 9.0f32.to_bits());
                cpu.vfp.set_d(1, (-4.0f64).to_bits());
                cpu.vfp.set_d(3, 6.25f64.to_bits());
            },
        );
        assert_eq!(f32::from_bits(cpu.vfp.s(0)), 3.0);
        assert_eq!(f64::from_bits(cpu.vfp.d(2)), 4.0);
        assert_eq!(f64::from_bits(cpu.vfp.d(4)), 2.5);
    }

    #[test]
    fn vfp_arithmetic_single_and_double() {
        let (cpu, _) = run_vfp(
            &[
                0xee30_0a81, // vadd.f32 s0, s1, s2
                0xee71_0a61, // vsub.f32 s1, s2, s3
                0xee21_1a82, // vmul.f32 s2, s3, s4
                0xee62_1a62, // vnmul.f32 s3, s4, s5
                0xee82_2a83, // vdiv.f32 s4, s5, s6
                0xee43_2a23, // vmla.f32 s5, s6, s7
                0xee03_3ac4, // vmls.f32 s6, s7, s8
                0xee54_3a64, // vnmla.f32 s7, s8, s9
                0xee14_4a85, // vnmls.f32 s8, s9, s10
            ],
            9,
            0x13,
            |cpu| {
                cpu.vfp.set_s(1, 1.5f32.to_bits());
                cpu.vfp.set_s(2, 2.5f32.to_bits());
                cpu.vfp.set_s(3, 4.0f32.to_bits());
                cpu.vfp.set_s(4, 5.0f32.to_bits());
                cpu.vfp.set_s(5, 10.0f32.to_bits());
                cpu.vfp.set_s(6, 2.5f32.to_bits());
                cpu.vfp.set_s(7, 4.0f32.to_bits());
                cpu.vfp.set_s(8, 3.0f32.to_bits());
                cpu.vfp.set_s(9, 2.0f32.to_bits());
                cpu.vfp.set_s(10, 5.0f32.to_bits());
            },
        );
        // The first eight instructions each use two earlier source regs; note
        // some destinations overwrite values used by later instructions, so
        // check the computed values against the documented sequence.
        // s0 = s1+s2 = 4.0
        assert_eq!(f32::from_bits(cpu.vfp.s(0)), 4.0);
        // s1 = s2 - s3 = 2.5 - 4 = -1.5
        assert_eq!(f32::from_bits(cpu.vfp.s(1)), -1.5);
        // s2 = s3*s4 = 4*5 = 20
        assert_eq!(f32::from_bits(cpu.vfp.s(2)), 20.0);
        // s3 = -(s4*s5) = -50
        assert_eq!(f32::from_bits(cpu.vfp.s(3)), -50.0);
        // s4 = s5/s6 = 10/2.5 = 4
        assert_eq!(f32::from_bits(cpu.vfp.s(4)), 4.0);
        // s5 = s5 + s6*s7 = 10 + 10 = 20
        assert_eq!(f32::from_bits(cpu.vfp.s(5)), 20.0);
        // s6 = s6 - s7*s8 = 2.5 - 12 = -9.5
        assert_eq!(f32::from_bits(cpu.vfp.s(6)), -9.5);
        // s7 = -s7 - s8*s9 = -4 - 6 = -10
        assert_eq!(f32::from_bits(cpu.vfp.s(7)), -10.0);
        // s8 = -(s8 - s9*s10) = -(3 - 2*5) = 7
        assert_eq!(f32::from_bits(cpu.vfp.s(8)), 7.0);

        // Double-precision equivalents.
        let (cpu, _) = run_vfp(
            &[
                0xee31_0b02, // vadd.f64 d0, d1, d2
                0xee32_1b43, // vsub.f64 d1, d2, d3
                0xee23_2b04, // vmul.f64 d2, d3, d4
                0xee84_3b05, // vdiv.f64 d3, d4, d5
                0xee05_4b06, // vmla.f64 d4, d5, d6
                0xee06_5b47, // vmls.f64 d5, d6, d7
            ],
            6,
            0x13,
            |cpu| {
                cpu.vfp.set_d(1, 1.5f64.to_bits());
                cpu.vfp.set_d(2, 2.5f64.to_bits());
                cpu.vfp.set_d(3, 4.0f64.to_bits());
                cpu.vfp.set_d(4, 5.0f64.to_bits());
                cpu.vfp.set_d(5, 10.0f64.to_bits());
                cpu.vfp.set_d(6, 2.0f64.to_bits());
                cpu.vfp.set_d(7, 3.0f64.to_bits());
            },
        );
        assert_eq!(f64::from_bits(cpu.vfp.d(0)), 4.0);
        assert_eq!(f64::from_bits(cpu.vfp.d(1)), -1.5);
        assert_eq!(f64::from_bits(cpu.vfp.d(2)), 20.0);
        assert_eq!(f64::from_bits(cpu.vfp.d(3)), 5.0 / 10.0);
        assert_eq!(f64::from_bits(cpu.vfp.d(4)), 5.0 + 10.0 * 2.0);
        assert_eq!(f64::from_bits(cpu.vfp.d(5)), 10.0 - 2.0 * 3.0);
    }

    #[test]
    fn vfp_compare_sets_fpscr_nzcv() {
        for (a, b, expected) in [
            (2.0f32, 1.0f32, 0x2000_0000u32),
            (1.0, 1.0, 0x6000_0000),
            (1.0, 2.0, 0x8000_0000),
            (f32::NAN, 1.0, 0x3000_0000),
        ] {
            let (cpu, _) = run_vfp(&[0xeeb4_0a60], 1, 0x13, |cpu| {
                cpu.vfp.set_s(0, a.to_bits());
                cpu.vfp.set_s(1, b.to_bits());
            });
            assert_eq!(cpu.vfp.fpscr & 0xf000_0000, expected);
        }
        // Compare with zero and double compare.
        let (cpu, _) = run_vfp(&[0xeeb5_0a40], 1, 0x13, |cpu| {
            cpu.vfp.set_s(0, (-0.0f32).to_bits());
        });
        assert_eq!(cpu.vfp.fpscr & 0xf000_0000, 0x6000_0000);
        let (cpu, _) = run_vfp(&[0xeeb4_0b41], 1, 0x13, |cpu| {
            cpu.vfp.set_d(0, (-3.0f64).to_bits());
            cpu.vfp.set_d(1, 1.0f64.to_bits());
        });
        assert_eq!(cpu.vfp.fpscr & 0xf000_0000, 0x8000_0000);
        // VCMPE with NaN raises IOC.
        let (cpu, _) = run_vfp(&[0xeeb4_0ae0], 1, 0x13, |cpu| {
            cpu.vfp.set_s(0, f32::NAN.to_bits());
            cpu.vfp.set_s(1, 1.0f32.to_bits());
        });
        assert_eq!(cpu.vfp.fpscr & 0xf000_0000, 0x3000_0000);
        assert_ne!(cpu.vfp.fpscr & crate::vfp::FPSCR_IOC, 0);
    }

    #[test]
    fn vfp_convert_integer_float_and_rounding() {
        let (cpu, _) = run_vfp(
            &[
                0xeeb8_0ae0, // vcvt.f32.s32 s0, s1
                0xeef8_0a41, // vcvt.f32.u32 s1, s2
                0xeeb8_2be1, // vcvt.f64.s32 d2, s3
            ],
            3,
            0x13,
            |cpu| {
                cpu.vfp.set_s(1, (-7i32) as u32);
                cpu.vfp.set_s(2, 0xffff_fff0);
                cpu.vfp.set_s(3, (-1000i32) as u32);
            },
        );
        assert_eq!(f32::from_bits(cpu.vfp.s(0)), -7.0);
        assert_eq!(f32::from_bits(cpu.vfp.s(1)), 0xffff_fff0u32 as f32);
        assert_eq!(f64::from_bits(cpu.vfp.d(2)), -1000.0);

        let (cpu, _) = run_vfp(
            &[
                0xeebd_0ae0, // vcvt.s32.f32 s0, s1 (truncate)
                0xeefc_0ac1, // vcvt.u32.f32 s1, s2 (truncate)
                0xeebd_1a61, // vcvtr.s32.f32 s2, s3 (FPSCR rounding)
                0xeefd_1bc3, // vcvt.s32.f64 s3, d3
            ],
            4,
            0x13,
            |cpu| {
                cpu.vfp.set_s(1, (-2.9f32).to_bits());
                cpu.vfp.set_s(2, 123.75f32.to_bits());
                cpu.vfp.set_s(3, 2.5f32.to_bits());
                cpu.vfp.set_d(3, (-42.9f64).to_bits());
                // FPSCR round to nearest even by default.
            },
        );
        assert_eq!(cpu.vfp.s(0), (-2i32) as u32);
        assert_eq!(cpu.vfp.s(1), 123);
        assert_eq!(cpu.vfp.s(2), 2); // ties to even
        assert_eq!(cpu.vfp.s(3), (-42i32) as u32);

        // VCVTR honors FPSCR rounding: +inf on 2.5 -> 3, -inf on -2.5 -> -3.
        let (cpu, _) = run_vfp(&[0xeebd_0a60], 1, 0x13, |cpu| {
            cpu.vfp.fpscr |= 1 << 22; // round toward +inf
            cpu.vfp.set_s(1, 2.5f32.to_bits());
        });
        assert_eq!(cpu.vfp.s(0), 3);
        let (cpu, _) = run_vfp(&[0xeebd_0a60], 1, 0x13, |cpu| {
            cpu.vfp.fpscr |= 2 << 22; // round toward -inf
            cpu.vfp.set_s(1, (-2.5f32).to_bits());
        });
        assert_eq!(cpu.vfp.s(0), (-3i32) as u32);

        // Saturation on out-of-range and NaN -> 0 with IOC.
        let (cpu, _) = run_vfp(&[0xeebd_0ae0, 0xeefc_0ac1], 2, 0x13, |cpu| {
            cpu.vfp.set_s(1, 1.0e20f32.to_bits());
            cpu.vfp.set_s(2, (-1.0f32).to_bits());
        });
        assert_eq!(cpu.vfp.s(0), i32::MAX as u32);
        assert_eq!(cpu.vfp.s(1), 0);
        assert_ne!(cpu.vfp.fpscr & crate::vfp::FPSCR_IOC, 0);
        let (cpu, _) = run_vfp(&[0xeebd_0ae0], 1, 0x13, |cpu| {
            cpu.vfp.set_s(1, f32::NAN.to_bits());
        });
        assert_eq!(cpu.vfp.s(0), 0);
        assert_ne!(cpu.vfp.fpscr & crate::vfp::FPSCR_IOC, 0);
    }

    #[test]
    fn vfp_fixed_point_and_float_format_conversions() {
        let (cpu, _) = run_vfp(
            &[
                0xeebe_0acc, // vcvt.s32.f32 s0, s0, #8
                0xeeba_0acc, // vcvt.f32.s32 s0, s0, #8
                0xeebe_0a44, // vcvt.s16.f32 s0, s0, #8
                0xeeba_0a44, // vcvt.f32.s16 s0, s0, #8
            ],
            4,
            0x13,
            |cpu| cpu.vfp.set_s(0, 3.75f32.to_bits()),
        );
        assert_eq!(cpu.vfp.s(0), 3.75f32.to_bits());

        let (cpu, _) = run_vfp(&[0xeebe_0acc, 0xeeba_0acc], 2, 0x13, |cpu| {
            cpu.vfp.set_s(0, (-2.5f32).to_bits())
        });
        assert_eq!(cpu.vfp.s(0), (-2.5f32).to_bits());

        // Double container fixed-point is sign-extended to 64 bits.
        let (cpu, _) = run_vfp(&[0xeebe_0bcc], 1, 0x13, |cpu| {
            cpu.vfp.set_d(0, (-2.5f64).to_bits())
        });
        let fixed_bits = cpu.vfp.d(0);
        assert_eq!(fixed_bits, (-640i64) as u64);
        let (cpu, _) = run_vfp(&[0xeeba_0bcc], 1, 0x13, |cpu| cpu.vfp.set_d(0, fixed_bits));
        assert_eq!(f64::from_bits(cpu.vfp.d(0)), -2.5);

        // Float <-> double conversion.
        let (cpu, _) = run_vfp(
            &[
                0xeeb7_2ae0, // vcvt.f64.f32 d2, s1
                0xeeb7_0bc1, // vcvt.f32.f64 s0, d1
            ],
            2,
            0x13,
            |cpu| {
                cpu.vfp.set_s(1, 1.25f32.to_bits());
                cpu.vfp.set_d(1, (-3.5f64).to_bits());
            },
        );
        assert_eq!(f64::from_bits(cpu.vfp.d(2)), 1.25);
        assert_eq!(f32::from_bits(cpu.vfp.s(0)), -3.5);
    }

    #[test]
    fn vfp_half_precision_conversions() {
        // Half 0x3e00 = 1.5; 0x4200 = 3.0.
        let (cpu, _) = run_vfp(
            &[
                0xeeb2_0a60, // vcvtb.f32.f16 s0, s1 (bottom half)
                0xeef2_0ac1, // vcvtt.f32.f16 s1, s2 (top half)
                0xeeb3_1a61, // vcvtb.f16.f32 s2, s3 (bottom)
                0xeef3_1ac2, // vcvtt.f16.f32 s3, s4 (top)
                0xeeb2_4b62, // vcvtb.f64.f16 d4, s5
                0xeef3_2b45, // vcvtb.f16.f64 s5, d5
            ],
            6,
            0x13,
            |cpu| {
                cpu.vfp.set_s(1, 0x0000_3e00); // bottom = 1.5
                cpu.vfp.set_s(2, 0x4200_0000); // top = 3.0
                cpu.vfp.set_s(3, 1.5f32.to_bits());
                cpu.vfp.set_s(4, 2.0f32.to_bits());
                cpu.vfp.set_s(5, 0x0000_3e00); // bottom = 1.5
                cpu.vfp.set_d(5, 2.0f64.to_bits());
            },
        );
        assert_eq!(f32::from_bits(cpu.vfp.s(0)), 1.5);
        assert_eq!(f32::from_bits(cpu.vfp.s(1)), 3.0);
        assert_eq!(cpu.vfp.s(2) & 0xffff, 0x3e00);
        assert_eq!(cpu.vfp.s(3) >> 16, 0x4000); // 2.0 in top half
        assert_eq!(f64::from_bits(cpu.vfp.d(4)), 1.5);
        assert_eq!(cpu.vfp.s(5) & 0xffff, 0x4000); // 2.0 bottom half
    }

    #[test]
    fn neon_reports_clean_undefined_trap() {
        // Unconditional-space NEON: vadd.i32 d0, d1, d2.
        let mut cpu = Cpu::new();
        cpu.cp15.write(1, 0, 0, 2, 0x00f0_0000);
        cpu.vfp.fpexc = crate::vfp::FPEXC_EN;
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xf221_0802]);
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.regs[PC], BASE);

        // Conditional-space NEON scalar move: vmov.32 d0[0], r0.
        cpu.vfp.d[0] = 0;
        mem.load_words(BASE, &[0xee00_0b10]);
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.regs[PC], BASE);
        assert_eq!(cpu.vfp.d(0), 0);
    }

    #[test]
    fn cp15_mcr_mrc_round_trip() {
        // MRC p15, 0, r9, c0, c0, 0 reads MIDR.
        let (cpu, _) = run(&[0xee10_9f10], 1, &[], 0x13);
        assert_eq!(cpu.regs[9], 0x411f_f001);

        // Write CONTEXTIDR then read it back.
        let (cpu, _) = run(
            &[
                0xe3a0_0034, // MOV r0, #0x34
                0xee0d_0f30, // MCR p15, 0, r0, c13, c0, 1
                0xee1d_2f30, // MRC p15, 0, r2, c13, c0, 1
            ],
            3,
            &[],
            0x13,
        );
        assert_eq!(cpu.regs[2], 0x34);
        assert_eq!(cpu.cp15.asid(), 0x34);

        // An unknown CP15 transfer is an Undefined instruction.
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xee7f_0f10]); // MRC p15, 0, r0, c15, c0, 0
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.regs[PC], BASE);
    }

    #[test]
    fn mode_banking_svc_from_svc_and_from_usr() {
        // SVC -> SVC: SP/LR are saved and restored from the same bank.
        let mut cpu = Cpu::new();
        cpu.regs[13] = 0x1000;
        cpu.regs[14] = 0x2000;
        cpu.regs[PC] = BASE;
        cpu.cpsr.i = false;
        cpu.take_exception(Exception::Svc);
        assert_eq!(cpu.mode(), SVC_MODE);
        assert_eq!(cpu.regs[13], 0x1000);
        assert_eq!(cpu.regs[LR], BASE + 4);
        assert_eq!(cpu.regs[PC], 0x08);
        assert!(cpu.cpsr.i);
        assert_eq!(cpu.spsr(), Some(0x13));

        // USR -> SVC: the user SP/LR are banked, SVC gets its own.
        let mut cpu = Cpu::new();
        cpu.change_mode(USR_MODE);
        cpu.regs[13] = 0x3000;
        cpu.regs[14] = 0x4000;
        cpu.regs[PC] = BASE;
        cpu.change_mode(SVC_MODE);
        cpu.regs[13] = 0x5000;
        cpu.regs[14] = 0x6000;
        cpu.change_mode(USR_MODE);
        cpu.regs[PC] = BASE + 0x20;
        cpu.take_exception(Exception::Svc);
        assert_eq!(cpu.mode(), SVC_MODE);
        assert_eq!(cpu.regs[13], 0x5000); // SVC bank
        assert_eq!(cpu.regs[LR], BASE + 0x24); // SVC LR overwritten
        cpu.change_mode(USR_MODE);
        assert_eq!(cpu.regs[13], 0x3000); // USR bank preserved
        assert_eq!(cpu.regs[14], 0x4000);
    }

    #[test]
    fn fiq_banks_r8_to_r12() {
        let mut cpu = Cpu::new();
        cpu.change_mode(FIQ_MODE);
        for (i, reg) in cpu.regs.iter_mut().enumerate().take(13).skip(8) {
            *reg = 0x100 + i as u32;
        }
        cpu.change_mode(SVC_MODE);
        for (i, reg) in cpu.regs.iter_mut().enumerate().take(13).skip(8) {
            assert_eq!(*reg, 0); // the SVC bank was untouched
            *reg = 0x200 + i as u32;
        }
        cpu.change_mode(FIQ_MODE);
        for (i, reg) in cpu.regs.iter().enumerate().take(13).skip(8) {
            assert_eq!(*reg, 0x100 + i as u32); // restored FIQ bank
        }
        cpu.change_mode(SVC_MODE);
        for (i, reg) in cpu.regs.iter().enumerate().take(13).skip(8) {
            assert_eq!(*reg, 0x200 + i as u32);
        }
    }

    #[test]
    fn mrs_msr_cpsr_and_spsr() {
        // MSR CPSR_c, r0 with r0 = SVC|I|F, then MRS r1, CPSR.
        let (cpu, _) = run(
            &[0xe121_f000, 0xe10f_1000],
            2,
            &[(0, 0x13 | 0x80 | 0x40)],
            0x13,
        );
        assert_eq!(cpu.regs[1], 0x13 | 0x80 | 0x40);

        // MRS r0, SPSR then MSR SPSR_f, r1 in SVC mode.
        let mut cpu = Cpu::new();
        cpu.set_spsr(0xa000_0013);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(
            BASE,
            &[
                0xe14f_0000, // MRS r0, SPSR
                0xe168_f000, // MSR SPSR_f, r0 (mask = 8)
            ],
        );
        cpu.set_pc(BASE);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[0], 0xa000_0013);
        cpu.regs[0] = 0x4000_0000 | 0xa000_0013;
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.spsr(), Some(0xe000_0013));
    }

    #[test]
    fn irq_entry_and_subs_pc_lr_return() {
        let mut cpu = Cpu::new();
        cpu.regs[PC] = BASE;
        cpu.cpsr.t = false;
        cpu.vbar = 0x8000;
        cpu.take_irq();
        assert_eq!(cpu.mode(), IRQ_MODE);
        assert_eq!(cpu.regs[LR], BASE + 4);
        assert_eq!(cpu.regs[PC], 0x8018);
        assert!(cpu.cpsr.i);
        assert_eq!(cpu.spsr(), Some(0x13));

        // Simulate the handler returning with SUBS PC, LR, #4.
        let mut mem = Memory::<0x10000>::new();
        mem.load_words(0x8018, &[0xe25e_f004]); // SUBS PC, LR, #4
        cpu.regs[PC] = 0x8018;
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.mode(), SVC_MODE);
        assert_eq!(cpu.regs[PC], BASE);
    }

    #[test]
    fn swp_swpb_exchange() {
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        cpu.regs[0] = 0x200; // address
        cpu.regs[1] = 0x1122_3344; // new value
        let mut mem = Memory::<0x1000>::new();
        mem.write_u32(0x200, 0xdead_beef).unwrap();
        // SWP r2, r1, [r0]: Rd=r2, Rm=r1, Rn=r0.
        mem.load_words(BASE, &[0xe100_2091]);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[2], 0xdead_beef);
        assert_eq!(mem.read_u32(0x200).unwrap(), 0x1122_3344);

        // SWPB r3, r1, [r0] (byte swap; the low byte of r1 is 0x44).
        mem.write_u8(0x200, 0xaa).unwrap();
        cpu.set_pc(BASE);
        cpu.regs[0] = 0x200;
        cpu.regs[3] = 0;
        mem.load_words(BASE, &[0xe140_3091]);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[3], 0xaa);
        assert_eq!(mem.read_u8(0x200).unwrap(), 0x44);
    }

    #[test]
    fn exclusive_load_store_family() {
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        cpu.regs[0] = 0x200;
        let mut mem = Memory::<0x1000>::new();
        mem.write_u32(0x200, 0xcafe_f00d).unwrap();
        mem.load_words(
            BASE,
            &[
                0xe190_1f9f, // LDREX r1, [r0]
                0xe180_2f91, // STREX r2, r1, [r0]  (Rt=r1, Rd=r2)
            ],
        );
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[1], 0xcafe_f00d);
        cpu.regs[3] = 0x55aa_55aa;
        cpu.regs[2] = 0xdead; // overwritten by success code
                              // STREX r2, r3, [r0] = 0xe180_2f93
        mem.load_words(BASE + 4, &[0xe180_2f93]);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[2], 0);
        assert_eq!(mem.read_u32(0x200).unwrap(), 0x55aa_55aa);

        // LDREXB/STREXB.
        mem.write_u8(0x200, 0x7f).unwrap();
        mem.load_words(BASE + 8, &[0xe1d0_1f9f, 0xe1c0_2f93]);
        cpu.set_pc(BASE + 8);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[1], 0x7f);
        cpu.regs[3] = 0x1234_56ff;
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[2], 0);
        assert_eq!(mem.read_u8(0x200).unwrap(), 0xff);
    }

    #[test]
    fn qadd_qsub_and_sticky_q() {
        let (cpu, _) = run(
            &[
                0xe102_0051, // QADD r0, r1, r2  (r1 + r2; Rd=0, Rn=2, Rm=1)
                0xe122_0051, // QSUB r0, r1, r2
            ],
            2,
            &[(1, 1), (2, 0x7fff_ffff)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0x7fff_fffe); // 0x7fffffff - 1 after QADD saturated
        assert!(cpu.cpsr.q);

        // QADD overflow saturates to 0x7fffffff.
        let (cpu, _) = run(&[0xe102_0051], 1, &[(1, 1), (2, 0x7fff_ffff)], 0x13);
        assert_eq!(cpu.regs[0], 0x7fff_ffff);
        assert!(cpu.cpsr.q);
    }

    #[test]
    fn ssat_usat_and_16bit_variants() {
        let (cpu, _) = run(
            &[
                0xe6af_0011, // SSAT r0, #16, r1
                0xe6f0_0011, // USAT r0, #16, r1
                0xe6a7_0f31, // SSAT16 r0, #8, r1
                0xe6ea_0f31, // USAT16 r0, #10, r1
            ],
            4,
            &[(1, 0x0001_8000)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0x0001_0000); // USAT16: low 0x8000 -> 0; high 1 -> 1
        assert!(cpu.cpsr.q);

        // SSAT r0, #8, r1 with r1 = 1000 saturates to 127.
        let (cpu, _) = run(&[0xe6a7_0011], 1, &[(1, 1000)], 0x13);
        assert_eq!(cpu.regs[0], 127);
        assert!(cpu.cpsr.q);
    }

    #[test]
    fn smlad_family_and_sel_rbit_pld() {
        // SMLAD r0, r1, r2, r3 = 0xe700_3211: 1*2 + 1*2 + 3 = 7.
        let (cpu, _) = run(
            &[0xe700_3211],
            1,
            &[(1, 0x0001_0001), (2, 0x0002_0002), (3, 3)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 7);

        // SMLALD r4, r5, r1, r2: RdLo=r4, RdHi=r5.
        let (cpu, _) = run(
            &[0xe745_4211],
            1,
            &[(1, 0x0001_0001), (2, 0x0002_0002)],
            0x13,
        );
        assert_eq!((cpu.regs[4], cpu.regs[5]), (4, 0));

        // SEL with GE = 0b0101 selects r1 for bytes 0 and 2.
        let mut cpu = Cpu::new();
        cpu.cpsr.ge = 0b0101;
        cpu.set_pc(BASE);
        cpu.regs[1] = 0xaaaa_aaaa;
        cpu.regs[2] = 0x5555_5555;
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xe681_0fb2]);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[0], 0x55aa_55aa);

        // RBIT and PLD (PLD is a no-op that must not fault).
        let (cpu, _) = run(
            &[0xe6ff_0f31, 0xf5d0_f010, 0xf7d0_f101],
            3,
            &[(1, 0x0000_0001), (0, 0x200)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0x8000_0000);
    }

    #[test]
    fn smmul_family_and_rounding() {
        // SMMUL r0, r1, r2 = 0xe750_f211.
        let (cpu, _) = run(
            &[0xe750_f211],
            1,
            &[(1, 0x4000_0000), (2, 0x4000_0000)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0x1000_0000);

        // SMMULR r0, r1, r2 = 0xe750_f231: (-1 * 2 + 0x80000000) >> 32 = 0.
        let (cpu, _) = run(&[0xe750_f231], 1, &[(1, 0xffff_ffff), (2, 2)], 0x13);
        assert_eq!(cpu.regs[0], 0);

        // SMMLA r2, r0, r3, r4 = 0xe752_4310: 1 + high32(2^30 * 2^30).
        let (cpu, _) = run(
            &[0xe752_4310],
            1,
            &[(0, 0x4000_0000), (3, 0x4000_0000), (4, 1)],
            0x13,
        );
        assert_eq!(cpu.regs[2], 0x1000_0001);

        // SMMLS r2, r0, r3, r4 = 0xe752_43d0: 1 - high32(2^30 * 2^30).
        let (cpu, _) = run(
            &[0xe752_43d0],
            1,
            &[(0, 0x4000_0000), (3, 0x4000_0000), (4, 1)],
            0x13,
        );
        assert_eq!(cpu.regs[2], 0xf000_0001);
    }

    #[test]
    fn bkpt_traps_without_advancing() {
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xe121_2374]);
        assert_eq!(cpu.step(&mut mem), Err(Trap::Breakpoint));
        assert_eq!(cpu.regs[PC], BASE);
    }

    #[test]
    fn zero_word_is_a_nop_like_the_js_core() {
        let (cpu, _) = run(&[0], 1, &[], 0x13);
        assert_eq!(cpu.regs[PC], BASE + 4);
    }

    #[test]
    fn fetch_abort_is_reported() {
        let mut cpu = Cpu::new();
        cpu.set_pc(0x8000); // outside the 0x1000-byte memory
        let mut mem = Memory::<0x1000>::new();
        assert_eq!(cpu.step(&mut mem), Err(Trap::PrefetchAbort));
        assert_eq!(cpu.regs[PC], 0x8000);
    }

    #[test]
    fn cps_enables_disables_and_switches_mode() {
        // cpsid i
        let (cpu, _) = run(&[0xf10c_0080], 1, &[], 0x13);
        assert!(cpu.cpsr.i);
        // cpsie i
        let (cpu, _) = run(&[0xf108_0080], 1, &[], 0x93);
        assert!(!cpu.cpsr.i);
        // cpsid aif sets I and F
        let (cpu, _) = run(&[0xf10c_01c0], 1, &[], 0x13);
        assert!(cpu.cpsr.i && cpu.cpsr.f);
        // cps #0x1f switches to System mode
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xf102_001f]);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.mode(), super::SYS_MODE);
    }

    #[test]
    fn barrier_hints_are_no_ops() {
        let (cpu, _) = run(
            &[0xf57f_f04f, 0xf57f_f05f, 0xf57f_f06f], // dsb, dmb, isb
            3,
            &[],
            0x13,
        );
        assert_eq!(cpu.regs[PC], BASE + 12);
    }

    #[test]
    fn ldrt_strt_post_index_and_user_access() {
        let (cpu, mut mem) = run(
            &[
                0xe4b1_0004, // LDRT r0, [r1], #4
                0xe4a1_2004, // STRT r2, [r1], #4
                0xe4f1_3001, // LDRBT r3, [r1], #1
                0xe4e1_4001, // STRBT r4, [r1], #1
            ],
            4,
            &[(1, 0x200), (2, 0x1122_3344), (4, 0xaa)],
            0x13,
        );
        // First load reads 0 at 0x200, then stores 0x11223344 at 0x204.
        assert_eq!(cpu.regs[0], 0);
        assert_eq!(cpu.regs[1], 0x20a);
        assert_eq!(cpu.regs[3], 0); // LDRBT reads the zero byte at 0x208
        assert_eq!(cpu.regs[4], 0xaa);
        assert_eq!(mem.read_u32(0x204).unwrap(), 0x1122_3344);
        assert_eq!(mem.read_u8(0x209).unwrap(), 0xaa);
    }

    #[test]
    fn uxtab_uxtah_accumulate() {
        let (cpu, _) = run(
            &[
                0xe6e1_0072, // UXTAB r0, r1, r2
                0xe6f4_3075, // UXTAH r3, r4, r5
            ],
            2,
            &[(1, 0x100), (2, 0x1234_80ff), (4, 0x1000), (5, 0xabcd_8001)],
            0x13,
        );
        assert_eq!(cpu.regs[0], 0x1ff); // 0x100 + 0xff
        assert_eq!(cpu.regs[3], 0x9001); // 0x1000 + 0x8001
    }

    #[test]
    fn ldm_user_and_stm_user_bank_r13_r14() {
        // Seed the user bank by switching through USR mode.
        let mut cpu = Cpu::new();
        cpu.change_mode(super::USR_MODE);
        cpu.regs[13] = 0u32; // user SP to be overwritten by LDM
        cpu.regs[14] = 0;
        cpu.change_mode(super::SVC_MODE);

        let mut mem = Memory::<0x1000>::new();
        mem.write_u32(0x200, 0x1111).unwrap();
        mem.write_u32(0x204, 0x2222).unwrap();
        cpu.regs[0] = 0x200;
        cpu.set_pc(BASE);
        mem.load_words(BASE, &[0xe8d0_6000]); // LDM r0, {r13, r14}^
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[13], 0); // SVC SP untouched
        assert_eq!(cpu.regs[14], 0);
        cpu.change_mode(super::USR_MODE);
        assert_eq!(cpu.regs[13], 0x1111);
        assert_eq!(cpu.regs[14], 0x2222);

        // STM (user) stores the user bank again.
        cpu.change_mode(super::SVC_MODE);
        cpu.regs[0] = 0x300;
        cpu.set_pc(BASE);
        mem.load_words(BASE, &[0xe8c0_6000]); // STM r0, {r13, r14}^
        cpu.step(&mut mem).unwrap();
        assert_eq!(mem.read_u32(0x300).unwrap(), 0x1111);
        assert_eq!(mem.read_u32(0x304).unwrap(), 0x2222);
    }

    #[test]
    fn ldm_exception_return_restores_cpsr() {
        let mut cpu = Cpu::new();
        cpu.change_mode(super::IRQ_MODE);
        cpu.set_spsr(0xa000_0013); // N, C, SVC
        cpu.regs[0] = 0x200;
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.write_u32(0x200, 0x1234).unwrap();
        mem.write_u32(0x204, BASE + 0x40).unwrap();
        mem.load_words(BASE, &[0xe8d0_8002]); // LDMIA r0, {r1, pc}^
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.mode(), super::SVC_MODE);
        assert_eq!(cpu.regs[1], 0x1234);
        assert_eq!(cpu.regs[PC], BASE + 0x40);
        assert!(cpu.cpsr.n && cpu.cpsr.c);
    }

    #[test]
    fn translation_off_is_identity_and_on_uses_sections() {
        // Off: an ordinary load from a low address.
        let (cpu, _) = run(&[0xe591_0000], 1, &[(1, 0x200)], 0x13);
        assert_eq!(cpu.regs[0], 0);

        // On: map virtual 0x0010_0000 -> physical 0x0000_0000 with a 1 MiB
        // section descriptor (domain 0 in manager mode).
        let mut cpu = Cpu::new();
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x10000>::new();
        mem.write_u32(0x4000, 0x0000_0002).unwrap(); // section @ 0 (identity)
        mem.write_u32(0x4000 + 4, 0x0000_0002).unwrap(); // section @ 1 MiB
        mem.write_u32(0x0000_0000, 0xdead_beef).unwrap();
        cpu.cp15.write(2, 0, 0, 0, 0x4000); // TTBR0
        cpu.cp15.write(3, 0, 0, 0, 0xffff_ffff); // DACR: all manager
        cpu.cp15.write(1, 0, 0, 0, 1); // SCTLR.M
        assert!(cpu.cp15.translation_enabled());

        // LDR r0, [r1] with r1 = virtual 0x0010_0000.
        cpu.regs[1] = 0x0010_0000;
        mem.load_words(BASE, &[0xe591_0000]);
        cpu.step(&mut mem).unwrap();
        assert_eq!(cpu.regs[0], 0xdead_beef);

        // An unmapped 1 MiB section faults as a data abort.
        cpu.regs[1] = 0x0020_0000;
        cpu.set_pc(BASE);
        cpu.regs[0] = 0;
        mem.load_words(BASE, &[0xe591_0000]);
        assert_eq!(cpu.step(&mut mem), Err(Trap::DataAbort));
        assert_eq!(cpu.cp15.dfar(), 0x0020_0000);
    }

    #[test]
    fn ldrd_strd_immediate_and_register_forms() {
        let (cpu, mut mem) = run(
            &[
                0xe1c2_40f8, // STRD r4, r5, [r2, #8]
                0xe1c2_00d8, // LDRD r0, r1, [r2, #8]
                0xe182_00f3, // STRD r0, r1, [r2, r3]
                0xe182_00d3, // LDRD r0, r1, [r2, r3]
            ],
            4,
            &[(2, 0x200), (3, 4), (4, 0x1122_3344), (5, 0x5566_7788)],
            0x13,
        );
        assert_eq!((cpu.regs[0], cpu.regs[1]), (0x1122_3344, 0x5566_7788));
        assert_eq!(mem.read_u32(0x208).unwrap(), 0x5566_7788);
        assert_eq!(mem.read_u32(0x204).unwrap(), 0x1122_3344);
    }

    #[test]
    fn exception_vector_uses_cp15_high_vectors() {
        let mut cpu = Cpu::new();
        cpu.regs[PC] = BASE;
        // SCTLR.V = 1 selects the high vector page.
        assert!(cpu.cp15.write(1, 0, 0, 0, 1 << 13));
        assert_eq!(cpu.cp15.vector_base(), 0xffff_0000);
        cpu.take_irq();
        assert_eq!(cpu.regs[PC], 0xffff_0018);
    }

    #[test]
    fn vfp_invalid_encoding_traps_cleanly() {
        // VFP data-processing with bit4 clear but an unallocated "other DP"
        // sub-opcode (opc2 = 6, VRINT-like on ARMv8) must be Undefined.
        let mut cpu = Cpu::new();
        cpu.cp15.write(1, 0, 0, 2, 0x00f0_0000);
        cpu.vfp.fpexc = crate::vfp::FPEXC_EN;
        cpu.set_pc(BASE);
        let mut mem = Memory::<0x1000>::new();
        mem.load_words(BASE, &[0xeeb6_0ae0]);
        assert_eq!(cpu.step(&mut mem), Err(Trap::Undefined));
        assert_eq!(cpu.regs[PC], BASE);
    }

    #[test]
    fn vfp_sqrt_rounding_accuracy() {
        // sqrt(2) in f32 and f64 plus very large/small normals.
        let (cpu, _) = run_vfp(&[0xeeb1_0ae0], 1, 0x13, |cpu| {
            cpu.vfp.set_s(1, 2.0f32.to_bits());
        });
        assert_eq!(cpu.vfp.s(0), 0x3fb5_04f3);
        let (cpu, _) = run_vfp(&[0xeeb1_0bc1], 1, 0x13, |cpu| {
            cpu.vfp.set_d(1, 2.0f64.to_bits());
        });
        assert_eq!(cpu.vfp.d(0), 0x3ff6_a09e_667f_3bcd);

        let (cpu, _) = run_vfp(&[0xeeb1_0bc1, 0xeeb1_1bc2], 2, 0x13, |cpu| {
            cpu.vfp.set_d(1, 1.0e300f64.to_bits());
            cpu.vfp.set_d(2, 1.0e-300f64.to_bits());
        });
        assert_eq!(cpu.vfp.d(0), 1.0e150f64.to_bits());
        assert_eq!(cpu.vfp.d(1), 1.0e-150f64.to_bits());
    }
}
