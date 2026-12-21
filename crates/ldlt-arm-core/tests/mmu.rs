//! Integration tests for the standalone CP15 / short-descriptor MMU module.
//!
//! The module is included with `#[path]` so it compiles before `lib.rs` wires
//! it in.  `crate::bus` inside `mmu.rs` resolves through the re-export below.

pub use ldlt_arm_core::bus;

#[path = "../src/mmu.rs"]
mod mmu;

use ldlt_arm_core::Memory;
use mmu::{
    Access, Cp15, MmuFault, DOMAIN_FAULT_SECTION, PERMISSION_FAULT_SECTION, TRANS_FAULT_PAGE,
    TRANS_FAULT_SECTION,
};

const L1: u32 = 0x4000; // 16 KiB aligned first-level table
const L2: u32 = 0x8000; // coarse second-level table

/// Enable the MMU with `SCTLR.M`.
fn enable(cp: &mut Cp15) {
    assert!(cp.write(1, 0, 0, 0, 1));
    assert!(cp.translation_enabled());
}

/// One 1 MiB section descriptor: `base | AP[2:0] << 10 | domain << 5 | 0b10`.
fn section(base: u32, ap: u32, domain: u32) -> u32 {
    base | (ap << 10) | (domain << 5) | 2
}

/// One 4 KiB small-page descriptor: `base | AP[2:0] << 4 | 0b10`.
fn small_page(base: u32, ap: u32) -> u32 {
    base | (ap << 4) | 2
}

fn set_l1(mem: &mut Memory<0x10000>, index: u32, descriptor: u32) {
    mem.load_words(L1 + index * 4, &[descriptor]);
}

#[test]
fn translation_disabled_is_identity() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(!cp.translation_enabled());

    // No page tables at all; translation must pass the address through.
    assert_eq!(
        cp.translate(&mut mem, 0x1234_5678, Access::Read, true),
        Ok(0x1234_5678)
    );
    assert_eq!(
        cp.translate(&mut mem, 0xdead_0000, Access::Write, false),
        Ok(0xdead_0000)
    );
    // Identity translation must not scribble on the fault registers.
    assert_eq!(cp.dfsr(), 0);
    assert_eq!(cp.dfar(), 0);
}

#[test]
fn section_mapping_full_access_client_domain() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1)); // TTBR0
    assert!(cp.write(3, 0, 0, 0, 0x1)); // domain 0: client
    enable(&mut cp);
    // 0x8000_0000 -> 0x2000_0000, AP=011 full access.
    set_l1(&mut mem, 0x800, section(0x2000_0000, 3, 0));

    for privileged in [true, false] {
        assert_eq!(
            cp.translate(&mut mem, 0x8000_0123, Access::Read, privileged),
            Ok(0x2000_0123)
        );
        assert_eq!(
            cp.translate(&mut mem, 0x8000_0123, Access::Write, privileged),
            Ok(0x2000_0123)
        );
        assert_eq!(
            cp.translate(&mut mem, 0x8000_f000, Access::Execute, privileged),
            Ok(0x2000_f000)
        );
    }
    // Prior fault registers stay clear on success.
    assert_eq!(cp.dfsr(), 0);
    assert_eq!(cp.dfar(), 0);
}

#[test]
fn small_page_via_coarse_table() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0x1)); // client
    enable(&mut cp);

    // 0x8000_0000 first-level entry is a coarse table at L2.
    set_l1(&mut mem, 0x800, L2 | 0x1);
    // Second-level index 1 (0x8000_1000..0x8000_1fff) -> 0x3000_0000.
    mem.load_words(L2 + 4, &[small_page(0x3000_0000, 3)]);

    assert_eq!(
        cp.translate(&mut mem, 0x8000_1123, Access::Read, true),
        Ok(0x3000_0123)
    );
    assert_eq!(
        cp.translate(&mut mem, 0x8000_1123, Access::Write, false),
        Ok(0x3000_0123)
    );
}

#[test]
fn single_page_via_coarse_table() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0x1));
    enable(&mut cp);

    set_l1(&mut mem, 0x800, L2 | 0x1);
    mem.load_words(L2, &[small_page(0x3000_0000, 3) | 0x1]); // format 3 small page
    assert_eq!(
        cp.translate(&mut mem, 0x8000_0abc, Access::Read, true),
        Ok(0x3000_0abc)
    );
}

