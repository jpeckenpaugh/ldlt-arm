/*!
 * CP15 system control coprocessor and short-descriptor MMU.
 *
 * This is a `no_std` port of the JS oracle in `js/armv7-cp15.js` and
 * `js/armv7-mmu.js`, scoped to what the Linux 3.10 VExpress boot actually
 * uses: first-level sections and small pages reached through a coarse
 * page table (second-level formats 2 and 3).
 *
 * Design rules (matching the rest of `arm-core`):
 *
 * - No panics on guest input.  Unknown CP15 reads return `None`; unknown
 *   writes return `false`; unsupported translations become an MMU fault.
 * - Faults are values ([`MmuFault`]), never host exceptions.  Like JS, a
 *   fault mirrors `DFAR`/`IFAR` and `DFSR`/`IFSR` before returning.
 * - No allocation, no clock, no globals; deterministic.
 *
 * Deliberate deviations from the JS oracle
 * ----------------------------------------
 *
 * - **Supersections and large pages** are not modelled.  JS throws a
 *   host-fatal exception; to satisfy the "never panic on guest input" rule
 *   this module returns a translation fault instead
 *   ([`TRANS_FAULT_SECTION`] / [`TRANS_FAULT_PAGE`]).  Linux 3.10 VExpress
 *   does not use either.
 * - **`TTBCR.N != 0`** (split TTBR0/TTBR1 address space) is not modelled.
 *   JS throws from the `TTBCR` write.  Here the write is accepted and any
 *   translation with `N != 0` returns a translation fault.
 * - **`SCTLR.A`** (alignment check) is recorded but not enforced.  JS throws
 *   `"Check unaligned access!"` from the `SCTLR` write; alignment faults are
 *   the CPU layer's concern here, so translation never rejects an unaligned
 *   address.
 * - **Invalid second-level descriptors** are reported as a translation fault
 *   before any permission check.  JS reads the (zero) descriptor, runs the
 *   AP check first, and therefore reports a *permission* fault for an invalid
 *   entry in a client domain.  ARM/qemu report a translation fault; this
 *   module follows ARM.  The domain check still happens first, so domain
 *   faults keep their architectural priority.
 * - **`ID_ISAR0`** reads the same value JS exposes (JS registers
 *   `ID_MMFR0`'s value under `ID_ISAR0` by mistake).
 * - **`XN`/`TEX`/cache attributes** are ignored, matching JS; translation
 *   only checks domains and AP.
 */

#![forbid(unsafe_code)]

use crate::bus::Bus;

/// Fault status: first-level translation fault (`DFSR[3:0] = 0b00101`).
pub const TRANS_FAULT_SECTION: u32 = 5;
/// Fault status: second-level translation fault (`0b00111`).
pub const TRANS_FAULT_PAGE: u32 = 7;
/// Fault status: section domain fault (`0b01001`).
pub const DOMAIN_FAULT_SECTION: u32 = 9;
/// Fault status: page domain fault (`0b01011`).
pub const DOMAIN_FAULT_PAGE: u32 = 0xb;
/// Fault status: section permission fault (`0b01101`).
pub const PERMISSION_FAULT_SECTION: u32 = 0xd;
/// Fault status: page permission fault (`0b01111`).
pub const PERMISSION_FAULT_PAGE: u32 = 0xf;

// Read-only identification registers (values from `js/armv7-cp15.js`).
const MIDR: u32 = 0x411f_f001;
const CTR: u32 = 0x8000_4000;
const ID_PFR0: u32 = 0x0000_0001;
const ID_PFR1: u32 = 0;
const ID_DFR0: u32 = 0;
const ID_AFR0: u32 = 0;
const ID_MMFR0: u32 = 0x0001_0003;
const ID_MMFR1: u32 = 0x4000_0000;
const ID_MMFR2: u32 = 0;
const ID_MMFR3: u32 = 0;
const ID_ISAR0: u32 = ID_MMFR0;
const ID_ISAR1: u32 = 0;
const ID_ISAR2: u32 = 0;
const ID_ISAR3: u32 = 0;
const ID_ISAR4: u32 = 0;
const ID_ISAR5: u32 = 0;
const CCSIDR: u32 = 0xf000_0008;
const CLIDR: u32 = 0;

