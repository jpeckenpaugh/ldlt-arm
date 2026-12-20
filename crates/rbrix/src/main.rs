//! `rbrix` — loader and runners for Lodolite Brix.
//!
//! Three modes:
//!
//! ```text
//! rbrix [--root DIR] [--check]            # boot-image loader (Sprint 4.5)
//! rbrix --baremetal FILE [--input FILE]   # flat-RAM ELF runner (B17a)
//! rbrix --boot [--root DIR] [opts]        # Linux boot runner
//! ```
//!
//! The loader mode validates the three stock vexpress blobs the same way the
//! JS harness uses them.  `--check` is the CI gate: it exits 0 only if every
//! blob exists, fits in the 32-bit address space, does not overlap another
//! blob, and the DTB carries the `0xd00dfeed` magic at its load address.
//!
//! `--boot` loads those blobs into [`ldlt_arm_devs::Machine`] through
//! [`ldlt_arm_linux::Runner`], which applies the Linux ARM boot protocol and
//! runs the core with UART, timer, GIC IRQs, and guest exception delivery. See
//! [`boot`].
//!
//! The bare-metal mode loads an ELF32 `ET_EXEC` image into a flat RAM, sets
//! `PC` to `e_entry` and `SP` to [`STACK_TOP`], and services the Linux syscall
//! subset the freestanding UMPIRE clients use:
//!
//! | `r7`  | call | arguments |
//! |-------|------|-----------|
//! | 3     | read | `r0` fd, `r1` buf, `r2` len |
//! | 4     | write| `r0` fd (1/2), `r1` buf, `r2` len |
//! | 248   | exit_group | `r0` status |
//!
//! `--input FILE` feeds stdin from a file (deterministic scripted runs);
//! without it stdin/stdout are the real terminal.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ldlt_arm_core::bus::Bus;
use ldlt_arm_core::Trap;
use ldlt_gpu_device::{GpuDevice, Stats};
use ldlt_gpu_protocol::{errno, validate_request};

mod boot;
mod hostfs;
mod net;

/// Load addresses matching the VExpress boot layout.
const DTB_BASE: u32 = 0x0000_0100;
const IMAGE_BASE: u32 = 0x0000_8000;
const INITRAMFS_BASE: u32 = 0x0080_0000;

const DTB_MAGIC: u32 = 0xd00d_feed;

/// Default-mode exit code: the loader succeeded but the machine is not ported.
const EXIT_NOT_PORTED: u8 = 3;
/// Usage / load / validation error.
const EXIT_ERROR: u8 = 2;
/// Guest trapped (undefined instruction, bad address, step limit).
const EXIT_GUEST_FAULT: u8 = 4;

// Bare-metal machine shape.
const RAM_SIZE: usize = 0x0040_0000; // 4 MiB flat RAM
const STACK_TOP: u32 = 0x0020_0000;
const DEFAULT_MAX_STEPS: u64 = 50_000_000;
/// Boot mode needs far more instructions than a bare-metal micro-program.
const DEFAULT_BOOT_MAX_STEPS: u64 = 500_000_000;
const MAX_IO_CHUNK: usize = 1 << 20;

struct BlobSpec {
    label: &'static str,
    file: &'static str,
    base: u32,
}

const BLOBS: [BlobSpec; 3] = [
    BlobSpec {
        label: "dtb",
        file: "",
        base: DTB_BASE,
    },
    BlobSpec {
        label: "image",
        file: "",
        base: IMAGE_BASE,
    },
    BlobSpec {
        label: "initramfs",
        file: "",
        base: INITRAMFS_BASE,
    },
];

// ---------------------------------------------------------------------------
// Sparse byte-addressed bus (loader mode)
// ---------------------------------------------------------------------------

struct Region {
    base: u32,
    data: Vec<u8>,
}

/// A bytes-backed [`Bus`]: a set of loaded regions, no devices.
#[derive(Default)]
struct SparseBus {
    regions: Vec<Region>,
}

impl SparseBus {
    fn load(&mut self, base: u32, data: Vec<u8>) -> Result<(), String> {
        let end = base as u64 + data.len() as u64;
        if end > u64::from(u32::MAX) + 1 {
            return Err(format!(
                "region at {:#010x} (+{} bytes) exceeds the 32-bit address space",
                base,
                data.len()
            ));
        }
        for region in &self.regions {
            let other_end = region.base as u64 + region.data.len() as u64;
            if (base as u64) < other_end && (region.base as u64) < end {
                return Err(format!(
                    "region at {:#010x}..{:#010x} overlaps region at {:#010x}..{:#010x}",
                    base, end, region.base, other_end
                ));
            }
        }
        self.regions.push(Region { base, data });
        self.regions.sort_by_key(|r| r.base);
        Ok(())
    }