#[test]
fn section_permission_fault_user_write_ap010() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0x1)); // client
    enable(&mut cp);
    // AP=010: privileged RW, user RO.
    set_l1(&mut mem, 0x800, section(0x2000_0000, 2, 0));

    let fault = cp
        .translate(&mut mem, 0x8000_0123, Access::Write, false)
        .unwrap_err();
    assert_eq!(
        fault,
        MmuFault {
            address: 0x8000_0123,
            status: PERMISSION_FAULT_SECTION,
            write: true,
            instruction: false,
        }
    );
    // Privileged write is allowed; user read is allowed.
    assert_eq!(
        cp.translate(&mut mem, 0x8000_0123, Access::Write, true),
        Ok(0x2000_0123)
    );
    assert_eq!(
        cp.translate(&mut mem, 0x8000_0123, Access::Read, false),
        Ok(0x2000_0123)
    );
}

#[test]
fn section_permission_fault_user_execute_ap001() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0x1)); // client
    enable(&mut cp);
    // AP=001: privileged RW, user no access.
    set_l1(&mut mem, 0x800, section(0x2000_0000, 1, 0));

    let fault = cp
        .translate(&mut mem, 0x8000_0004, Access::Execute, false)
        .unwrap_err();
    assert_eq!(fault.status, PERMISSION_FAULT_SECTION);
    assert!(fault.instruction);
    assert!(!fault.write);
    assert_eq!(
        cp.translate(&mut mem, 0x8000_0004, Access::Execute, true),
        Ok(0x2000_0004)
    );
}

#[test]
fn domain_fault_for_dacr_none() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    // DACR left at zero: every domain is "no access".
    enable(&mut cp);
    set_l1(&mut mem, 0x800, section(0x2000_0000, 3, 0));

    let fault = cp
        .translate(&mut mem, 0x8000_0123, Access::Read, true)
        .unwrap_err();
    assert_eq!(fault.status, DOMAIN_FAULT_SECTION);
    assert_eq!(cp.dfsr(), DOMAIN_FAULT_SECTION);
}

#[test]
fn domain_manager_skips_ap_checks() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0x3)); // domain 0: manager
    enable(&mut cp);
    // AP=000 would fault in a client domain.
    set_l1(&mut mem, 0x800, section(0x2000_0000, 0, 0));
    assert_eq!(
        cp.translate(&mut mem, 0x8000_0000, Access::Write, false),
        Ok(0x2000_0000)
    );
}

#[test]
fn translation_fault_unmapped_section() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0x1));
    enable(&mut cp);
    // L1 entry 0x900 (0x9000_0000) is zero: invalid.
    let vaddr = 0x9000_1234;
    let fault = cp
        .translate(&mut mem, vaddr, Access::Read, true)
        .unwrap_err();
    assert_eq!(fault.status, TRANS_FAULT_SECTION);
    assert_eq!(fault.address, vaddr);
}

#[test]
fn translation_fault_invalid_second_level() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0x1)); // client domain
    enable(&mut cp);
    set_l1(&mut mem, 0x800, L2 | 0x1);
    // L2 entry 2 (0x8000_2000) is zero: invalid, so a translation fault is
    // reported before any AP check (ARM ordering; see the module docs).
    let fault = cp
        .translate(&mut mem, 0x8000_2000, Access::Read, true)
        .unwrap_err();
    assert_eq!(fault.status, TRANS_FAULT_PAGE);
    assert_eq!(cp.dfsr(), TRANS_FAULT_PAGE);

    // Same result in a manager domain (which is also what JS reports).
    assert!(cp.write(3, 0, 0, 0, 0xffff_ffff));
    let fault = cp
        .translate(&mut mem, 0x8000_2000, Access::Write, true)
        .unwrap_err();
    assert_eq!(fault.status, TRANS_FAULT_PAGE);
}

#[test]
fn large_page_is_translation_fault_not_panic() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0xffff_ffff));
    enable(&mut cp);
    set_l1(&mut mem, 0x800, L2 | 0x1);
    // Second-level format 1 is a large page; unsupported -> translation fault.
    mem.load_words(L2, &[0x3000_0401]);
    let fault = cp
        .translate(&mut mem, 0x8000_0000, Access::Read, true)
        .unwrap_err();
    assert_eq!(fault.status, TRANS_FAULT_PAGE);
}

