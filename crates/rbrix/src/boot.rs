//! `--boot`: run a Linux image on the Rust machine.
//!
//! The boot protocol, blob placement, ATAGS builder, DTB validation, trap
//! policy, and run loop live in [`ldlt_arm_linux`]. This module keeps the
//! CLI-facing pieces: [`BootOptions`], file resolution and loading, marker
//! scanning / stop reporting, and host stdin forwarding.
//!
//! ```text
//! r0 = 0                 (must be zero)
//! r1 = 2272              (arch/arm/tools/mach-types: vexpress)
//! r2 = 0x0000_0100       (physical address of the DTB, or ATAGS)
//! pc = 0x0000_8000       (raw ARM Image entry)
//! CPSR = SVC mode, I/F set, MMU off
//! ```
//!
//! Blob placement:
//!
//! ```text
//! 0x0000_0100  DTB (or ATAGS)
//! 0x0000_8000  Image
//! 0x0080_0000  initramfs (profile default; 2.6 and newer kernels use 16 MiB)
//! ```
//!
//! Deterministic guest time uses `now_ns = steps * NS_PER_INSTRUCTION`
//! (1000 ns by default). `--realtime` replaces that timestamp with a monotonic
//! host clock. Devices and IRQs are sampled every 64 instructions.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::Instant;

use ldlt_arm_core::Trap;
use ldlt_arm_linux::{
    BlobKind, Fault, RunStatus, Runner, ATAGS_BASE, DTB_BASE, IMAGE_BASE, MACHINE_ID, POLL_STRIDE,
    PROFILES,
};

use crate::hostfs::StdHostFs;
use crate::net::UserNet;

/// Guest RAM backing for the machine.
const RAM_SIZE: usize = 128 * 1024 * 1024;

/// How much recent UART output to keep for marker scanning / the summary.
const UART_TAIL: usize = 1024;

/// Keep consuming guest output for this many steps after `Kernel panic` so the
/// panic reason line can distinguish an intentional PID-1 exit from a crash.
const PANIC_GRACE_STEPS: u64 = 200_000;

/// Exit code when the guest traps in a way the runner cannot vector.
const EXIT_GUEST_FAULT: u8 = 4;
/// Usage / load / validation error.
const EXIT_ERROR: u8 = 2;

/// Default `--trace-pc` cadence.
pub const DEFAULT_TRACE_PC_STRIDE: u64 = 1_000_000;

/// Emulated-instruction cadence for host-side network socket polling when
/// `--net user` is enabled. Frames from the guest are still drained and
/// queued RX frames are retried on every outer loop slice.
const NET_POLL_STRIDE: u64 = 8192;

/// Boot-loop configuration from the CLI.
pub struct BootOptions {
    pub root: PathBuf,
    /// Optional explicit boot-blob paths. When `None`, the file is resolved
    /// relative to `root` using its canonical name.
    pub dtb: Option<PathBuf>,
    pub image: Option<PathBuf>,
    pub initramfs: Option<PathBuf>,
    /// Optional override for the initramfs load address.
    pub initramfs_base: Option<u32>,
    /// Boot a pre-device-tree kernel: no DTB, ATAGS at [`ATAGS_BASE`] and
    /// `r2` pointing at them. The DTB blob is not loaded or validated.
    pub atags: bool,
    /// ATAGS command line (defaults to the generated `console=... mem=...`).
    pub cmdline: Option<String>,
    pub max_steps: u64,
    pub trace_pc: Option<u64>,
    pub realtime: bool,
    pub trace_irq: bool,
    /// Optional host directory exported to the guest via the Rust virtio-9p
    /// device. `tag` selects the 9P tag; Brix Linux builds use `share`.
    pub share: Option<PathBuf>,
    pub tag: String,
    /// Stop as soon as the guest prints `~ #`. Off by default so scripted gates
    /// can opt in.
    pub stop_at_shell: bool,
    /// Host network mode (`user` enables the rootless user-mode backend).
    /// `None` leaves the guest NIC absent.
    pub net: Option<String>,
}

