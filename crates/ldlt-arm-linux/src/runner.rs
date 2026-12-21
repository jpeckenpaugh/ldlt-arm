/*!
 * Shared deterministic Linux runner.
 *
 * [`Runner`] owns the CPU and the Versatile Express machine and implements the
 * boot/run policy used by both the native `rbrix` binary and the wasm32
 * browser machine.
 *
 * ## Guest time and interrupts
 *
 * Time is deterministic by default: `now_ns = steps * ns_per_instruction`
 * (1000 ns = 1 us), so the 1 MHz SP804 advances one tick per retired
 * instruction. Devices and IRQs are sampled every [`POLL_STRIDE`] instructions
 * (64 us), far below the kernel's 10 ms tick. A host that wants a real clock can
 * call [`Runner::run_with_clock`] and supply the timestamp per poll.
 *
 * At every instruction boundary the device model is polled and, when IRQs are
 * unmasked and the GIC has a line pending, the IRQ is vectored through
 * [`ldlt_arm_core::cpu::Exception::Irq`]. The runner does **not** acknowledge or
 * EOI: the guest's `IAR` read performs the acknowledge and its `EOIR` write
 * retires the interrupt through [`ldlt_arm_devs::Machine`].
 *
 * ## Trap policy
 *
 * - `SVC` is delivered back into the guest as an SVC exception.
 * - Undefined instructions, data aborts, prefetch aborts and unaligned accesses
 *   are vectored into the guest and counted.
 * - A repeating undefined instruction (a handler that is itself undefined)
 *   stops the run with [`Fault::UndefinedRepeat`].
 * - CP14 debug reads are treated as a zero-valued, write-ignoring debug unit.
 * - Other coprocessors except CP15 are vectored as undefined instructions
 *   (VFP/FPA/NEON belong to the guest's emulation).
 * - CP15 and breakpoint traps stop the run with [`Fault::Trap`].
 */

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use ldlt_arm9p::HostFs;
use ldlt_arm_core::cpu::{Exception, SVC_MODE};
use ldlt_arm_core::{Cpu, Trap};
use ldlt_arm_devs::{BrixGpu, Machine};

use crate::atags;
use crate::dtb;
use crate::error::BootError;
use crate::profile::BootProfile;

/// Device-tree load address.
pub const DTB_BASE: u32 = 0x0000_0100;
/// Raw ARM Image entry address.
pub const IMAGE_BASE: u32 = 0x0000_8000;
/// Default initramfs load address for a 3.19-style profile.
pub const INITRAMFS_BASE: u32 = 0x0080_0000;
/// ATAGS load address (`PLAT_PHYS_OFFSET + 0x100`, with physical 0).
pub const ATAGS_BASE: u32 = 0x0000_0100;
/// Versatile Express machine id (`arch/arm/tools/mach-types`).
pub const MACHINE_ID: u32 = 2272;
/// Default guest time per retired instruction (1 us).
pub const NS_PER_INSTRUCTION: u64 = 1000;
/// Sample devices/IRQs every N instructions (N us of simulated time).
pub const POLL_STRIDE: u64 = 64;
/// Stop an undefined-instruction loop after this many identical deliveries.
pub const UNDEFINED_REPEAT_LIMIT: u32 = 4096;
/// Smallest supported guest RAM tier.
pub const MIN_RAM_MB: u32 = 32;
/// Largest supported guest RAM tier.
pub const MAX_RAM_MB: u32 = 512;

const MIB: u32 = 1024 * 1024;
const MIN_INITRAMFS_BASE: u32 = IMAGE_BASE + 0x0010_0000;

/// Boot blob kinds accepted by [`Runner::load`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobKind {
    /// Device tree blob, loaded at [`DTB_BASE`] after magic validation.
    Dtb,
    /// Raw ARM Image, loaded at [`IMAGE_BASE`].
    Image,
    /// Initramfs, loaded at the configured initramfs base.
    Initramfs,
}

/// Result of a bounded [`Runner::run`] slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    /// The instruction budget was exhausted without a stopping trap.
    Budget,
    /// The run stopped on an unvectorable trap or an undefined-instruction loop.
    Fault,
}