#[test]
fn supersection_is_translation_fault_not_panic() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0xffff_ffff));
    enable(&mut cp);
    // Section format with bit 18 set (supersection).
    set_l1(&mut mem, 0x800, 0x2000_0000 | (1 << 18) | 2);
    let fault = cp
        .translate(&mut mem, 0x8000_0000, Access::Read, true)
        .unwrap_err();
    assert_eq!(fault.status, TRANS_FAULT_SECTION);
}

#[test]
fn dfsr_dfar_updated_with_write_bit() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    assert!(cp.write(2, 0, 0, 0, L1));
    assert!(cp.write(3, 0, 0, 0, 0x1)); // client
    enable(&mut cp);
    set_l1(&mut mem, 0x800, section(0x2000_0000, 2, 0)); // privileged RW / user RO

    let vaddr = 0x8000_0456;
    let fault = cp
        .translate(&mut mem, vaddr, Access::Write, false)
        .unwrap_err();
    assert_eq!(fault.status, PERMISSION_FAULT_SECTION);
    assert!(fault.write);
    assert_eq!(cp.dfsr(), (1 << 11) | PERMISSION_FAULT_SECTION);
    assert_eq!(cp.dfar(), vaddr);
    // JS mirrors the data fault into the instruction fault registers.
    assert_eq!(cp.ifsr(), (1 << 11) | PERMISSION_FAULT_SECTION);
    assert_eq!(cp.ifar(), vaddr);

    // A later successful translation does not clear the recorded fault.
    assert_eq!(
        cp.translate(&mut mem, 0x8000_0456, Access::Read, true),
        Ok(0x2000_0456)
    );
    assert_eq!(cp.dfsr(), (1 << 11) | PERMISSION_FAULT_SECTION);
    assert_eq!(cp.dfar(), vaddr);
}

#[test]
fn sctlr_v_and_ve_set_vector_base() {
    let mut cp = Cp15::new();
    assert_eq!(cp.vector_base(), 0);

    // SCTLR.V = 1 -> high vectors.
    assert!(cp.write(1, 0, 0, 0, 1 << 13));
    assert_eq!(cp.vector_base(), 0xffff_0000);

    // Clearing V returns to zero.
    assert!(cp.write(1, 0, 0, 0, 0));
    assert_eq!(cp.vector_base(), 0);

    // VE set: JS leaves the last computed base alone.
    assert!(cp.write(1, 0, 0, 0, 1 << 13));
    assert_eq!(cp.vector_base(), 0xffff_0000);
    assert!(cp.write(1, 0, 0, 0, (1 << 24) | (1 << 13)));
    assert_eq!(cp.vector_base(), 0xffff_0000);
    assert!(cp.write(1, 0, 0, 0, 1 << 24));
    assert_eq!(cp.vector_base(), 0xffff_0000);

    // SCTLR.A is recorded for the CPU layer but not enforced here.
    assert!(!cp.alignment_check());
    assert!(cp.write(1, 0, 0, 0, 1 << 1));
    assert!(cp.alignment_check());
    assert_eq!(
        cp.translate(
            &mut Memory::<0x10000>::new(),
            0x1234_5679,
            Access::Read,
            true
        ),
        Ok(0x1234_5679)
    );
}

#[test]
fn ttbr0_ttbcr_n0_base_masking() {
    let mut mem = Memory::<0x10000>::new();
    let mut cp = Cp15::new();
    // Low 14 bits of TTBR0 are flags, not address; they must be ignored.
    assert!(cp.write(2, 0, 0, 0, L1 | 0x3fff)); // 0x7fff -> base 0x4000
    assert!(cp.write(2, 0, 0, 2, 0)); // TTBCR.N = 0, recomputes the base
    assert!(cp.write(3, 0, 0, 0, 0x1));
    enable(&mut cp);
    set_l1(&mut mem, 0x800, section(0x2000_0000, 3, 0));

    assert_eq!(
        cp.translate(&mut mem, 0x8000_0010, Access::Read, true),
        Ok(0x2000_0010)
    );

    // N != 0 is unsupported: the write is accepted, translation faults.
    assert!(cp.write(2, 0, 0, 2, 1));
    let fault = cp
        .translate(&mut mem, 0x8000_0010, Access::Read, true)
        .unwrap_err();
    assert_eq!(fault.status, TRANS_FAULT_SECTION);
}