/// The kind of access a translation is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// A guest-visible MMU fault.
///
/// `status` is the raw fault-status code (one of the `*_FAULT_*` constants);
/// the `WnR` bit is *not* folded into it (it is applied to `DFSR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MmuFault {
    /// The faulting virtual address.
    pub address: u32,
    /// The raw `DFSR`/`IFSR` status code.
    pub status: u32,
    /// True for a data write fault (`DFSR.WnR`).
    pub write: bool,
    /// True when the fault came from an instruction fetch.
    pub instruction: bool,
}

/// CP15 register file plus short-descriptor MMU state.
#[derive(Debug, Clone)]
pub struct Cp15 {
    // Writable registers.
    csselr: u32,
    sctlr: u32,
    cpacr: u32,
    ttbr0: u32,
    ttbr1: u32,
    ttbcr: u32,
    dacr: u32,
    dfsr: u32,
    ifsr: u32,
    dfar: u32,
    ifar: u32,
    prrr: u32,
    nmrr: u32,
    contextidr: u32,
    tpidrurw: u32,
    tpidruro: u32,
    // Translation state derived on register writes.
    baseaddr0: u32,
    #[allow(dead_code)] // Retained for a future TTBCR.N > 0 implementation.
    baseaddr1: u32,
    width: u8,
    domains: [u8; 16],
    enabled: bool,
    vector_base: u32,
    alignment_check: bool,
    asid: u8,
}

impl Default for Cp15 {
    fn default() -> Self {
        Self::new()
    }
}

impl Cp15 {
    /// Reset state, matching the JS constructor defaults.
    pub const fn new() -> Self {
        Self {
            csselr: 0,
            // JS starts with SCTLR.U (bit 22) set; it is RAO/SBOP anyway.
            sctlr: 0x0040_0000,
            cpacr: 0,
            ttbr0: 0,
            ttbr1: 0,
            ttbcr: 0,
            dacr: 0,
            dfsr: 0,
            ifsr: 0,
            dfar: 0,
            ifar: 0,
            prrr: 0,
            nmrr: 0,
            contextidr: 0,
            tpidrurw: 0,
            tpidruro: 0,
            baseaddr0: 0,
            baseaddr1: 0,
            width: 0,
            domains: [0; 16],
            enabled: false,
            vector_base: 0,
            alignment_check: false,
            asid: 0,
        }
    }

    /// Read a CP15 register.  `None` means the caller should trap.
    pub fn read(&self, crn: u8, opc1: u8, crm: u8, opc2: u8) -> Option<u32> {
        match (crn, opc1, crm, opc2) {
            // c0: identification / cache discovery.
            (0, 0, 0, 0) => Some(MIDR),
            (0, 0, 0, 1) => Some(CTR),
            (0, 0, 1, 0) => Some(ID_PFR0),
            (0, 0, 1, 1) => Some(ID_PFR1),
            (0, 0, 1, 2) => Some(ID_DFR0),
            (0, 0, 1, 3) => Some(ID_AFR0),
            (0, 0, 1, 4) => Some(ID_MMFR0),
            (0, 0, 1, 5) => Some(ID_MMFR1),
            (0, 0, 1, 6) => Some(ID_MMFR2),
            (0, 0, 1, 7) => Some(ID_MMFR3),
            (0, 0, 2, 0) => Some(ID_ISAR0),
            (0, 0, 2, 1) => Some(ID_ISAR1),
            (0, 0, 2, 2) => Some(ID_ISAR2),
            (0, 0, 2, 3) => Some(ID_ISAR3),
            (0, 0, 2, 4) => Some(ID_ISAR4),
            (0, 0, 2, 5) => Some(ID_ISAR5),
            (0, 1, 0, 0) => Some(CCSIDR),
            (0, 1, 0, 1) => Some(CLIDR),
            // c0: cache size selection.
            (0, 2, 0, 0) => Some(self.csselr),
            // c1: system control.
            (1, 0, 0, 0) => Some(self.sctlr),
            (1, 0, 0, 2) => Some(self.cpacr),
            // c2: translation table base.
            (2, 0, 0, 0) => Some(self.ttbr0),
            (2, 0, 0, 1) => Some(self.ttbr1),
            (2, 0, 0, 2) => Some(self.ttbcr),
            // c3: domain access control.
            (3, 0, 0, 0) => Some(self.dacr),
            // c5: fault status.
            (5, 0, 0, 0) => Some(self.dfsr),
            (5, 0, 0, 1) => Some(self.ifsr),
            // c6: fault address.
            (6, 0, 0, 0) => Some(self.dfar),
            (6, 0, 0, 2) => Some(self.ifar),
            // c10: memory remap.
            (10, 0, 2, 0) => Some(self.prrr),
            (10, 0, 2, 1) => Some(self.nmrr),
            // c13: process / thread identity.
            (13, 0, 0, 1) => Some(self.contextidr),
            (13, 0, 0, 2) => Some(self.tpidrurw),
            (13, 0, 0, 3) => Some(self.tpidruro),
            _ => None,
        }
    }