struct BlobSpec {
    label: &'static str,
    base: u32,
    kind: BlobKind,
}

const BLOBS: [BlobSpec; 3] = [
    BlobSpec {
        label: "dtb",
        base: DTB_BASE,
        kind: BlobKind::Dtb,
    },
    BlobSpec {
        label: "image",
        base: IMAGE_BASE,
        kind: BlobKind::Image,
    },
    BlobSpec {
        label: "initramfs",
        base: 0x0080_0000,
        kind: BlobKind::Initramfs,
    },
];

/// Marker detected in the guest UART stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    Shell,
    Panic,
    InitExit,
    PowerDown,
    SystemHalted,
}

impl Marker {
    const fn text(self) -> &'static str {
        match self {
            Marker::Shell => "~ #",
            Marker::Panic => "Kernel panic",
            // `exit` in the guest kills PID 1 (init is `sh`); treat this as a
            // clean detach, not a failure.
            Marker::InitExit => "Attempted to kill init",
            Marker::PowerDown => "Power down",
            Marker::SystemHalted => "System halted",
        }
    }
}

const MARKERS: [Marker; 5] = [
    Marker::InitExit,
    Marker::Panic,
    Marker::PowerDown,
    Marker::SystemHalted,
    Marker::Shell,
];

// ---------------------------------------------------------------------------
// Boot entry point
// ---------------------------------------------------------------------------

/// Load the boot blobs and run the guest. Returns the process exit code.
pub fn run(opts: &BootOptions) -> u8 {
    // 2.6 is the only ATAGS profile; device-tree boots use the default 3.19
    // profile so the initramfs base and RAM defaults match the browser table.
    let profile = if opts.atags { PROFILES[0] } else { PROFILES[1] };

    let mut runner = match &opts.share {
        Some(dir) => match StdHostFs::new(dir) {
            Ok(host) => {
                eprintln!(
                    "rbrix: 9p share {} -> tag {} (Rust virtio-9p)",
                    host.root().display(),
                    opts.tag
                );
                Runner::with_9p(profile, RAM_SIZE, Box::new(host), opts.tag.as_bytes())
            }
            Err(err) => {
                eprintln!("rbrix: cannot open 9p share {}: {}", dir.display(), err);
                return EXIT_ERROR;
            }
        },
        None => Runner::new(profile, RAM_SIZE),
    };

    let mut user_net = match opts.net.as_deref() {
        None => None,
        Some("user") => {
            let net = UserNet::new();
            let mac = net.guest_mac();
            runner.install_net(mac);
            eprintln!(
                "rbrix: net user-mode (guest MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x})",
                mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
            );
            Some(net)
        }
        Some(other) => {
            eprintln!(
                "rbrix: unsupported --net mode {:?} (supported: user)",
                other
            );
            return EXIT_ERROR;
        }
    };

    let initramfs_base = opts.initramfs_base.unwrap_or(profile.initramfs_base);
    if let Err(err) = runner.set_initramfs_base(initramfs_base) {
        eprintln!("rbrix: initramfs base: {}", err);
        return EXIT_ERROR;
    }

    for spec in &BLOBS {
        // ATAGS boot has no device tree. (2.6 VExpress is a board file.)
        if opts.atags && spec.kind == BlobKind::Dtb {
            continue;
        }
        let override_path = match spec.kind {
            BlobKind::Dtb => opts.dtb.as_ref(),
            BlobKind::Image => opts.image.as_ref(),
            BlobKind::Initramfs => opts.initramfs.as_ref(),
        };
        let path = match override_path {
            Some(path) => path.clone(),
            None => {
                let file = match spec.kind {
                    BlobKind::Dtb => profile.dtb_name,
                    BlobKind::Image => Some(profile.image_name),
                    BlobKind::Initramfs => Some(profile.initramfs_name),
                };
                match file {
                    Some(file) => opts.root.join(file),
                    None => {
                        eprintln!("rbrix: {} requires --image/--dtb/--initramfs", spec.label);
                        return EXIT_ERROR;
                    }
                }
            }
        };
        let base = if spec.kind == BlobKind::Initramfs {
            initramfs_base
        } else {
            spec.base
        };
        let data = match std::fs::read(&path) {
            Ok(data) if !data.is_empty() => data,
            Ok(_) => {
                eprintln!("rbrix: {} is empty", path.display());
                return EXIT_ERROR;
            }
            Err(err) => {
                eprintln!("rbrix: cannot read {}: {}", path.display(), err);
                return EXIT_ERROR;
            }
        };
        if let Err(err) = runner.load(spec.kind, &data) {
            eprintln!(
                "rbrix: {} at {:#010x} could not be loaded: {}",
                spec.label, base, err
            );
            return EXIT_ERROR;
        }
        eprintln!(
            "rbrix: boot loaded {:<9} {:#010x}  {:>10} bytes",
            spec.label,
            base,
            data.len()
        );
    }

    if opts.atags {
        if let Some(cmdline) = &opts.cmdline {
            runner.set_cmdline(cmdline.clone());
        }
        let cmdline = opts
            .cmdline
            .clone()
            .unwrap_or_else(|| ldlt_arm_linux::atags_command_line(runner.ram_mb()));
        eprintln!(
            "rbrix: boot ATAGS at {:#010x}: mem {} MiB, initrd {:#010x}, cmdline {:?}",
            ATAGS_BASE,
            runner.ram_mb(),
            initramfs_base,
            cmdline
        );
    }

    if let Err(err) = runner.boot() {
        eprintln!("rbrix: boot failed: {}", err);
        return EXIT_ERROR;
    }

    let step_limit = if opts.max_steps == 0 {
        "unlimited".to_string()
    } else {
        format!("{} steps max", opts.max_steps)
    };
    eprintln!(
        "rbrix: boot starting at pc {:#010x} (r1={}, {}, mem {} MiB, {}, {})",
        runner.pc(),
        MACHINE_ID,
        if opts.atags {
            format!("atags={:#010x}", ATAGS_BASE)
        } else {
            format!("dtb={:#010x}", DTB_BASE)
        },
        runner.ram_mb(),
        step_limit,
        if opts.realtime {
            "realtime"
        } else {
            "deterministic"
        }
    );

    run_loop(runner, opts, user_net.take())
}