/// A run-stopping condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The same undefined instruction repeated with no progress.
    UndefinedRepeat {
        /// Program counter of the repeating instruction.
        pc: u32,
        /// The repeating instruction word.
        inst: u32,
        /// Number of identical deliveries observed.
        repeats: u32,
    },
    /// A CP15, breakpoint, or otherwise unvectorable trap.
    Trap {
        /// The trap reported by the core.
        trap: Trap,
        /// Program counter at the trap.
        pc: u32,
        /// Instruction word at the trap (zero when unreadable).
        inst: u32,
    },
}

impl Fault {
    /// Stable numeric code used by the wasm ABI (`0` = no fault).
    pub const fn code(self) -> u32 {
        match self {
            Fault::UndefinedRepeat { .. } => 2,
            Fault::Trap { trap, .. } => match trap {
                Trap::Undefined => 1,
                Trap::PrefetchAbort => 3,
                Trap::DataAbort => 4,
                Trap::Breakpoint => 5,
                Trap::Unaligned => 6,
                Trap::Coprocessor { .. } => 7,
                Trap::Syscall(_) => 8,
            },
        }
    }
}

/// Per-category trap counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TrapCounts {
    /// SVC instructions delivered to the guest.
    pub svc: u64,
    /// IRQs delivered to the guest.
    pub irq: u64,
    /// Undefined-instruction exceptions delivered to the guest.
    pub undefined: u64,
    /// Data aborts delivered to the guest.
    pub data_abort: u64,
    /// Prefetch aborts delivered to the guest.
    pub prefetch_abort: u64,
}

impl TrapCounts {
    /// Human-readable counter summary.
    pub fn summary(&self) -> String {
        let mut out = String::with_capacity(80);
        let _ = write!(
            out,
            "svc={} irq={} undefined={} data_abort={} prefetch_abort={}",
            self.svc, self.irq, self.undefined, self.data_abort, self.prefetch_abort
        );
        out
    }
}

/// One delivered IRQ, recorded only when [`Runner::set_irq_trace`] is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IrqEvent {
    /// Instruction count at delivery.
    pub steps: u64,
    /// Program counter at delivery.
    pub pc: u32,
}

/// Deterministic CPU + machine runner for a Linux boot.
pub struct Runner {
    profile: BootProfile,
    cpu: Cpu,
    machine: Machine,
    machine_ram_mb: u32,
    ram_mb: u32,
    initramfs_base: u32,
    initramfs_len: u32,
    dtb_len: u32,
    ns_per_instruction: u64,
    cmdline: Option<String>,
    steps: u64,
    counts: TrapCounts,
    fault: Option<Fault>,
    booted: bool,
    last_undefined: Option<(u32, u32)>,
    undefined_repeats: u32,
    trace_irq: bool,
    irq_events: Vec<IrqEvent>,
}

impl Runner {
    /// Create a runner with `ram_size` bytes of machine RAM.
    ///
    /// The guest-visible RAM tier and initramfs base start at the profile
    /// defaults and can be changed with [`Runner::set_ram_mb`] and
    /// [`Runner::set_initramfs_base`].
    pub fn new(profile: BootProfile, ram_size: usize) -> Self {
        Self::with_machine(profile, Machine::new_guest(ram_size), ram_size)
    }

    /// Create a runner whose machine exports `host` as a virtio-9P share under
    /// `tag`.
    pub fn with_9p(
        profile: BootProfile,
        ram_size: usize,
        host: Box<dyn HostFs>,
        tag: &[u8],
    ) -> Self {
        Self::with_machine(
            profile,
            Machine::with_9p_guest(ram_size, host, tag),
            ram_size,
        )
    }

    fn with_machine(profile: BootProfile, machine: Machine, ram_size: usize) -> Self {
        Self {
            profile,
            cpu: Cpu::new(),
            machine,
            machine_ram_mb: (ram_size / MIB as usize) as u32,
            ram_mb: profile.default_ram_mb,
            initramfs_base: profile.initramfs_base,
            initramfs_len: 0,
            dtb_len: 0,
            ns_per_instruction: NS_PER_INSTRUCTION,
            cmdline: None,
            steps: 0,
            counts: TrapCounts::default(),
            fault: None,
            booted: false,
            last_undefined: None,
            undefined_repeats: 0,
            trace_irq: false,
            irq_events: Vec::new(),
        }
    }

    /// Replace the machine's 9P host backend.
    pub fn install_9p(&mut self, host: Box<dyn HostFs>, tag: &[u8]) {
        self.machine.install_9p(host, tag);
    }