    /// Write a CP15 register.  `false` means the caller should trap.
    ///
    /// Cache and TLB maintenance (`c7`, `c8`) are accepted no-ops: there is
    /// no cache and no TLB to invalidate.
    pub fn write(&mut self, crn: u8, opc1: u8, crm: u8, opc2: u8, value: u32) -> bool {
        match (crn, opc1, crm, opc2) {
            (0, 2, 0, 0) => self.csselr = value,
            (1, 0, 0, 0) => self.write_sctlr(value),
            (1, 0, 0, 2) => self.cpacr = value,
            (2, 0, 0, 0) => self.write_ttbr0(value),
            (2, 0, 0, 1) => self.write_ttbr1(value),
            (2, 0, 0, 2) => self.write_ttbcr(value),
            (3, 0, 0, 0) => self.write_dacr(value),
            (5, 0, 0, 0) => self.dfsr = value,
            (5, 0, 0, 1) => self.ifsr = value,
            (6, 0, 0, 0) => self.dfar = value,
            (6, 0, 0, 2) => self.ifar = value,
            (10, 0, 2, 0) => self.prrr = value,
            (10, 0, 2, 1) => self.nmrr = value,
            (13, 0, 0, 1) => {
                self.contextidr = value;
                self.asid = (value & 0xff) as u8;
            }
            (13, 0, 0, 2) => self.tpidrurw = value,
            (13, 0, 0, 3) => self.tpidruro = value,
            // c7: cache / branch predictor / barrier maintenance.
            (7, 0, 5, 0)   // ICIALLU
            | (7, 0, 5, 1) // ICIMVAU
            | (7, 0, 5, 4) // ISB
            | (7, 0, 5, 6) // BPIALL
            | (7, 0, 5, 7) // BPIMVA
            | (7, 0, 10, 1) // DCCMVAC
            | (7, 0, 10, 4) // DSB
            | (7, 0, 10, 5) // DMB
            | (7, 0, 11, 1) // DCCMVAU
            | (7, 0, 14, 1) => {} // DCCIMVAC
            // c8: TLB maintenance.
            (8, 0, 5, 0)   // ITLBIALL
            | (8, 0, 5, 1) // ITLBIMVA
            | (8, 0, 5, 2) // ITLBIASID
            | (8, 0, 6, 0) // DTLBIALL
            | (8, 0, 6, 1) // DTLBIMVA
            | (8, 0, 6, 2) // DTLBIASID
            | (8, 0, 7, 0) // UTLBIALL
            | (8, 0, 7, 1) // UTLBIMVA
            | (8, 0, 7, 2) => {} // UTLBIASID
            _ => return false,
        }
        true
    }

    fn write_sctlr(&mut self, value: u32) {
        self.enabled = value & 1 != 0;
        // JS only recomputes the vector base when VE is clear.
        if value & (1 << 24) == 0 {
            self.vector_base = if value & (1 << 13) != 0 {
                0xffff_0000
            } else {
                0
            };
        }
        self.alignment_check = value & 2 != 0;
        // U (bit 22) is RAO/SBOP and always reads as one.
        self.sctlr = value | (1 << 22);
    }

    fn write_ttbr0(&mut self, value: u32) {
        self.ttbr0 = value;
        self.baseaddr0 = ttbr0_base(value, self.width);
    }