/// Host-side network pump for `--net user`.
struct NetPump {
    net: UserNet,
    rx_pending: VecDeque<Vec<u8>>,
    last_poll: Option<u64>,
}

impl NetPump {
    fn new(net: UserNet) -> Self {
        Self {
            net,
            rx_pending: VecDeque::new(),
            last_poll: None,
        }
    }

    /// Move frames in both directions. Draining guest TX and retrying queued
    /// RX are cheap in-memory operations done every slice; host socket polling
    /// is throttled to [`NET_POLL_STRIDE`] steps unless the guest transmitted.
    fn pump(&mut self, runner: &mut Runner, steps: u64) {
        let mut saw_tx = false;
        while let Some(frame) = runner.take_net_tx_frame() {
            self.net.handle_tx_frame(&frame);
            saw_tx = true;
        }

        let due = saw_tx
            || self
                .last_poll
                .map_or(true, |last| steps.saturating_sub(last) >= NET_POLL_STRIDE);
        if due {
            self.rx_pending.extend(self.net.poll());
            self.last_poll = Some(steps);
        }

        while let Some(frame) = self.rx_pending.front() {
            if !runner.push_net_rx_frame(frame) {
                break;
            }
            self.rx_pending.pop_front();
        }
    }
}

fn run_loop(mut runner: Runner, opts: &BootOptions, user_net: Option<UserNet>) -> u8 {
    let mut net_pump = user_net.map(NetPump::new);
    let stdin = spawn_stdin_reader();
    let mut stdin_closed = false;
    let start = Instant::now();

    let mut stdout = std::io::stdout();
    let mut tail: Vec<u8> = Vec::with_capacity(UART_TAIL);

    let mut shell_seen = false;
    let mut shell_prompt_ready = false;
    let mut panic_at: Option<u64> = None;
    let mut stdin_line: Vec<u8> = Vec::new();
    runner.set_irq_trace(opts.trace_irq);

    let stop_reason;

    loop {
        let steps = runner.steps();
        if opts.max_steps != 0 && steps >= opts.max_steps {
            eprintln!(
                "rbrix: step limit {} reached at pc {:#010x}",
                opts.max_steps,
                runner.pc()
            );
            stop_reason = StopReason::StepLimit;
            break;
        }

        // Host input -> UART RX. Never blocks the guest. Input latency of a few
        // hundred simulated microseconds is irrelevant, so batch it with the
        // device poll instead of taking a channel lock every instruction. Lines
        // are forwarded whole. A bare `exit` at the base init shell prompt
        // detaches from the emulator instead of killing guest PID 1; when
        // another interactive program (oc.sh, a nested /shell, etc.) is
        // running, forward `exit` to it normally.
        if !stdin_closed && steps % POLL_STRIDE == 0 {
            let mut detach = false;
            loop {
                match stdin.try_recv() {
                    Ok(bytes) => {
                        for &byte in &bytes {
                            if byte == b'\n' {
                                if forward_stdin_line(&stdin_line, &mut runner, shell_prompt_ready)
                                {
                                    detach = true;
                                } else {
                                    shell_prompt_ready = false;
                                }
                                stdin_line.clear();
                            } else {
                                stdin_line.push(byte);
                            }
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        stdin_closed = true;
                        break;
                    }
                }
            }
            if detach {
                stop_reason = StopReason::UserDetach;
                break;
            }
        }

        if let Some(stride) = opts.trace_pc {
            if stride != 0 && steps % stride == 0 {
                eprintln!(
                    "rbrix: trace step {} pc {:#010x} cpsr {:#010x}",
                    steps,
                    runner.pc(),
                    runner.cpsr()
                );
            }
        }

        // Sample stdin/trace output every 64 instructions. A finer --trace-pc
        // stride shrinks the slice so the trace cadence is preserved.
        let mut chunk = POLL_STRIDE;
        if let Some(stride) = opts.trace_pc {
            chunk = chunk.min(stride.max(1));
        }
        if opts.max_steps != 0 {
            chunk = chunk.min(opts.max_steps - steps);
        }

        let status = if opts.realtime {
            runner.run_with_clock(chunk, |_| start.elapsed().as_nanos() as u64)
        } else {
            runner.run(chunk)
        };

        if let Some(pump) = net_pump.as_mut() {
            let now_steps = runner.steps();
            pump.pump(&mut runner, now_steps);
        }

        for event in runner.take_irq_events() {
            eprintln!(
                "rbrix: irq delivered steps={} pc={:#010x}",
                event.steps, event.pc
            );
        }

        let (marker, wrote_uart) = drain_uart(&mut runner, &mut stdout, &mut tail);
        if wrote_uart {
            shell_prompt_ready = at_init_shell_prompt(&tail);
        }
        if let Some(marker) = marker {
            // A trap-stopping fault can produce output in the same slice; report
            // the fault first so the summary reflects the stopping state.
            if status == RunStatus::Fault {
                report_fault(&runner);
                print_summary(&runner, &tail);
                return EXIT_GUEST_FAULT;
            }
            match marker {
                Marker::InitExit => {
                    stop_reason = StopReason::Marker(marker);
                    break;
                }
                Marker::Panic => {
                    // Linux writes `Kernel panic` before the reason; give the
                    // rest of the line a short window so an intentional `exit`
                    // (`Attempted to kill init`) can be classified as a clean
                    // detach instead of a crash.
                    if panic_at.is_none() {
                        panic_at = Some(runner.steps());
                    }
                }
                Marker::Shell if !opts.stop_at_shell => {
                    // Interactive mode: reaching the prompt is a milestone, not
                    // a stop. Keep the shell alive and wait for stdin.
                    if !shell_seen {
                        shell_seen = true;
                        eprintln!("rbrix: guest shell reached (continuing; Ctrl-] to detach)");
                    }
                }
                other => {
                    stop_reason = StopReason::Marker(other);
                    break;
                }
            }
        } else if status == RunStatus::Fault {
            report_fault(&runner);
            print_summary(&runner, &tail);
            return EXIT_GUEST_FAULT;
        }

        if let Some(at) = panic_at {
            if runner.steps().saturating_sub(at) > PANIC_GRACE_STEPS {
                stop_reason = StopReason::Marker(Marker::Panic);
                break;
            }
        }
    }

    // Final drain so nothing is lost.
    if !matches!(stop_reason, StopReason::Marker(_)) {
        let _ = drain_uart(&mut runner, &mut stdout, &mut tail);
    }

    match stop_reason {
        StopReason::Marker(Marker::Shell) => {
            print_summary(&runner, &tail);
            eprintln!("rbrix: guest shell reached");
            0
        }
        StopReason::Marker(Marker::InitExit) => {
            eprintln!("rbrix: guest init exited (PID 1); detaching cleanly");
            0
        }
        StopReason::UserDetach => {
            eprintln!("rbrix: detached");
            0
        }
        StopReason::Marker(Marker::PowerDown) | StopReason::Marker(Marker::SystemHalted) => {
            eprintln!("rbrix: guest powered down cleanly");
            0
        }
        StopReason::Marker(Marker::Panic) => {
            print_summary(&runner, &tail);
            eprintln!("rbrix: guest kernel panic");
            EXIT_GUEST_FAULT
        }
        StopReason::StepLimit => {
            print_summary(&runner, &tail);
            EXIT_GUEST_FAULT
        }
    }
}

enum StopReason {
    Marker(Marker),
    UserDetach,
    StepLimit,
}

/// Forward one complete stdin line to the guest UART. Returns true when the
/// guest is sitting at the base init shell prompt and the line requests a
/// host-side detach (`exit`/`logout`) so the guest never sees the
/// PID-1-killing command. Other prompts receive the line unchanged.
fn forward_stdin_line(line: &[u8], runner: &mut Runner, at_base_shell: bool) -> bool {
    let start = line
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(line.len());
    let end = line
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);
    let trimmed = &line[start..end];
    if at_base_shell && (trimmed == b"exit" || trimmed == b"logout") {
        return true;
    }
    runner.push_console_input(line);
    runner.push_console_input(b"\n");
    false
}