    /// Install (or replace) the virtio-net NIC with a persistent MAC address.
    pub fn install_net(&mut self, mac: [u8; 6]) {
        self.machine.install_net(mac);
    }

    /// Take all Ethernet frames the guest transmitted (virtio net headers
    /// stripped).  Empty when no NIC is installed.
    pub fn take_net_tx_frames(&mut self) -> Vec<Vec<u8>> {
        self.machine.take_net_tx_frames()
    }

    /// Take the oldest Ethernet frame the guest transmitted, if any.
    pub fn take_net_tx_frame(&mut self) -> Option<Vec<u8>> {
        self.machine.take_net_tx_frame()
    }

    /// Inject one Ethernet frame toward the guest's virtio-net RX queue.
    /// Returns false when no NIC is installed or no RX buffer is available.
    pub fn push_net_rx_frame(&mut self, frame: &[u8]) -> bool {
        self.machine.push_net_rx_frame(frame)
    }

    /// Clear the Brix virtual GPU display window before a new boot.
    pub fn reset_brix_gpu(&mut self) {
        self.machine.brix_gpu_mut().reset();
    }

    /// Borrow the Brix virtual GPU display window.
    pub fn brix_gpu(&self) -> &BrixGpu {
        self.machine.brix_gpu()
    }

    /// Mutably borrow the Brix virtual GPU display window.
    pub fn brix_gpu_mut(&mut self) -> &mut BrixGpu {
        self.machine.brix_gpu_mut()
    }

    /// Change the boot profile.
    ///
    /// This does not reset an explicitly configured RAM tier or initramfs base.
    pub fn set_profile(&mut self, profile: BootProfile) {
        self.profile = profile;
    }

    /// The active boot profile.
    pub const fn profile(&self) -> BootProfile {
        self.profile
    }

    /// Select the guest-visible RAM size.
    ///
    /// `mb` must be a multiple of 4 in [`MIN_RAM_MB`]`..=`[`MAX_RAM_MB`] and must
    /// fit in the machine's backing RAM.
    pub fn set_ram_mb(&mut self, mb: u32) -> Result<(), BootError> {
        if !(MIN_RAM_MB..=MAX_RAM_MB).contains(&mb) || mb % 4 != 0 {
            return Err(BootError::RamOutOfRange(mb));
        }
        if mb > self.machine_ram_mb {
            return Err(BootError::RamExceedsMachine {
                requested_mb: mb,
                machine_mb: self.machine_ram_mb,
            });
        }
        self.ram_mb = mb;
        Ok(())
    }

    /// The configured guest-visible RAM size in MiB.
    pub const fn ram_mb(&self) -> u32 {
        self.ram_mb
    }

    /// Set the initramfs load address.
    ///
    /// The address must be word-aligned and must not overlap the Image region.
    pub fn set_initramfs_base(&mut self, addr: u32) -> Result<(), BootError> {
        if addr < MIN_INITRAMFS_BASE || addr & 0x3 != 0 {
            return Err(BootError::InitramfsBaseOutOfRange(addr));
        }
        self.initramfs_base = addr;
        Ok(())
    }

    /// The configured initramfs load address.
    pub const fn initramfs_base(&self) -> u32 {
        self.initramfs_base
    }

    /// Set guest time per retired instruction (100..=1000 ns).
    pub fn set_time_scale(&mut self, ns: u32) -> Result<(), BootError> {
        if !(100..=NS_PER_INSTRUCTION as u32).contains(&ns) {
            return Err(BootError::TimeScaleOutOfRange(ns));
        }
        self.ns_per_instruction = u64::from(ns);
        Ok(())
    }

    /// The configured guest time per retired instruction.
    pub const fn time_scale(&self) -> u64 {
        self.ns_per_instruction
    }

    /// Override the ATAGS command line. `None` restores the generated default.
    pub fn set_cmdline(&mut self, cmdline: impl Into<String>) {
        self.cmdline = Some(cmdline.into());
    }

    /// Clear the explicit ATAGS command line.
    pub fn clear_cmdline(&mut self) {
        self.cmdline = None;
    }