    fn region(&self, addr: u32) -> Option<&Region> {
        self.regions.iter().find(|r| {
            let start = r.base as u64;
            let end = start + r.data.len() as u64;
            (addr as u64) >= start && (addr as u64) < end
        })
    }

    fn region_mut(&mut self, addr: u32) -> Option<&mut Region> {
        self.regions.iter_mut().find(|r| {
            let start = r.base as u64;
            let end = start + r.data.len() as u64;
            (addr as u64) >= start && (addr as u64) < end
        })
    }

    fn read_be_u32(&self, addr: u32) -> Option<u32> {
        let region = self.region(addr)?;
        let offset = (addr - region.base) as usize;
        let bytes = region.data.get(offset..offset + 4)?;
        Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_le_u32(&self, addr: u32) -> Option<u32> {
        let region = self.region(addr)?;
        let offset = (addr - region.base) as usize;
        let bytes = region.data.get(offset..offset + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

impl Bus for SparseBus {
    fn read_u8(&mut self, addr: u32) -> Result<u8, Trap> {
        let region = self.region(addr).ok_or(Trap::DataAbort)?;
        let offset = (addr - region.base) as usize;
        region.data.get(offset).copied().ok_or(Trap::DataAbort)
    }

    fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap> {
        let region = self.region_mut(addr).ok_or(Trap::DataAbort)?;
        let offset = (addr - region.base) as usize;
        let slot = region.data.get_mut(offset).ok_or(Trap::DataAbort)?;
        *slot = value;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Loader (Sprint 4.5)
// ---------------------------------------------------------------------------

struct Loaded {
    label: &'static str,
    base: u32,
    len: usize,
}

fn human_len(len: usize) -> String {
    let mut s = String::new();
    let digits = len.to_string();
    let bytes = digits.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if i != 0 && (bytes.len() - i) % 3 == 0 {
            s.push(',');
        }
        s.push(*b as char);
    }
    s
}

fn load(root: &Path) -> Result<(SparseBus, Vec<Loaded>), String> {
    let mut bus = SparseBus::default();
    let mut loaded = Vec::new();
    for spec in &BLOBS {
        let path: PathBuf = root.join(spec.file);
        let data = std::fs::read(&path)
            .map_err(|err| format!("cannot read {}: {}", path.display(), err))?;
        if data.is_empty() {
            return Err(format!("{} is empty", path.display()));
        }
        let len = data.len();
        bus.load(spec.base, data)
            .map_err(|err| format!("{}: {}", spec.label, err))?;
        loaded.push(Loaded {
            label: spec.label,
            base: spec.base,
            len,
        });
    }
    Ok((bus, loaded))
}

fn validate(bus: &SparseBus, loaded: &[Loaded]) -> Result<u32, String> {
    let magic = bus
        .read_be_u32(DTB_BASE)
        .ok_or_else(|| "DTB load address is not mapped".to_string())?;
    if magic != DTB_MAGIC {
        return Err(format!(
            "DTB magic at {:#010x} is {:#010x}, expected {:#010x}",
            DTB_BASE, magic, DTB_MAGIC
        ));
    }
    let _ = loaded;
    Ok(magic)
}

fn print_summary(root: &Path, bus: &SparseBus, loaded: &[Loaded], magic: u32) {
    println!("rbrix loader (skeleton)");
    println!("root: {}", root.display());
    for item in loaded {
        let end = item.base as u64 + item.len as u64;
        println!(
            "  {:<10} {:#010x}  {:>12} bytes  end {:#010x}",
            item.label,
            item.base,
            human_len(item.len),
            end
        );
    }
    println!(
        "  {:<10} {:#010x}  magic {:#010x} ({})",
        "dtb check",
        DTB_BASE,
        magic,
        if magic == DTB_MAGIC { "ok" } else { "BAD" }
    );
    let entry_word = bus.read_le_u32(IMAGE_BASE).unwrap_or(0);
    println!(
        "image entry: {:#010x} (raw ARM Image; first word {:#010x})",
        IMAGE_BASE, entry_word
    );
    let bytes: usize = loaded.iter().map(|item| item.len).sum();
    println!(
        "loaded {} regions, {} bytes total",
        loaded.len(),
        human_len(bytes)
    );
}

// ---------------------------------------------------------------------------
// Flat RAM bus (bare-metal mode)
// ---------------------------------------------------------------------------

struct FlatBus {
    data: Vec<u8>,
}

impl FlatBus {
    fn new(size: usize) -> Self {
        Self {
            data: vec![0; size],
        }
    }

    fn write_bytes(&mut self, addr: u32, bytes: &[u8]) -> Result<(), Trap> {
        let start = addr as usize;
        let end = start.checked_add(bytes.len()).ok_or(Trap::DataAbort)?;
        let slot = self.data.get_mut(start..end).ok_or(Trap::DataAbort)?;
        slot.copy_from_slice(bytes);
        Ok(())
    }

    fn read_bytes(&self, addr: u32, len: usize) -> Result<Vec<u8>, Trap> {
        let start = addr as usize;
        let end = start.checked_add(len).ok_or(Trap::DataAbort)?;
        let slot = self.data.get(start..end).ok_or(Trap::DataAbort)?;
        Ok(slot.to_vec())
    }

    fn check_range(&self, addr: u32, len: usize) -> Result<(), Trap> {
        let start = addr as usize;
        let end = start.checked_add(len).ok_or(Trap::DataAbort)?;
        self.data.get(start..end).map(|_| ()).ok_or(Trap::DataAbort)
    }

    fn zero(&mut self, addr: u32, len: usize) -> Result<(), Trap> {
        let start = addr as usize;
        let end = start.checked_add(len).ok_or(Trap::DataAbort)?;
        let slot = self.data.get_mut(start..end).ok_or(Trap::DataAbort)?;
        for byte in slot {
            *byte = 0;
        }
        Ok(())
    }
}

impl Bus for FlatBus {
    fn read_u8(&mut self, addr: u32) -> Result<u8, Trap> {
        self.data.get(addr as usize).copied().ok_or(Trap::DataAbort)
    }

    fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap> {
        let slot = self.data.get_mut(addr as usize).ok_or(Trap::DataAbort)?;
        *slot = value;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ELF32 loader (no dependencies)
// ---------------------------------------------------------------------------

struct Segment {
    paddr: u32,
    data: Vec<u8>,
    memsz: u32,
}

struct ElfImage {
    entry: u32,
    segments: Vec<Segment>,
}

fn parse_elf32(bytes: &[u8]) -> Result<ElfImage, String> {
    if bytes.len() < 52 {
        return Err("ELF file is shorter than the 32-bit header".into());
    }
    if &bytes[0..4] != b"\x7fELF" {
        return Err("missing ELF magic".into());
    }
    if bytes[4] != 1 {
        return Err(format!("expected ELFCLASS32, got class {}", bytes[4]));
    }
    if bytes[5] != 1 {
        return Err(format!("expected little-endian ELF, got data {}", bytes[5]));
    }

    let read_u16 = |off: usize| -> u16 { u16::from_le_bytes([bytes[off], bytes[off + 1]]) };
    let read_u32 = |off: usize| -> u32 {
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };

    let e_type = read_u16(16);
    let e_machine = read_u16(18);
    let entry = read_u32(24);
    let phoff = read_u32(28) as usize;
    let phentsize = read_u16(42) as usize;
    let phnum = read_u16(44) as usize;

    if e_type != 2 {
        return Err(format!("expected ET_EXEC (2), got e_type {}", e_type));
    }
    if e_machine != 40 {
        return Err(format!("expected EM_ARM (40), got e_machine {}", e_machine));
    }
    if phnum == 0 {
        return Err("ELF has no program headers".into());
    }
    if phentsize < 32 {
        return Err(format!("unexpected program-header size {}", phentsize));
    }
    let table_end = phoff
        .checked_add(
            phnum
                .checked_mul(phentsize)
                .ok_or("program header table overflows")?,
        )
        .ok_or("program header table overflows")?;
    if table_end > bytes.len() {
        return Err("program header table runs past the end of the file".into());
    }

    let mut segments = Vec::new();
    for index in 0..phnum {
        let off = phoff + index * phentsize;
        let p_type = read_u32(off);
        if p_type != 1 {
            continue; // only PT_LOAD
        }
        let p_offset = read_u32(off + 4) as usize;
        let p_paddr = read_u32(off + 12);
        let p_filesz = read_u32(off + 16) as usize;
        let p_memsz = read_u32(off + 20) as usize;
        if p_memsz < p_filesz {
            return Err(format!(
                "segment {} has p_memsz {} < p_filesz {}",
                index, p_memsz, p_filesz
            ));
        }
        let file_end = p_offset
            .checked_add(p_filesz)
            .ok_or("segment file range overflows")?;
        if file_end > bytes.len() {
            return Err(format!(
                "segment {} file range {:#x}..{:#x} runs past the file",
                index, p_offset, file_end
            ));
        }
        segments.push(Segment {
            paddr: p_paddr,
            data: bytes[p_offset..file_end].to_vec(),
            memsz: p_memsz as u32,
        });
    }
    if segments.is_empty() {
        return Err("ELF has no PT_LOAD segments".into());
    }
    Ok(ElfImage { entry, segments })
}

// ---------------------------------------------------------------------------
// Bare-metal runner
// ---------------------------------------------------------------------------

enum Input {
    Bytes { data: Vec<u8>, pos: usize },
    Stdin,
}

impl Input {
    fn read(&mut self, max: usize) -> Vec<u8> {
        let max = max.min(MAX_IO_CHUNK);
        match self {
            Input::Bytes { data, pos } => {
                let end = (*pos + max).min(data.len());
                let chunk = data[*pos..end].to_vec();
                *pos = end;
                chunk
            }
            Input::Stdin => {
                let mut buffer = vec![0u8; max];
                match std::io::stdin().read(&mut buffer) {
                    Ok(n) => {
                        buffer.truncate(n);
                        buffer
                    }
                    Err(_) => Vec::new(),
                }
            }
        }
    }
}

fn run_baremetal(path: &Path, input: Option<PathBuf>, max_steps: u64) -> ExitCode {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("rbrix: cannot read {}: {}", path.display(), err);
            return ExitCode::from(EXIT_ERROR);
        }
    };
    let image = match parse_elf32(&bytes) {
        Ok(image) => image,
        Err(err) => {
            eprintln!("rbrix: {}: {}", path.display(), err);
            return ExitCode::from(EXIT_ERROR);
        }
    };

    let mut bus = FlatBus::new(RAM_SIZE);
    for segment in &image.segments {
        if let Err(trap) = bus.write_bytes(segment.paddr, &segment.data) {
            eprintln!(
                "rbrix: segment at {:#010x} does not fit RAM ({})",
                segment.paddr,
                trap.name()
            );
            return ExitCode::from(EXIT_ERROR);
        }
        let bss = segment.memsz.saturating_sub(segment.data.len() as u32);
        if bss != 0 {
            let bss_addr = segment.paddr.wrapping_add(segment.data.len() as u32);
            if let Err(trap) = bus.zero(bss_addr, bss as usize) {
                eprintln!(
                    "rbrix: BSS at {:#010x} does not fit RAM ({})",
                    bss_addr,
                    trap.name()
                );
                return ExitCode::from(EXIT_ERROR);
            }
        }
    }

    let mut input = match input {
        Some(path) => match std::fs::read(&path) {
            Ok(data) => Input::Bytes { data, pos: 0 },
            Err(err) => {
                eprintln!("rbrix: cannot read input {}: {}", path.display(), err);
                return ExitCode::from(EXIT_ERROR);
            }
        },
        None => Input::Stdin,
    };

    let mut cpu = ldlt_arm_core::Cpu::new();
    cpu.set_pc(image.entry);
    cpu.regs[13] = STACK_TOP;
    cpu.regs[0] = 0;
    cpu.regs[1] = 0;
    cpu.regs[2] = 0;

    let mut gpu: Option<GpuDevice> = None;
    let mut retired_gpu_stats = Stats::default();

    let mut steps: u64 = 0;
    loop {
        if max_steps != 0 && steps >= max_steps {
            eprintln!(
                "rbrix: step limit {} reached at pc {:#010x}",
                max_steps,
                cpu.pc()
            );
            return ExitCode::from(EXIT_GUEST_FAULT);
        }
        match cpu.step(&mut bus) {
            Ok(_) => {
                steps += 1;
            }
            Err(Trap::Syscall(_)) => {
                steps += 1;
                let pc = cpu.pc();
                let number = cpu.regs[7];
                let return_value: i64 = match number {
                    3 => {
                        let fd = cpu.regs[0];
                        if fd != 0 {
                            -9 // EBADF
                        } else {
                            let buffer = cpu.regs[1];
                            let len = cpu.regs[2] as usize;
                            let chunk = input.read(len);
                            match bus.write_bytes(buffer, &chunk) {
                                Ok(()) => chunk.len() as i64,
                                Err(_) => -14, // EFAULT
                            }
                        }
                    }
                    4 => {
                        let fd = cpu.regs[0];
                        let buffer = cpu.regs[1];
                        let len = (cpu.regs[2] as usize).min(MAX_IO_CHUNK);
                        match bus.read_bytes(buffer, len) {
                            Ok(chunk) => {
                                let result = match fd {
                                    1 => {
                                        let mut out = std::io::stdout();
                                        out.write_all(&chunk).and_then(|_| out.flush())
                                    }
                                    2 => {
                                        let mut err = std::io::stderr();
                                        err.write_all(&chunk).and_then(|_| err.flush())
                                    }
                                    _ => {
                                        cpu.regs[0] = (-9i32) as u32;
                                        cpu.resume_at(pc.wrapping_add(4));
                                        continue;
                                    }
                                };
                                match result {
                                    Ok(()) => len as i64,
                                    Err(_) => -5, // EIO
                                }
                            }
                            Err(_) => -14, // EFAULT
                        }
                    }
                    400 => service_gpu(
                        &mut bus,
                        &mut gpu,
                        &mut retired_gpu_stats,
                        cpu.regs[0],
                        cpu.regs[1] as usize,
                        cpu.regs[2],
                        cpu.regs[3] as usize,
                        cpu.regs[4],
                        cpu.regs[5],
                    ) as i64,
                    248 => {
                        let status = cpu.regs[0];
                        if gpu_stats_enabled() {
                            let mut total = retired_gpu_stats;
                            if let Some(device) = &gpu {
                                total.accumulate(device.stats());
                            }
                            eprintln!("{}", format_gpu_stats("GPU stats", &total));
                        }
                        return ExitCode::from((status & 0xff) as u8);
                    }
                    other => {
                        eprintln!("rbrix: unsupported syscall {} at pc {:#010x}", other, pc);
                        -38 // ENOSYS
                    }
                };
                cpu.regs[0] = return_value as u32;
                cpu.resume_at(pc.wrapping_add(4));
            }
            Err(trap) => {
                eprintln!("rbrix: guest trap {} at pc {:#010x}", trap.name(), cpu.pc());
                return ExitCode::from(EXIT_GUEST_FAULT);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// GPU hypercall + host self-test
// ---------------------------------------------------------------------------

/// Validate and service `SYS_GPU_SUBMIT`. Returns the positive framebuffer
/// length or a negative errno exactly as it should be placed in `r0`.
#[allow(clippy::too_many_arguments)]
fn service_gpu(
    bus: &mut FlatBus,
    gpu: &mut Option<GpuDevice>,
    retired: &mut Stats,
    cmd_ptr: u32,
    cmd_len: usize,
    fb_ptr: u32,
    fb_len: usize,
    width: u32,
    height: u32,
) -> i32 {
    // Frozen validation order: caps -> length shape -> dimensions -> fb_len.
    if let Err(error) = validate_request(cmd_len, fb_len, width, height) {
        return error.errno();
    }
    let cmd = match bus.read_bytes(cmd_ptr, cmd_len) {
        Ok(bytes) => bytes,
        Err(_) => return -errno::EFAULT,
    };
    if bus.check_range(fb_ptr, fb_len).is_err() {
        return -errno::EFAULT;
    }

    // Recreate only when the requested dimensions change; keep cumulative
    // counters across recreations.
    if gpu.as_ref().map(GpuDevice::dimensions) != Some((width, height)) {
        if let Some(previous) = gpu.take() {
            retired.accumulate(previous.stats());
        }
        match GpuDevice::new(width, height) {
            Ok(device) => *gpu = Some(device),
            Err(error) => return error.errno(),
        }
    }

    let mut fb = vec![0u8; fb_len];
    let device = match gpu.as_mut() {
        Some(device) => device,
        None => return -errno::EIO,
    };
    match device.submit(&cmd, &mut fb) {
        Ok(written) => match bus.write_bytes(fb_ptr, &fb) {
            Ok(()) => written as i32,
            Err(_) => -errno::EFAULT,
        },
        Err(error) => error.errno(),
    }
}

fn gpu_stats_enabled() -> bool {
    std::env::var("ARM_RUN_GPU_STATS")
        .map(|value| value == "1")
        .unwrap_or(false)
}

fn format_gpu_stats(prefix: &str, stats: &Stats) -> String {
    format!(
        "{prefix} submits={} frames={} draws={} vertices={} fragments={} bytes={} cycles={}",
        stats.submits,
        stats.frames,
        stats.draws,
        stats.vertices,
        stats.fragments,
        stats.bytes,
        stats.cycles
    )
}

fn run_gpu_selftest(negative: bool) -> ExitCode {
    let mut writer = ldlt_gpu_protocol::Writer::<512>::new();
    if ldlt_gpu_protocol::write_reference_scene(&mut writer).is_err() {
        eprintln!("rbrix: GPU self-test command buffer is unexpectedly full");
        return ExitCode::from(EXIT_ERROR);
    }
    let mut cmd = writer.as_bytes().to_vec();
    if negative {
        // Corrupt the header RECT width (word index 8: CLEAR + op/x/y) to 129,
        // which is one pixel past the 128-wide framebuffer.
        let offset = (ldlt_gpu_protocol::CLEAR_WORDS + 3) * 4;
        cmd[offset..offset + 4].copy_from_slice(&129u32.to_le_bytes());
    }

    let mut device = match GpuDevice::new(128, 128) {
        Ok(device) => device,
        Err(error) => {
            eprintln!("rbrix: GPU self-test device creation failed: {error}");
            return ExitCode::from(EXIT_ERROR);
        }
    };
    let mut fb = vec![0u8; 128 * 128 * 4];
    match device.submit(&cmd, &mut fb) {
        Ok(written) => {
            if negative {
                eprintln!(
                    "rbrix: GPU negative self-test FAILED: corrupt stream was accepted ({written} bytes)"
                );
                return ExitCode::from(EXIT_ERROR);
            }
            let hash = ldlt_gpu_device::fnv1a64(&fb);
            println!("GPU bytes={written} frame hash 0x{hash:016x}");
            println!("GPU OK");
            println!("{}", format_gpu_stats("GPU stats", &device.stats()));
            ExitCode::SUCCESS
        }
        Err(error) => {
            if negative {
                eprintln!(
                    "rbrix: GPU negative self-test correctly rejected the corrupt stream (errno {})",
                    error.errno()
                );
                // The negative gate expects a non-zero exit from this mode.
                return ExitCode::from(EXIT_ERROR);
            }
            eprintln!(
                "rbrix: GPU self-test failed: {error} (errno {})",
                error.errno()
            );
            ExitCode::from(EXIT_ERROR)
        }
    }
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

/// Parse a hex (`0x...`) or decimal address.
fn parse_u32(value: &str) -> Option<u32> {
    let value = value.trim();
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else {
        value.parse().ok()
    }
}

fn usage(program: &str) {
    eprintln!("usage: {} [--root DIR] [--check]", program);
    eprintln!(
        "       {} --baremetal FILE [--input FILE] [--max-steps N]",
        program
    );
    eprintln!("       {} --boot [--root DIR] [--9p DIR] [--9p-tag TAG] [--net MODE] [--max-steps N] [--trace-pc [N]] [--realtime] [--trace-irq] [--stop-at-shell] [--atags [--cmdline STR]]", program);
    eprintln!(
        "       {} --gpu-selftest | --gpu-selftest-negative",
        program
    );
    eprintln!("  --root DIR       optional directory for explicit boot blobs");
    eprintln!("  --image FILE     boot mode: raw kernel Image (overrides --root lookup)");
    eprintln!("  --dtb FILE       boot mode: device tree blob (overrides --root lookup)");
    eprintln!("  --initramfs FILE boot mode: initramfs blob (overrides --root lookup)");
    eprintln!("  --initramfs-base ADDR boot mode: initramfs load address (hex)");
    eprintln!("  --check          validate the images and exit 0 (CI gate)");
    eprintln!("  --baremetal FILE load an ELF32 ET_EXEC image into flat RAM and run it");
    eprintln!("  --boot           boot a Linux image on arm-core + arm-devs");
    eprintln!("  --input FILE     feed the guest's stdin from FILE (scripted runs)");
    eprintln!(
        "  --max-steps N    stop after N instructions (default: baremetal {}, boot {})",
        DEFAULT_MAX_STEPS, DEFAULT_BOOT_MAX_STEPS
    );
    eprintln!(
        "  --trace-pc [N]   boot mode: log PC every N instructions (default {})",
        boot::DEFAULT_TRACE_PC_STRIDE
    );
    eprintln!("  --realtime       boot mode: use a host clock instead of 1 us/instruction");
    eprintln!("  --trace-irq      boot mode: log each delivered IRQ (steps and pc)");
    eprintln!("  --stop-at-shell  boot mode: exit 0 as soon as the guest prints ~ #");
    eprintln!("  --atags          boot mode: pre-device-tree kernel; ATAGS at 0x100, no DTB");
    eprintln!("  --cmdline STR    boot mode: ATAGS command line (requires --atags)");
    eprintln!("  --9p DIR         boot mode: export DIR to the guest");
    eprintln!("  --9p-tag TAG     boot mode: 9P tag (default share)");
    eprintln!("  --net MODE       boot mode: host network mode (user; default off)");
    eprintln!("  --gpu-selftest   render the host-only 128x128 reference scene and exit");
    eprintln!("  --gpu-selftest-negative  corrupt one command; must exit non-zero");
}

fn main() -> ExitCode {
    let mut args = std::env::args().peekable();
    let program = args.next().unwrap_or_else(|| "rbrix".to_string());
    let mut root = PathBuf::from(".");
    let mut dtb_path: Option<PathBuf> = None;
    let mut image_path: Option<PathBuf> = None;
    let mut initramfs_path: Option<PathBuf> = None;
    let mut initramfs_base: Option<u32> = None;
    let mut atags = false;
    let mut tag = String::from("share");
    let mut cmdline: Option<String> = None;
    let mut check = false;
    let mut boot_mode = false;
    let mut baremetal: Option<PathBuf> = None;
    let mut input: Option<PathBuf> = None;
    let mut max_steps: Option<u64> = None;
    let mut trace_pc: Option<u64> = None;
    let mut realtime = false;
    let mut trace_irq = false;
    let mut stop_at_shell = false;
    let mut share: Option<PathBuf> = None;
    let mut net: Option<String> = None;
    let mut gpu_selftest = false;
    let mut gpu_selftest_negative = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => match args.next() {
                Some(dir) => root = PathBuf::from(dir),
                None => {
                    eprintln!("rbrix: --root needs a directory");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--check" => check = true,
            "--dtb" => match args.next() {
                Some(path) => dtb_path = Some(PathBuf::from(path)),
                None => {
                    eprintln!("rbrix: --dtb needs a file");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--image" => match args.next() {
                Some(path) => image_path = Some(PathBuf::from(path)),
                None => {
                    eprintln!("rbrix: --image needs a file");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--initramfs" => match args.next() {
                Some(path) => initramfs_path = Some(PathBuf::from(path)),
                None => {
                    eprintln!("rbrix: --initramfs needs a file");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--initramfs-base" => match args.next().and_then(|value| parse_u32(&value)) {
                Some(value) => initramfs_base = Some(value),
                None => {
                    eprintln!("rbrix: --initramfs-base needs an address");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--boot" => boot_mode = true,
            "--atags" => atags = true,
            "--cmdline" => match args.next() {
                Some(value) => cmdline = Some(value),
                None => {
                    eprintln!("rbrix: --cmdline needs a string");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--gpu-selftest" => gpu_selftest = true,
            "--gpu-selftest-negative" => gpu_selftest_negative = true,
            "--baremetal" => match args.next() {
                Some(path) => baremetal = Some(PathBuf::from(path)),
                None => {
                    eprintln!("rbrix: --baremetal needs a file");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--input" => match args.next() {
                Some(path) => input = Some(PathBuf::from(path)),
                None => {
                    eprintln!("rbrix: --input needs a file");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--max-steps" => match args.next().and_then(|value| value.parse::<u64>().ok()) {
                Some(value) => max_steps = Some(value),
                None => {
                    eprintln!("rbrix: --max-steps needs a non-negative integer");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--trace-pc" => {
                let mut stride = boot::DEFAULT_TRACE_PC_STRIDE;
                if let Some(next) = args.peek() {
                    if let Ok(value) = next.as_str().parse::<u64>() {
                        stride = value.max(1);
                        args.next();
                    }
                }
                trace_pc = Some(stride);
            }
            "--realtime" => realtime = true,
            "--trace-irq" => trace_irq = true,
            "--stop-at-shell" => stop_at_shell = true,
            "--9p" => match args.next() {
                Some(dir) => share = Some(PathBuf::from(dir)),
                None => {
                    eprintln!("rbrix: --9p needs a directory");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--9p-tag" => match args.next() {
                Some(value) => tag = value,
                None => {
                    eprintln!("rbrix: --9p-tag needs a tag");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "--net" => match args.next() {
                Some(value) => net = Some(value),
                None => {
                    eprintln!("rbrix: --net needs a mode (supported: user)");
                    return ExitCode::from(EXIT_ERROR);
                }
            },
            "-h" | "--help" => {
                usage(&program);
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("rbrix: unknown argument {:?}", other);
                usage(&program);
                return ExitCode::from(EXIT_ERROR);
            }
        }
    }

    if let Some(mode) = net.as_deref() {
        if mode != "user" {
            eprintln!("rbrix: unsupported --net mode {:?} (supported: user)", mode);
            return ExitCode::from(EXIT_ERROR);
        }
    }

    if boot_mode {
        if check || baremetal.is_some() {
            eprintln!("rbrix: --boot is mutually exclusive with --check and --baremetal");
            return ExitCode::from(EXIT_ERROR);
        }
        if input.is_some() {
            eprintln!("rbrix: --input is only valid with --baremetal");
            return ExitCode::from(EXIT_ERROR);
        }
        if atags && dtb_path.is_some() {
            eprintln!("rbrix: --atags and --dtb are mutually exclusive");
            return ExitCode::from(EXIT_ERROR);
        }
        if cmdline.is_some() && !atags {
            eprintln!("rbrix: --cmdline requires --atags");
            return ExitCode::from(EXIT_ERROR);
        }
        let options = boot::BootOptions {
            root,
            dtb: dtb_path,
            image: image_path,
            initramfs: initramfs_path,
            initramfs_base,
            atags,
            cmdline,
            max_steps: max_steps.unwrap_or(DEFAULT_BOOT_MAX_STEPS),
            trace_pc,
            realtime,
            trace_irq,
            share,
            tag,
            stop_at_shell,
            net,
        };
        return ExitCode::from(boot::run(&options));
    }
    if trace_pc.is_some()
        || realtime
        || trace_irq
        || stop_at_shell
        || share.is_some()
        || net.is_some()
        || dtb_path.is_some()
        || image_path.is_some()
        || initramfs_path.is_some()
        || initramfs_base.is_some()
        || atags
        || cmdline.is_some()
    {
        eprintln!(
            "rbrix: boot-only options (--trace-pc, --realtime, --trace-irq, \
             --stop-at-shell, --9p, --9p-tag, --net, --image, --dtb, --initramfs, \
             --initramfs-base, --atags, --cmdline) require --boot"
        );
        return ExitCode::from(EXIT_ERROR);
    }
    if gpu_selftest && gpu_selftest_negative {
        eprintln!("rbrix: --gpu-selftest and --gpu-selftest-negative are mutually exclusive");
        return ExitCode::from(EXIT_ERROR);
    }
    if gpu_selftest || gpu_selftest_negative {
        if baremetal.is_some() || check || input.is_some() || boot_mode {
            eprintln!("rbrix: GPU self-test modes do not accept other run modes");
            return ExitCode::from(EXIT_ERROR);
        }
        return run_gpu_selftest(gpu_selftest_negative);
    }
    let max_steps = max_steps.unwrap_or(DEFAULT_MAX_STEPS);
    if let Some(path) = baremetal {
        if check {
            eprintln!("rbrix: --check and --baremetal are mutually exclusive");
            return ExitCode::from(EXIT_ERROR);
        }
        return run_baremetal(&path, input, max_steps);
    }
    if input.is_some() {
        eprintln!("rbrix: --input is only valid with --baremetal");
        return ExitCode::from(EXIT_ERROR);
    }

    let (bus, loaded) = match load(&root) {
        Ok(value) => value,
        Err(err) => {
            eprintln!("rbrix: {}", err);
            return ExitCode::from(EXIT_ERROR);
        }
    };
    let magic = match validate(&bus, &loaded) {
        Ok(magic) => magic,
        Err(err) => {
            eprintln!("rbrix: {}", err);
            return ExitCode::from(EXIT_ERROR);
        }
    };

    print_summary(&root, &bus, &loaded, magic);

    if check {
        println!("check: ok");
        return ExitCode::SUCCESS;
    }

    eprintln!(
        "rbrix: images loaded, but this loader mode does not execute them; \
         use --boot for the CPU/device boot path (B19)"
    );
    ExitCode::from(EXIT_NOT_PORTED)
}