/// True when recent guest output ends at the initramfs `/init` shell prompt
/// (`PS1='~ # '`). Nested shells and oc.sh have different prompts, so bare
/// `exit` should be delivered to those programs instead of detaching rbrix.
fn at_init_shell_prompt(tail: &[u8]) -> bool {
    let text = String::from_utf8_lossy(tail);
    text.trim_end().ends_with("~ #")
}

fn report_fault(runner: &Runner) {
    match runner.fault() {
        Some(Fault::UndefinedRepeat { pc, inst, repeats }) => eprintln!(
            "rbrix: undefined instruction repeats at pc {:#010x} inst {:#010x} \
             ({} times) — no progress, stopping",
            pc, inst, repeats
        ),
        Some(Fault::Trap {
            trap:
                Trap::Coprocessor {
                    coproc,
                    opc1,
                    crn,
                    crm,
                    opc2,
                    rd,
                    read,
                },
            pc,
            inst,
        }) => eprintln!(
            "rbrix: cpu trap coprocessor at pc {:#010x} inst {:#010x}: {} p{}, opc1={}, \
             r{}, c{}, c{}, {}, opc2={} — unsupported CP15 access",
            pc,
            inst,
            if read { "MRC" } else { "MCR" },
            coproc,
            opc1,
            rd,
            crn,
            crm,
            if read { "read" } else { "write" },
            opc2
        ),
        Some(Fault::Trap { trap, pc, inst }) => eprintln!(
            "rbrix: cpu trap {} at pc {:#010x} inst {:#010x} — run stopped",
            trap.name(),
            pc,
            inst
        ),
        None => eprintln!(
            "rbrix: run stopped at pc {:#010x} with no fault recorded",
            runner.pc()
        ),
    }
}