    /// Load one boot blob at the address its kind requires.
    pub fn load(&mut self, kind: BlobKind, bytes: &[u8]) -> Result<(), BootError> {
        if bytes.is_empty() {
            return Err(BootError::EmptyBlob);
        }
        let (base, validate) = match kind {
            BlobKind::Dtb => (DTB_BASE, true),
            BlobKind::Image => (IMAGE_BASE, false),
            BlobKind::Initramfs => (self.initramfs_base, false),
        };
        if validate {
            dtb::validate_dtb(bytes)?;
        }
        self.machine.load(base, bytes)?;
        if kind == BlobKind::Initramfs {
            self.initramfs_len = bytes.len() as u32;
        }
        if kind == BlobKind::Dtb {
            self.dtb_len = bytes.len() as u32;
        }
        Ok(())
    }

    /// Apply the ARM Linux boot protocol to the loaded blobs.
    ///
    /// ATAGS profiles synthesize and install the tag list first. DTB profiles
    /// validate the word at [`DTB_BASE`].
    pub fn boot(&mut self) -> Result<(), BootError> {
        if self.ram_mb > self.machine_ram_mb {
            return Err(BootError::RamExceedsMachine {
                requested_mb: self.ram_mb,
                machine_mb: self.machine_ram_mb,
            });
        }

        let r2 = match self.profile.protocol {
            crate::profile::BootProtocol::Atags => {
                let cmdline = self
                    .cmdline
                    .clone()
                    .unwrap_or_else(|| atags::command_line(self.ram_mb));
                let blob = atags::build_atags(
                    self.ram_mb * MIB,
                    self.initramfs_base,
                    self.initramfs_len,
                    cmdline.as_bytes(),
                );
                self.machine.load(ATAGS_BASE, &blob)?;
                ATAGS_BASE
            }
            crate::profile::BootProtocol::Dtb => {
                let word = self.machine.read_u32(DTB_BASE)?;
                let magic = word.swap_bytes();
                if magic != dtb::DTB_MAGIC {
                    return Err(BootError::DtbBadMagic { found: magic });
                }
                // Keep the memory banks and initrd handoff in sync with the
                // selected RAM tier and the actually loaded (possibly
                // repacked) initramfs, matching the wasm host.
                if self.dtb_len != 0 {
                    let len = self.dtb_len as usize;
                    if let Some(dtb_bytes) = self.machine.ram_mut().slice_mut(DTB_BASE, len) {
                        let _ = dtb::patch_dtb_mem(dtb_bytes, self.ram_mb);
                        if self.initramfs_len != 0 {
                            dtb::patch_dtb_initrd(
                                dtb_bytes,
                                self.initramfs_base,
                                self.initramfs_base.wrapping_add(self.initramfs_len),
                            );
                        }
                    }
                }
                DTB_BASE
            }
        };

        self.cpu = Cpu::new();
        // Linux ARM boot protocol: MMU off, SVC mode, IRQ/FIQ masked.
        self.cpu.regs[0] = 0;
        self.cpu.regs[1] = MACHINE_ID;
        self.cpu.regs[2] = r2;
        self.cpu.cpsr.mode = SVC_MODE;
        self.cpu.cpsr.i = true;
        self.cpu.cpsr.f = true;
        self.cpu.cpsr.t = false;
        self.cpu.vbar = 0;
        self.cpu.set_pc(IMAGE_BASE);

        self.steps = 0;
        self.counts = TrapCounts::default();
        self.fault = None;
        self.last_undefined = None;
        self.undefined_repeats = 0;
        self.irq_events.clear();
        self.booted = true;
        Ok(())
    }

    /// Run up to `max_steps` instructions with deterministic guest time.
    pub fn run(&mut self, max_steps: u64) -> RunStatus {
        let ns = self.ns_per_instruction;
        self.run_inner(max_steps, &mut |steps| steps.wrapping_mul(ns))
    }

    /// Run up to `max_steps` instructions, supplying the device timestamp at
    /// each poll from `now_ns(total_steps)`.
    pub fn run_with_clock<F>(&mut self, max_steps: u64, mut now_ns: F) -> RunStatus
    where
        F: FnMut(u64) -> u64,
    {
        self.run_inner(max_steps, &mut now_ns)
    }