    fn write_ttbr1(&mut self, value: u32) {
        self.ttbr1 = value;
        self.baseaddr1 = value & !0x3fff;
    }

    fn write_ttbcr(&mut self, value: u32) {
        self.ttbcr = value;
        self.width = (value & 0x7) as u8;
        // JS recomputes the TTBR0 base with the new alignment.
        self.baseaddr0 = ttbr0_base(self.ttbr0, self.width);
        // N > 0 is accepted but unsupported; translation faults (see walk).
    }

    fn write_dacr(&mut self, value: u32) {
        self.dacr = value;
        for (i, domain) in self.domains.iter_mut().enumerate() {
            *domain = ((value >> (2 * i)) & 0x3) as u8;
        }
    }

    /// True when `SCTLR.M` enabled translation.
    pub fn translation_enabled(&self) -> bool {
        self.enabled
    }

    /// Current CPACR value (`c1, c0, 2`).
    pub fn cpacr(&self) -> u32 {
        self.cpacr
    }

    /// Whether access to `coproc` is permitted in the current mode.
    ///
    /// Each CP10/CP11 field in CPACR is two bits: `00` denies access,
    /// `01` permits privileged modes only, `11` permits all modes, and `10`
    /// is reserved/denied.  The VFP layer calls this before executing any
    /// CP10/CP11 instruction so the kernel's lazy VFP trap path works.
    pub fn coprocessor_access(&self, coproc: u8, privileged: bool) -> bool {
        if !(10..=11).contains(&coproc) {
            return false;
        }
        let shift = 20 + 2 * (u32::from(coproc) - 10);
        match (self.cpacr >> shift) & 3 {
            1 => privileged,
            3 => true,
            _ => false,
        }
    }

    /// Interrupt vector base controlled by `SCTLR.V` / `SCTLR.VE`.
    ///
    /// Matches JS: the base moves to `0xffff_0000` for `V=1` only while
    /// `VE=0`, and keeps its last value when `VE=1`.
    pub fn vector_base(&self) -> u32 {
        self.vector_base
    }

    pub fn dfsr(&self) -> u32 {
        self.dfsr
    }

    pub fn dfar(&self) -> u32 {
        self.dfar
    }

    pub fn ifsr(&self) -> u32 {
        self.ifsr
    }

    pub fn ifar(&self) -> u32 {
        self.ifar
    }

    /// True when `SCTLR.A` is set.  The CPU layer, not translation, enforces
    /// it.
    pub fn alignment_check(&self) -> bool {
        self.alignment_check
    }

    /// The ASID last written to `CONTEXTIDR[7:0]`.
    pub fn asid(&self) -> u8 {
        self.asid
    }

    /// ARM mode helper: every mode except USR is privileged.
    pub fn is_privileged(mode: u32) -> bool {
        mode & 0x1f != 0x10
    }