#[test]
fn unknown_cp15_access_does_not_panic() {
    let mut cp = Cp15::new();

    // Unknown reads.
    assert_eq!(cp.read(15, 0, 0, 0), None);
    assert_eq!(cp.read(0, 0, 0, 2), None);
    assert_eq!(cp.read(0, 0, 3, 0), None);
    // Write-only maintenance registers read as None.
    assert_eq!(cp.read(7, 0, 5, 0), None);
    assert_eq!(cp.read(8, 0, 7, 2), None);

    // Unknown writes.
    assert!(!cp.write(15, 0, 0, 0, 0));
    assert!(!cp.write(0, 0, 0, 0, 0x1234)); // MIDR is read-only

    // Cache/TLB maintenance writes are accepted no-ops.
    assert!(cp.write(7, 0, 5, 0, 0));
    assert!(cp.write(8, 0, 7, 0, 0));
}

#[test]
fn cp15_register_file_round_trip() {
    let mut cp = Cp15::new();
    // Identification registers from the JS oracle.
    assert_eq!(cp.read(0, 0, 0, 0), Some(0x411f_f001)); // MIDR
    assert_eq!(cp.read(0, 0, 0, 1), Some(0x8000_4000)); // CTR
    assert_eq!(cp.read(0, 0, 1, 0), Some(1)); // ID_PFR0
    assert_eq!(cp.read(0, 0, 1, 4), Some(0x0001_0003)); // ID_MMFR0
    assert_eq!(cp.read(0, 0, 1, 5), Some(0x4000_0000)); // ID_MMFR1

    // SCTLR starts with U (bit 22) set and keeps it on write.
    assert_eq!(cp.read(1, 0, 0, 0), Some(1 << 22));
    assert!(cp.write(1, 0, 0, 0, 0));
    assert_eq!(cp.read(1, 0, 0, 0), Some(1 << 22));

    // DACR round-trips and decodes domains.
    assert!(cp.write(3, 0, 0, 0, 0x1111_1111));
    assert_eq!(cp.read(3, 0, 0, 0), Some(0x1111_1111));

    // Fault registers are software-writable (save/restore).
    assert!(cp.write(5, 0, 0, 0, 0x80d));
    assert!(cp.write(6, 0, 0, 0, 0x8000_1234));
    assert_eq!(cp.dfsr(), 0x80d);
    assert_eq!(cp.dfar(), 0x8000_1234);

    // CONTEXTIDR updates the ASID field.
    assert!(cp.write(13, 0, 0, 1, 0x0000_00ab));
    assert_eq!(cp.asid(), 0xab);
    assert_eq!(cp.read(13, 0, 0, 1), Some(0x0000_00ab));
}

#[test]
fn is_privileged_mode_helper() {
    assert!(!Cp15::is_privileged(0x10)); // USR
    assert!(Cp15::is_privileged(0x13)); // SVC
    assert!(Cp15::is_privileged(0x1f)); // SYS
    assert!(Cp15::is_privileged(0x12)); // IRQ
    assert!(Cp15::is_privileged(0xd3)); // SVC with flags
}

#[test]
fn cpacr_gates_cp10_cp11_access() {
    let mut cp = Cp15::new();
    assert_eq!(cp.cpacr(), 0);
    assert!(!cp.coprocessor_access(10, true));
    assert!(!cp.coprocessor_access(11, false));

    // CP10/CP11 privileged-only fields (0b01 each).
    assert!(cp.write(1, 0, 0, 2, 0x0050_0000));
    assert_eq!(cp.cpacr(), 0x0050_0000);
    assert!(cp.coprocessor_access(10, true));
    assert!(cp.coprocessor_access(11, true));
    assert!(!cp.coprocessor_access(10, false));
    assert!(!cp.coprocessor_access(11, false));

    // Full access fields (0b11 each).
    assert!(cp.write(1, 0, 0, 2, 0x00f0_0000));
    assert!(cp.coprocessor_access(10, false));
    assert!(cp.coprocessor_access(11, false));
    assert_eq!(cp.read(1, 0, 0, 2), Some(0x00f0_0000));

    // Reserved access encodings (0b10) deny access even in privileged mode.
    assert!(cp.write(1, 0, 0, 2, 0x00a0_0000));
    assert!(!cp.coprocessor_access(10, true));
    assert!(!cp.coprocessor_access(11, true));
    assert!(!cp.coprocessor_access(9, true));
}