    fn run_inner(&mut self, max_steps: u64, now_ns: &mut dyn FnMut(u64) -> u64) -> RunStatus {
        if !self.booted {
            return RunStatus::Fault;
        }

        let mut executed = 0u64;
        while executed < max_steps {
            if self.steps % POLL_STRIDE == 0 {
                let now = now_ns(self.steps);
                self.machine.poll(now);

                // Vector only. The GIC acknowledge is the guest's `IAR` read and
                // the retire is its `EOIR` write, both MMIO routed by `Machine`.
                if !self.cpu.cpsr.i && self.machine.irq_pending() {
                    self.counts.irq += 1;
                    if self.trace_irq {
                        self.irq_events.push(IrqEvent {
                            steps: self.steps,
                            pc: self.cpu.pc(),
                        });
                    }
                    self.cpu.take_irq();
                }
            }

            match self.cpu.step(&mut self.machine) {
                Ok(_) => {
                    self.steps += 1;
                    executed += 1;
                }
                Err(Trap::Syscall(_)) => {
                    // A kernel SVC, not a host syscall: deliver it to the guest.
                    self.counts.svc += 1;
                    self.cpu.take_exception(Exception::Svc);
                    self.steps += 1;
                    executed += 1;
                }
                Err(
                    trap @ (Trap::Undefined
                    | Trap::DataAbort
                    | Trap::PrefetchAbort
                    | Trap::Unaligned),
                ) => {
                    let pc = self.cpu.pc();
                    if trap == Trap::Undefined {
                        self.counts.undefined += 1;
                        let inst = self.machine.read_u32(pc).unwrap_or(0);
                        if self.last_undefined == Some((pc, inst)) {
                            self.undefined_repeats += 1;
                        } else {
                            self.last_undefined = Some((pc, inst));
                            self.undefined_repeats = 1;
                        }
                        if self.undefined_repeats > UNDEFINED_REPEAT_LIMIT {
                            self.fault = Some(Fault::UndefinedRepeat {
                                pc,
                                inst,
                                repeats: self.undefined_repeats,
                            });
                            return RunStatus::Fault;
                        }
                    } else if trap == Trap::DataAbort {
                        self.counts.data_abort += 1;
                    } else {
                        self.counts.prefetch_abort += 1;
                    }

                    // Vector into the guest (Unaligned is an alignment data abort).
                    self.cpu.deliver_trap(trap);
                    self.steps += 1;
                    executed += 1;
                }
                Err(Trap::Coprocessor {
                    coproc: 14,
                    read,
                    rd,
                    ..
                }) => {
                    // No ARM debug unit: a zero-valued, write-ignoring CP14.
                    if read && rd != 15 {
                        self.cpu.regs[rd as usize] = 0;
                    }
                    self.cpu.resume_at(self.cpu.pc().wrapping_add(4));
                    self.steps += 1;
                    executed += 1;
                }
                Err(Trap::Coprocessor { coproc, .. }) if coproc != 15 => {
                    // VFP/FPA/NEON belong to the guest's undefined handler.
                    self.counts.undefined += 1;
                    self.cpu.take_exception(Exception::Undefined);
                    self.steps += 1;
                    executed += 1;
                }
                Err(trap @ (Trap::Coprocessor { .. } | Trap::Breakpoint)) => {
                    let pc = self.cpu.pc();
                    let inst = self.machine.read_u32(pc).unwrap_or(0);
                    self.fault = Some(Fault::Trap { trap, pc, inst });
                    return RunStatus::Fault;
                }
            }
        }

        RunStatus::Budget
    }

    /// Queue bytes as guest UART RX input.
    pub fn push_console_input(&mut self, bytes: &[u8]) {
        self.machine.push_uart_rx(bytes);
    }

    /// Drain guest UART TX into `sink`.
    pub fn drain_uart<F: FnMut(&[u8])>(&mut self, mut sink: F) {
        let bytes = self.machine.take_uart_tx();
        if !bytes.is_empty() {
            sink(&bytes);
        }
    }

    /// Take the pending guest UART TX bytes.
    pub fn take_uart_tx(&mut self) -> Vec<u8> {
        self.machine.take_uart_tx()
    }

    /// Whether [`Runner::boot`] has completed successfully.
    pub const fn is_booted(&self) -> bool {
        self.booted
    }

    /// Total retired instructions since the last boot.
    pub const fn steps(&self) -> u64 {
        self.steps
    }

    /// Current program counter.
    pub fn pc(&self) -> u32 {
        self.cpu.pc()
    }

    /// Current CPSR as a raw word.
    pub fn cpsr(&self) -> u32 {
        self.cpu.cpsr.to_u32()
    }