    /// Translate `vaddr` according to the current tables and descriptors.
    ///
    /// Returns the physical address, or an [`MmuFault`] after recording the
    /// fault in `DFAR`/`DFSR` (mirrored to `IFAR`/`IFSR`, matching JS).
    /// Successful translations leave prior fault registers untouched.
    pub fn translate<B: crate::bus::Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        vaddr: u32,
        access: Access,
        privileged: bool,
    ) -> Result<u32, MmuFault> {
        let write = matches!(access, Access::Write);
        let instruction = matches!(access, Access::Execute);
        if !self.enabled {
            return Ok(vaddr);
        }
        match self.walk(bus, vaddr, write, privileged) {
            Ok(paddr) => Ok(paddr),
            Err(status) => Err(self.record_fault(vaddr, status, write, instruction)),
        }
    }

    /// Domain field check.  `Ok(true)` means AP still has to be checked,
    /// `Ok(false)` means manager access (AP skipped), `Err(status)` is a
    /// domain fault.
    fn domain_check(&self, table1: u32, fault: u32) -> Result<bool, u32> {
        match self.domains[((table1 >> 5) & 0xf) as usize] {
            0 | 2 => Err(fault), // 00 none; 10 reserved -> treated as none
            1 => Ok(true),       // client: check AP
            _ => Ok(false),      // manager: skip AP
        }
    }

    /// The page-table walk.  Returns the raw fault-status code on failure so
    /// the caller can record it once.
    fn walk<B: Bus + ?Sized>(
        &self,
        bus: &mut B,
        vaddr: u32,
        write: bool,
        privileged: bool,
    ) -> Result<u32, u32> {
        if self.width != 0 {
            // TTBCR.N > 0 split address space is unsupported.
            return Err(TRANS_FAULT_SECTION);
        }

        let ptaddr1 = self.baseaddr0.wrapping_add(((vaddr >> 20) & 0xfff) << 2);
        let table1 = bus.read_u32(ptaddr1).map_err(|_| TRANS_FAULT_SECTION)?;

        match table1 & 0x3 {
            // 0: invalid; 3: reserved.  Both are first-level translation
            // faults (JS: format 0 and 3).
            0 | 3 => Err(TRANS_FAULT_SECTION),
            2 => {
                // Bit 18 selects a supersection; not modelled.
                if (table1 >> 18) & 1 != 0 {
                    return Err(TRANS_FAULT_SECTION);
                }
                if self.domain_check(table1, DOMAIN_FAULT_SECTION)? {
                    let ap2 = (table1 >> 15) & 1;
                    let ap10 = (table1 >> 10) & 0x3;
                    if !permitted(ap2, ap10, write, privileged) {
                        return Err(PERMISSION_FAULT_SECTION);
                    }
                }
                Ok((table1 & 0xfff0_0000) | (vaddr & 0x000f_ffff))
            }
            // 1: coarse page table.
            _ => {
                // Domain faults take priority over second-level faults.
                let check_ap = self.domain_check(table1, DOMAIN_FAULT_PAGE)?;
                let ptaddr2 = (table1 & 0xffff_fc00).wrapping_add(((vaddr >> 12) & 0xff) << 2);
                let table2 = bus.read_u32(ptaddr2).map_err(|_| TRANS_FAULT_PAGE)?;

                // Validate the descriptor before checking permissions.
                match table2 & 0x3 {
                    // Invalid, or a large page (not modelled).
                    0 | 1 => return Err(TRANS_FAULT_PAGE),
                    2 | 3 => {}
                    _ => return Err(TRANS_FAULT_PAGE),
                }
                if check_ap {
                    let ap2 = (table2 >> 9) & 1;
                    let ap10 = (table2 >> 4) & 0x3;
                    if !permitted(ap2, ap10, write, privileged) {
                        return Err(PERMISSION_FAULT_PAGE);
                    }
                }
                Ok((table2 & 0xffff_f000).wrapping_add(vaddr & 0xfff))
            }
        }
    }

    fn record_fault(
        &mut self,
        vaddr: u32,
        status: u32,
        write: bool,
        instruction: bool,
    ) -> MmuFault {
        // JS mirrors the data fault into the instruction registers.
        self.dfar = vaddr;
        self.ifar = vaddr;
        let dfsr = if write { 1 << 11 } else { 0 } | status;
        self.dfsr = dfsr;
        self.ifsr = dfsr;
        MmuFault {
            address: vaddr,
            status,
            write,
            instruction,
        }
    }
}

/// `TTBR0` base alignment: clear the low `14 - N` bits.
fn ttbr0_base(value: u32, width: u8) -> u32 {
    let bits = 14u32.saturating_sub(width as u32);
    let mask = if bits >= 32 { 0 } else { (1u32 << bits) - 1 };
    value & !mask
}

/// AP[2:0] permission check (AP[2] = `ap2`, AP[1:0] = `ap10`).
fn permitted(ap2: u32, ap10: u32, write: bool, privileged: bool) -> bool {
    if ap2 != 0 {
        // Privileged read-only variants.
        match ap10 {
            1 => privileged && !write, // privileged RO, user none
            2 | 3 => !write,           // privileged RO, user RO
            _ => false,                // AP=100 reserved -> fault
        }
    } else {
        match ap10 {
            0 => false,                   // no access
            1 => privileged,              // privileged RW, user none
            2 => !(write && !privileged), // privileged RW, user RO
            _ => true,                    // full access
        }
    }
}