// ---------------------------------------------------------------------------
// UART / markers
// ---------------------------------------------------------------------------

/// Drain UART TX to stdout, keeping a short tail for marker scanning.
/// Returns the detected marker (if any) and whether new UART bytes arrived.
fn drain_uart(
    runner: &mut Runner,
    stdout: &mut std::io::Stdout,
    tail: &mut Vec<u8>,
) -> (Option<Marker>, bool) {
    let mut wrote = false;
    runner.drain_uart(|bytes| {
        wrote = true;
        let _ = stdout.write_all(bytes);
        let _ = stdout.flush();
        tail.extend_from_slice(bytes);
    });
    if !wrote {
        // Hot path: no output means nothing new to scan. Doing the marker scan
        // unconditionally made the per-instruction cost dominate the boot.
        return (None, false);
    }
    if tail.len() > UART_TAIL {
        let excess = tail.len() - UART_TAIL;
        tail.drain(..excess);
    }

    let marker = MARKERS
        .into_iter()
        .find(|marker| contains(tail, marker.text().as_bytes()));
    (marker, true)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn print_summary(runner: &Runner, tail: &[u8]) {
    eprintln!("rbrix: boot summary");
    eprintln!("  steps: {}", runner.steps());
    eprintln!("  pc:    {:#010x}", runner.pc());
    eprintln!("  cpsr:  {:#010x}", runner.cpsr());
    eprintln!("  traps: {}", runner.counts().summary());
    let last_line = clean_tail_line(tail);
    if last_line.is_empty() {
        eprintln!("  uart:  (no output)");
    } else {
        eprintln!("  uart (last line): {:?}", last_line);
    }
}

/// Keep the summary's UART excerpt readable even when the guest was drawing a
/// full-screen TUI with ANSI cursor positioning.
fn clean_tail_line(tail: &[u8]) -> String {
    let text = String::from_utf8_lossy(tail);
    let line = text.lines().last().unwrap_or("");
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            } else {
                let _ = chars.next();
            }
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    let count = out.chars().count();
    if count > 160 {
        let tail: String = out.chars().skip(count - 160).collect();
        format!("...{tail}")
    } else {
        out
    }
}