    /// Current trap counters.
    pub const fn counts(&self) -> TrapCounts {
        self.counts
    }

    /// The stopping fault, if the last run ended in [`RunStatus::Fault`].
    pub const fn fault(&self) -> Option<Fault> {
        self.fault
    }

    /// Numeric fault code (`0` when the last run did not stop on a fault).
    pub fn fault_code(&self) -> u32 {
        self.fault.map(Fault::code).unwrap_or(0)
    }

    /// Record each delivered IRQ for host-side tracing.
    pub fn set_irq_trace(&mut self, enabled: bool) {
        self.trace_irq = enabled;
        if !enabled {
            self.irq_events.clear();
        }
    }

    /// Take the IRQ events recorded since the last call.
    pub fn take_irq_events(&mut self) -> Vec<IrqEvent> {
        core::mem::take(&mut self.irq_events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{LINUX_2_6_39_4, LINUX_3_19_8};
    use alloc::vec::Vec;

    const RAM: usize = 32 * 1024 * 1024;
    const RAM_MB: u32 = 32;

    fn runner_with_image(image: &[u8]) -> Runner {
        let mut runner = Runner::new(LINUX_2_6_39_4, RAM);
        runner.set_ram_mb(RAM_MB).unwrap();
        runner.load(BlobKind::Image, image).unwrap();
        runner.boot().unwrap();
        runner
    }

    #[test]
    fn invalid_ram_inputs_are_rejected() {
        let mut runner = Runner::new(LINUX_2_6_39_4, RAM);
        assert_eq!(runner.set_ram_mb(0), Err(BootError::RamOutOfRange(0)));
        assert_eq!(runner.set_ram_mb(130), Err(BootError::RamOutOfRange(130)));
        assert_eq!(runner.set_ram_mb(66), Err(BootError::RamOutOfRange(66)));
        assert_eq!(
            runner.set_ram_mb(64),
            Err(BootError::RamExceedsMachine {
                requested_mb: 64,
                machine_mb: 32
            })
        );
        assert_eq!(runner.set_ram_mb(32), Ok(()));
    }

    #[test]
    fn invalid_initramfs_inputs_are_rejected() {
        let mut runner = Runner::new(LINUX_2_6_39_4, RAM);
        assert_eq!(
            runner.set_initramfs_base(IMAGE_BASE),
            Err(BootError::InitramfsBaseOutOfRange(IMAGE_BASE))
        );
        assert_eq!(
            runner.set_initramfs_base(0x0100_0001),
            Err(BootError::InitramfsBaseOutOfRange(0x0100_0001))
        );
        assert_eq!(runner.set_initramfs_base(0x0100_0000), Ok(()));
    }

    #[test]
    fn invalid_time_scales_are_rejected() {
        let mut runner = Runner::new(LINUX_2_6_39_4, RAM);
        assert_eq!(
            runner.set_time_scale(99),
            Err(BootError::TimeScaleOutOfRange(99))
        );
        assert_eq!(
            runner.set_time_scale(1001),
            Err(BootError::TimeScaleOutOfRange(1001))
        );
        assert_eq!(runner.set_time_scale(100), Ok(()));
        assert_eq!(runner.time_scale(), 100);
    }

    #[test]
    fn empty_and_invalid_dtbs_are_rejected() {
        let mut runner = Runner::new(LINUX_3_19_8, RAM);
        assert_eq!(runner.load(BlobKind::Dtb, &[]), Err(BootError::EmptyBlob));
        assert_eq!(
            runner.load(BlobKind::Dtb, &[0, 1, 2]),
            Err(BootError::DtbTooShort)
        );
        assert_eq!(
            runner.load(BlobKind::Dtb, &[0, 0, 0, 0]),
            Err(BootError::DtbBadMagic { found: 0 })
        );
    }

    #[test]
    fn deterministic_runners_stay_in_lockstep() {
        // `b .` — a one-instruction branch to itself.
        let image = 0xeaff_fffe_u32.to_le_bytes();
        let mut a = runner_with_image(&image);
        let mut b = runner_with_image(&image);

        for _ in 0..10 {
            assert_eq!(a.run(7), RunStatus::Budget);
            assert_eq!(b.run(7), RunStatus::Budget);
            assert_eq!(a.steps(), b.steps());
            assert_eq!(a.pc(), b.pc());
            assert_eq!(a.cpsr(), b.cpsr());
            assert_eq!(a.counts(), b.counts());
        }
        assert_eq!(a.steps(), 70);
    }

    #[test]
    fn svc_is_delivered_to_the_guest() {
        let image = 0xef00_0000_u32.to_le_bytes(); // svc #0
        let mut runner = runner_with_image(&image);
        assert_eq!(runner.run(1), RunStatus::Budget);
        assert_eq!(runner.steps(), 1);
        assert_eq!(runner.counts().svc, 1);
        assert_eq!(runner.cpu.mode(), ldlt_arm_core::cpu::SVC_MODE);
        assert_eq!(runner.pc(), 8); // vbar 0 + SVC offset 8
    }

    #[test]
    fn undefined_instruction_is_vectored_to_the_guest() {
        let image = 0xe7f0_00f0_u32.to_le_bytes(); // udf
        let mut runner = runner_with_image(&image);
        assert_eq!(runner.run(1), RunStatus::Budget);
        assert_eq!(runner.steps(), 1);
        assert_eq!(runner.counts().undefined, 1);
        assert_eq!(runner.pc(), 4); // vbar 0 + undefined offset 4
        assert_eq!(runner.fault(), None);
    }

    #[test]
    fn unsupported_cp15_is_delivered_as_undefined() {
        // `mcr p15, 0, r0, c9, c0, 0` — cache lockdown, not modelled by the
        // core, so it reaches the runner as an undefined instruction and is
        // vectored to the guest rather than stopping the run.
        let image = 0xee09_0f10_u32.to_le_bytes();
        let mut runner = runner_with_image(&image);
        assert_eq!(runner.run(1), RunStatus::Budget);
        assert_eq!(runner.steps(), 1);
        assert_eq!(runner.counts().undefined, 1);
        assert_eq!(runner.pc(), 4);
        assert_eq!(runner.fault(), None);
    }

    #[test]
    fn cp14_read_is_handled_as_a_zero_debug_unit() {
        // `mrc p14, 0, r0, c0, c0, 0` — debug ID register probe.
        let image = 0xee10_0e10_u32.to_le_bytes();
        let mut runner = runner_with_image(&image);
        assert_eq!(runner.run(1), RunStatus::Budget);
        assert_eq!(runner.steps(), 1);
        assert_eq!(runner.cpu.regs[0], 0);
        assert_eq!(runner.pc(), IMAGE_BASE + 4);
    }

    #[test]
    fn atags_boot_installs_the_tag_list() {
        let image = 0xeaff_fffe_u32.to_le_bytes();
        let mut runner = Runner::new(LINUX_2_6_39_4, RAM);
        runner.set_ram_mb(RAM_MB).unwrap();
        runner.load(BlobKind::Image, &image).unwrap();
        runner.boot().unwrap();

        // ATAG_CORE header lives at ATAGS_BASE: size then tag.
        let mut words = Vec::new();
        if let Ok(word) = runner.machine.read_u32(ATAGS_BASE) {
            words.push(word);
        }
        if let Ok(word) = runner.machine.read_u32(ATAGS_BASE + 4) {
            words.push(word);
        }
        assert_eq!(words, [5, atags::ATAG_CORE]);
    }

    #[test]
    fn net_device_is_optional_and_exposed_through_runner() {
        let mut runner = Runner::new(LINUX_2_6_39_4, RAM);
        assert!(runner.take_net_tx_frames().is_empty());
        assert!(runner.take_net_tx_frame().is_none());
        assert!(!runner.push_net_rx_frame(b"frame"));

        runner.install_net([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
        let base = ldlt_arm_devs::machine::VIRTIO_NET_BASE;
        assert_eq!(runner.machine.read_u32(base).unwrap(), 0x7472_6976);
        assert_eq!(runner.machine.read_u32(base + 0x008).unwrap(), 1);
        // No RX buffer posted yet: injection drops safely.
        assert!(!runner.push_net_rx_frame(b"frame"));
    }

    #[test]
    fn irq_trace_records_nothing_when_masked() {
        let image = 0xeaff_fffe_u32.to_le_bytes();
        let mut runner = runner_with_image(&image);
        runner.set_irq_trace(true);
        assert_eq!(runner.run(256), RunStatus::Budget);
        assert!(runner.take_irq_events().is_empty());
    }
}