// ---------------------------------------------------------------------------
// stdin
// ---------------------------------------------------------------------------

/// Read host stdin on a background thread and forward chunks over a channel.
/// EOF (or a read error) drops the sender, which the loop sees as
/// `Disconnected`.
fn spawn_stdin_reader() -> Receiver<Vec<u8>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buffer = [0u8; 256];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buffer[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::{at_init_shell_prompt, clean_tail_line};

    #[test]
    fn detects_init_shell_prompt() {
        assert!(at_init_shell_prompt(b"boot output\n~ # "));
        assert!(at_init_shell_prompt(b"~ #"));
        assert!(at_init_shell_prompt(b"\x1b[?1049l~ # "));
    }

    #[test]
    fn ignores_nested_shell_and_oc_prompts() {
        assert!(!at_init_shell_prompt(b"oc-shell[/root/work] # "));
        assert!(!at_init_shell_prompt(b"you> "));
        assert!(!at_init_shell_prompt(b"~ # ls\n"));
        assert!(!at_init_shell_prompt(b""));
    }

    #[test]
    fn cleans_summary_tail() {
        assert_eq!(
            clean_tail_line(b"\x1b[1;36mOPENCODE\x1b[0m\n\x1b[24;1Hyou> "),
            "you> "
        );
        let long = vec![b'x'; 300];
        let cleaned = clean_tail_line(&long);
        assert!(cleaned.starts_with("..."));
        assert_eq!(cleaned.chars().count(), 163);
    }
}
