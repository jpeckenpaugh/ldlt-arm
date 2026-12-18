//! Lodolite System Manager for the serial ttyAMA0 console.
//!
//! Replaces the earlier Lodolite Loader menu with a small live status panel:
//! Brix desktop process stats, system memory/load/uptime, and virtual GPU
//! framebuffer counters. It refreshes once per host-wall second for 15 seconds
//! and then pauses until a key is pressed, so it does not loop forever on the
//! emulated A32 guest. Keys: S interactive shell, G game appliance, P pause,
//! R resume/refresh.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::process::{Command, Stdio};
use std::ptr::{null_mut, read_volatile};
use std::time::Instant;

const GPU_BASE: u32 = 0x1002_0000;
const GPU_MAP_LEN: usize = 4096;
const GPU_MAGIC_OFFSET: usize = 0x0000;
const GPU_MAGIC: u32 = 0x5849_5242;
const GPU_WIDTH_OFFSET: usize = 0x0008;
const GPU_HEIGHT_OFFSET: usize = 0x000c;
const GPU_STRIDE_OFFSET: usize = 0x0010;
const GPU_COMMIT_SEQ_OFFSET: usize = 0x0020;
const GPU_HOST_MS_OFFSET: usize = 0x0024;
const GPU_INPUT_HEAD_OFFSET: usize = 0x100;
const GPU_INPUT_TAIL_OFFSET: usize = 0x104;

const REFRESH_MS: u32 = 1000;
const LIVE_WINDOW_MS: u32 = 15_000;
const POLL_LIVE_MS: i32 = 40;
const POLL_PAUSED_MS: i32 = 1000;
const LOOKAHEAD_MS: i32 = 30;
const TIOCGWINSZ: u32 = 0x5413;

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 1;

extern "C" {
    fn mknod(pathname: *const i8, mode: u32, dev: u32) -> i32;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
    fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> isize;
    fn ioctl(fd: i32, request: u32, arg: *mut c_void) -> i32;
}

#[repr(C)]
struct WinSize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

const POLLIN: i16 = 1;

struct Device {
    ptr: *mut u8,
}

impl Device {
    fn open() -> Option<Self> {
        // Brix normally creates /dev/mem during startup, but the manager may
        // race it; create the node ourselves if needed.
        let path = b"/dev/mem\0";
        let _ = unsafe { mknod(path.as_ptr() as *const i8, 0o020600, (1 << 8) | 1) };
        let file = OpenOptions::new().read(true).write(true).open("/dev/mem").ok()?;
        let ptr = unsafe {
            mmap(
                null_mut(),
                GPU_MAP_LEN,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                file.as_raw_fd(),
                i64::from(GPU_BASE),
            )
        };
        if ptr as isize == -1 {
            return None;
        }
        let dev = Self {
            ptr: ptr.cast::<u8>(),
        };
        if dev.read_u32(GPU_MAGIC_OFFSET) != GPU_MAGIC {
            return None;
        }
        Some(dev)
    }

    fn read_u32(&self, offset: usize) -> u32 {
        unsafe { read_volatile(self.ptr.add(offset).cast::<u32>()) }
    }

    fn snapshot(&self) -> FbInfo {
        let width = self.read_u32(GPU_WIDTH_OFFSET);
        let height = self.read_u32(GPU_HEIGHT_OFFSET);
        let stride = self.read_u32(GPU_STRIDE_OFFSET);
        let seq = self.read_u32(GPU_COMMIT_SEQ_OFFSET);
        let host_ms = self.read_u32(GPU_HOST_MS_OFFSET);
        let head = self.read_u32(GPU_INPUT_HEAD_OFFSET);
        let tail = self.read_u32(GPU_INPUT_TAIL_OFFSET);
        FbInfo {
            width,
            height,
            stride,
            seq,
            host_ms,
            input_depth: tail.wrapping_sub(head).min(64),
        }
    }
}

#[derive(Clone, Copy)]
struct FbInfo {
    width: u32,
    height: u32,
    stride: u32,
    seq: u32,
    host_ms: u32,
    input_depth: u32,
}

struct ProcStat {
    pid: u32,
    state: char,
    rss_kb: u64,
    cpu_ticks: u64,
    threads: u64,
}

struct MemInfo {
    total_kb: u64,
    free_kb: u64,
    buffers_kb: u64,
    cached_kb: u64,
}

struct Sample {
    fb: Option<FbInfo>,
    brix: Option<ProcStat>,
    mem: MemInfo,
    load: String,
    uptime: f64,
    procs: usize,
    osrelease: String,
    fps: Option<f64>,
    cpu_pct: Option<f64>,
}

struct PrevSample {
    host_ms: u32,
    seq: u32,
    cpu_ticks: u64,
    uptime: f64,
}

fn find_brix() -> Option<u32> {
    let entries = fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
            continue;
        };
        let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if comm.trim() == "brix" {
            return Some(pid);
        }
        let cmd = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let cmd = String::from_utf8_lossy(&cmd);
        if cmd.split('\0').any(|arg| arg.ends_with("/brix")) {
            return Some(pid);
        }
    }
    None
}

fn read_proc_stat(pid: u32) -> Option<ProcStat> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.rfind(')')?;
    let fields: Vec<&str> = stat[close + 2..].split_whitespace().collect();
    if fields.len() < 22 {
        return None;
    }
    let state = fields[0].chars().next()?;
    let utime = fields[11].parse::<u64>().ok()?;
    let stime = fields[12].parse::<u64>().ok()?;
    let threads = fields[17].parse::<u64>().ok()?;
    let rss_pages = fields[21].parse::<i64>().unwrap_or(0).max(0) as u64;
    Some(ProcStat {
        pid,
        state,
        rss_kb: rss_pages * 4,
        cpu_ticks: utime + stime,
        threads,
    })
}

fn read_meminfo() -> MemInfo {
    let mut info = MemInfo {
        total_kb: 0,
        free_kb: 0,
        buffers_kb: 0,
        cached_kb: 0,
    };
    if let Ok(text) = fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            let Some((key, rest)) = line.split_once(':') else {
                continue;
            };
            let Some(value) = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok()) else {
                continue;
            };
            match key {
                "MemTotal" => info.total_kb = value,
                "MemFree" => info.free_kb = value,
                "Buffers" => info.buffers_kb = value,
                "Cached" => info.cached_kb = value,
                _ => {}
            }
        }
    }
    info
}

fn read_load() -> String {
    let raw = fs::read_to_string("/proc/loadavg").unwrap_or_default();
    raw.split_whitespace().take(3).collect::<Vec<_>>().join(" ")
}

fn read_uptime() -> f64 {
    fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn read_osrelease() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .unwrap_or_else(|_| "?".to_string())
        .trim()
        .to_string()
}

fn count_procs() -> usize {
    fs::read_dir("/proc")
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_name().to_string_lossy().parse::<u32>().is_ok())
                .count()
        })
        .unwrap_or(0)
}

fn host_now(device: &Option<Device>, fallback_start: Instant) -> Option<u32> {
    match device {
        // 0 means the JS hypervisor has not published host time yet. Waiting
        // for the first nonzero value keeps the live window anchored to wall
        // time instead of a bogus jump from 0 to Date.now().
        Some(dev) => {
            let ms = dev.snapshot().host_ms;
            (ms != 0).then_some(ms)
        }
        None => Some((fallback_start.elapsed().as_millis() as u32).saturating_add(1)),
    }
}

fn collect_sample(device: &Option<Device>, prev: Option<&PrevSample>) -> (Sample, PrevSample) {
    let fb = device.as_ref().map(Device::snapshot);
    let brix_pid = find_brix();
    let brix = brix_pid.and_then(read_proc_stat);
    let uptime = read_uptime();
    let host_ms = fb.map(|f| f.host_ms).unwrap_or(0);
    let seq = fb.map(|f| f.seq).unwrap_or(0);
    let mut fps = None;
    let mut cpu_pct = None;
    if let Some(p) = prev {
        let dh = host_ms.wrapping_sub(p.host_ms);
        if dh > 0 && dh < 5000 {
            if let Some(f) = fb {
                let ds = f.seq.wrapping_sub(p.seq);
                fps = Some(ds as f64 * 1000.0 / dh as f64);
            }
            if let Some(pr) = &brix {
                let du = uptime - p.uptime;
                if du > 0.02 {
                    let dt = pr.cpu_ticks.saturating_sub(p.cpu_ticks) as f64 / 100.0;
                    cpu_pct = Some((dt / du * 100.0).clamp(0.0, 100.0));
                }
            }
        }
    }
    let cpu_ticks = brix.as_ref().map(|b| b.cpu_ticks).unwrap_or(0);
    let sample = Sample {
        fb,
        brix,
        mem: read_meminfo(),
        load: read_load(),
        uptime,
        procs: count_procs(),
        osrelease: read_osrelease(),
        fps,
        cpu_pct,
    };
    let next_prev = PrevSample {
        host_ms,
        seq,
        cpu_ticks,
        uptime,
    };
    (sample, next_prev)
}

fn mb(kb: u64) -> f64 {
    kb as f64 / 1024.0
}

fn term_size() -> (usize, usize) {
    let mut ws = WinSize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe { ioctl(0, TIOCGWINSZ, (&mut ws as *mut WinSize).cast::<c_void>()) };
    if rc == 0 && ws.ws_col >= 40 && ws.ws_row >= 20 {
        (ws.ws_col as usize, ws.ws_row as usize)
    } else {
        (80, 24)
    }
}

fn fit_chars(text: &str, width: usize) -> (String, usize) {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        if count >= width {
            break;
        }
        out.push(ch);
        count += 1;
    }
    (out, count)
}

fn pad_chars(text: &str, width: usize) -> String {
    let (mut out, mut count) = fit_chars(text, width);
    while count < width {
        out.push(' ');
        count += 1;
    }
    out
}

fn bar_line(cols: usize, left: &str, right: &str) -> String {
    let (left_fit, lw) = fit_chars(left, cols);
    let (right_fit, rw) = fit_chars(right, cols.saturating_sub(lw));
    let gap = cols.saturating_sub(lw + rw);
    format!("{}{}{}", left_fit, " ".repeat(gap), right_fit)
}

fn center_line(cols: usize, text: &str) -> String {
    let (fit, width) = fit_chars(text, cols);
    let remaining = cols.saturating_sub(width);
    let left = remaining / 2;
    let right = remaining - left;
    format!("{}{}{}", " ".repeat(left), fit, " ".repeat(right))
}

struct UiLine {
    text: String,
    style: &'static str,
}

struct Screen {
    cols: usize,
    rows: usize,
    out: String,
}

impl Screen {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols,
            rows,
            out: String::new(),
        }
    }

    fn row(&mut self, row: usize, segments: &[(&str, String)]) {
        if row == 0 || row > self.rows {
            return;
        }
        self.out.push_str("\x1b[");
        self.out.push_str(&row.to_string());
        self.out.push_str(";1H");
        let mut used = 0usize;
        for (style, text) in segments {
            if used >= self.cols {
                break;
            }
            let (fitted, count) = fit_chars(text, self.cols - used);
            if count == 0 {
                continue;
            }
            self.out.push_str(style);
            self.out.push_str(&fitted);
            used += count;
        }
        if used < self.cols {
            self.out.push_str("\x1b[44;37m");
            self.out.push_str(&" ".repeat(self.cols - used));
        }
    }
}

fn draw_box(screen: &mut Screen, top: usize, height: usize, title: &str, lines: &[UiLine]) {
    let cols = screen.cols;
    if height < 2 || cols < 8 || top == 0 || top + height - 1 > screen.rows {
        return;
    }
    let border = "\x1b[37;44m";
    let title_style = "\x1b[30;47m";
    let label = format!("[ {} ]", title);
    let label_width = label.chars().count();
    let fill = cols.saturating_sub(2 + label_width + 1);
    screen.row(
        top,
        &[
            (border, "╔═".to_string()),
            (title_style, label),
            (border, format!("{}╗", "═".repeat(fill))),
        ],
    );

    let inner_rows = height - 2;
    let content_rows = lines.len();
    let padding = inner_rows.saturating_sub(content_rows);
    let top_pad = padding / 2;
    let inner_width = cols.saturating_sub(2);
    let content_width = inner_width.saturating_sub(2);
    for offset in 0..inner_rows {
        let row = top + 1 + offset;
        let line_index = offset.checked_sub(top_pad);
        let (style, text) = match line_index.and_then(|index| lines.get(index)) {
            Some(line) => (
                line.style,
                format!(" {} ", pad_chars(&line.text, content_width)),
            ),
            None => ("\x1b[37;40m", " ".repeat(inner_width)),
        };
        screen.row(
            row,
            &[
                (border, "║".to_string()),
                (style, text),
                (border, "║".to_string()),
            ],
        );
    }

    screen.row(
        top + height - 1,
        &[(
            border,
            format!("╚{}╝", "═".repeat(cols.saturating_sub(2))),
        )],
    );
}

fn render(sample: &Sample, live: bool, remaining_s: u32) {
    let (cols, rows) = term_size();
    if cols < 30 || rows < 12 {
        return;
    }
    let mut screen = Screen::new(cols, rows);
    let bar_style = "\x1b[30;47m";
    let text_style = "\x1b[37;40m";
    let title = " Lodolite System Manager";
    let right = format!(" Linux {} ", sample.osrelease);
    screen.row(1, &[(bar_style, bar_line(cols, title, &right))]);

    let hints = if cols >= 74 {
        " S Shell   G Game Appliance   P Pause   R Resume   Q Quit "
    } else {
        " S Shell  G Game  P Pause  R Resume  Q Quit "
    };
    screen.row(rows, &[(bar_style, center_line(cols, hints))]);

    let cpu = sample
        .cpu_pct
        .map(|c| format!("{c:5.1}%"))
        .unwrap_or_else(|| "  --  ".to_string());
    let mut fb_lines = Vec::new();
    match &sample.brix {
        Some(pr) => fb_lines.push(UiLine {
            text: format!(
                "Brix    PID {:<5} state {}  RSS {:>6} kB  CPU {}  thr {}",
                pr.pid, pr.state, pr.rss_kb, cpu, pr.threads
            ),
            style: text_style,
        }),
        None => fb_lines.push(UiLine {
            text: "Brix    not running".to_string(),
            style: text_style,
        }),
    }
    if let Some(fb) = sample.fb {
        fb_lines.push(UiLine {
            text: format!(
                "FB      {}x{} RGBA8888  stride {}  fmt 1",
                fb.width, fb.height, fb.stride
            ),
            style: text_style,
        });
        let fps = sample
            .fps
            .map(|f| format!("{f:5.1} fps"))
            .unwrap_or_else(|| "  --   ".to_string());
        fb_lines.push(UiLine {
            text: format!("Commits {}  rate {}", fb.seq, fps),
            style: text_style,
        });
        fb_lines.push(UiLine {
            text: format!(
                "Input   queue {} / 64  host_ms {} ms",
                fb.input_depth, fb.host_ms
            ),
            style: text_style,
        });
    } else {
        fb_lines.push(UiLine {
            text: "FB      virtual GPU window unavailable".to_string(),
            style: text_style,
        });
        fb_lines.push(UiLine {
            text: "Commits -  rate   --   ".to_string(),
            style: text_style,
        });
        fb_lines.push(UiLine {
            text: "Input   queue -  host_ms -".to_string(),
            style: text_style,
        });
    }

    let used = sample
        .mem
        .total_kb
        .saturating_sub(sample.mem.free_kb + sample.mem.buffers_kb + sample.mem.cached_kb);
    let system_lines = vec![
        UiLine {
            text: format!(
                "Memory  {:.1} / {:.1} MB used",
                mb(used),
                mb(sample.mem.total_kb)
            ),
            style: text_style,
        },
        UiLine {
            text: format!(
                "        free {:.1} MB  buffers {:.1} MB  cached {:.1} MB",
                mb(sample.mem.free_kb),
                mb(sample.mem.buffers_kb),
                mb(sample.mem.cached_kb)
            ),
            style: text_style,
        },
        UiLine {
            text: format!(
                "Load    {}  |  Uptime {:.0}s  |  Processes {}",
                sample.load, sample.uptime, sample.procs
            ),
            style: text_style,
        },
    ];

    let status_text = if live {
        format!(
            "Status  LIVE - refreshing every 1s - {}s remaining",
            remaining_s
        )
    } else {
        "Status  PAUSED after 15s - auto-refresh stopped".to_string()
    };
    let status_style = if live { "\x1b[92;40m" } else { "\x1b[93;40m" };
    let status_lines = vec![
        UiLine {
            text: status_text,
            style: status_style,
        },
        UiLine {
            text: "Keys    S Shell  G Game Appliance  P Pause  R Resume".to_string(),
            style: text_style,
        },
        UiLine {
            text: "[Q / Esc]  Quit to base system (BusyBox shell)".to_string(),
            style: "\x1b[30;46m",
        },
    ];

    let body_height = rows.saturating_sub(2);
    let mut heights = [6usize, 5usize, 5usize];
    let gaps = 2usize;
    let extra = body_height.saturating_sub(heights.iter().sum::<usize>() + gaps);
    for index in 0..extra {
        heights[index % 3] += 1;
    }
    let mut row = 2usize;
    draw_box(&mut screen, row, heights[0], "Framebuffer Desktop App", &fb_lines);
    row += heights[0];
    screen.row(row, &[]);
    row += 1;
    draw_box(&mut screen, row, heights[1], "System", &system_lines);
    row += heights[1];
    screen.row(row, &[]);
    row += 1;
    draw_box(&mut screen, row, heights[2], "Status & Commands", &status_lines);

    screen.out.push_str("\x1b[0m\x1b[?25l");
    let mut stdout = io::stdout();
    let _ = stdout.write_all(screen.out.as_bytes());
    let _ = stdout.flush();
}

fn set_tty(args: &[&str]) {
    let _ = Command::new("/bin/stty")
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
}

fn raw_tty() {
    set_tty(&["-icanon", "-echo", "min", "1", "time", "0"]);
}

fn begin_screen() {
    print!("\x1b[0m\x1b[?25l\x1b[2J\x1b[H");
    let _ = io::stdout().flush();
}

fn leave_screen() {
    print!("\x1b[0m\x1b[?25h\x1b[2J\x1b[H");
    let _ = io::stdout().flush();
}

fn poll_key(timeout_ms: i32) -> Option<u8> {
    let mut fd = PollFd {
        fd: 0,
        events: POLLIN,
        revents: 0,
    };
    let rc = unsafe { poll(&mut fd, 1, timeout_ms) };
    if rc > 0 && (fd.revents & POLLIN) != 0 {
        let mut byte = 0u8;
        let n = unsafe { read(0, (&mut byte as *mut u8).cast::<c_void>(), 1) };
        if n == 1 {
            return Some(byte);
        }
    }
    None
}

fn next_input(pushback: &mut VecDeque<u8>, timeout_ms: i32) -> Option<u8> {
    if let Some(byte) = pushback.pop_front() {
        Some(byte)
    } else {
        poll_key(timeout_ms)
    }
}

/// The browser's terminal-size helper queues `stty cols C rows R\r` into the
/// guest tty. When the manager sees a lowercase `s`, peek ahead for the rest
/// of that command. A lone `s`/`S` still opens the shell immediately; the
/// `tty ` probe is only used to absorb the resize helper line.
fn try_absorb_stty(pushback: &mut VecDeque<u8>) -> Option<bool> {
    let mut probe = Vec::new();
    let mut matched = true;
    for &want in b"tty " {
        match next_input(pushback, LOOKAHEAD_MS) {
            Some(byte) => {
                probe.push(byte);
                if byte.to_ascii_lowercase() != want {
                    matched = false;
                    break;
                }
            }
            None => {
                matched = false;
                break;
            }
        }
    }
    if !matched {
        for byte in probe.into_iter().rev() {
            pushback.push_front(byte);
        }
        return None;
    }

    let mut line = String::from("stty ");
    let mut terminated = false;
    loop {
        match next_input(pushback, LOOKAHEAD_MS) {
            Some(b'\r') | Some(b'\n') => {
                terminated = true;
                break;
            }
            Some(byte) if (0x20..=0x7e).contains(&byte) => {
                if line.len() >= 64 {
                    break;
                }
                line.push(byte as char);
            }
            Some(_) => break,
            None => break,
        }
    }
    if !terminated {
        return Some(false);
    }
    if let Some(rest) = line.strip_prefix("stty cols ") {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() == 3
            && parts[1] == "rows"
            && [parts[0], parts[2]]
                .iter()
                .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        {
            set_tty(&["cols", parts[0], "rows", parts[2]]);
            return Some(true);
        }
    }
    Some(false)
}

fn run_child(program: &str, arg: Option<&str>) {
    set_tty(&["icanon", "echo"]);
    leave_screen();
    let mut cmd = Command::new(program);
    if let Some(arg) = arg {
        cmd.arg(arg);
    }
    let _ = cmd
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
    raw_tty();
    begin_screen();
}

fn reset_live_state(
    prev: &mut Option<PrevSample>,
    last_sample: &mut Option<Sample>,
    paused: &mut bool,
    live_start: &mut Option<u32>,
    next_refresh: &mut Option<u32>,
) {
    *prev = None;
    *last_sample = None;
    *paused = false;
    *live_start = None;
    *next_refresh = None;
}

fn main() {
    raw_tty();
    begin_screen();
    let device = Device::open();
    let fallback_start = Instant::now();
    let mut prev: Option<PrevSample> = None;
    let mut live_start: Option<u32> = None;
    let mut next_refresh: Option<u32> = None;
    let mut paused = false;
    let mut last_sample: Option<Sample> = None;
    let mut pushback: VecDeque<u8> = VecDeque::new();
    let mut force_redraw = false;
    let mut quit = false;

    while !quit {
        if !paused {
            if let Some(now) = host_now(&device, fallback_start) {
                match live_start {
                    None => {
                        live_start = Some(now);
                        next_refresh = Some(now);
                    }
                    Some(start) => {
                        let elapsed = now.wrapping_sub(start);
                        if elapsed >= LIVE_WINDOW_MS {
                            let (sample, next_prev) = collect_sample(&device, prev.as_ref());
                            prev = Some(next_prev);
                            render(&sample, false, 0);
                            last_sample = Some(sample);
                            paused = true;
                            next_refresh = None;
                        } else if next_refresh
                            .map(|t| now.wrapping_sub(t) < 0x8000_0000)
                            .unwrap_or(true)
                        {
                            let (sample, next_prev) = collect_sample(&device, prev.as_ref());
                            prev = Some(next_prev);
                            let remaining = LIVE_WINDOW_MS.saturating_sub(elapsed) / 1000;
                            render(&sample, true, remaining);
                            last_sample = Some(sample);
                            next_refresh = Some(now.wrapping_add(REFRESH_MS));
                        }
                    }
                }
            }
        }

        if force_redraw {
            force_redraw = false;
            if let Some(sample) = &last_sample {
                let remaining = if paused {
                    0
                } else {
                    let now = host_now(&device, fallback_start)
                        .or(live_start)
                        .unwrap_or(0);
                    let elapsed = live_start.map(|s| now.wrapping_sub(s)).unwrap_or(0);
                    LIVE_WINDOW_MS.saturating_sub(elapsed) / 1000
                };
                render(sample, !paused, remaining);
            }
        }

        let timeout = if paused {
            POLL_PAUSED_MS
        } else if pushback.is_empty() {
            POLL_LIVE_MS
        } else {
            0
        };
        if let Some(key) = next_input(&mut pushback, timeout) {
            if key == b's' || key == b'S' {
                if let Some(applied) = try_absorb_stty(&mut pushback) {
                    if applied {
                        force_redraw = true;
                    }
                    continue;
                }
            }
            if key == 0x1b {
                if let Some(next) = poll_key(0) {
                    if next == b'[' || next == b'O' {
                        while let Some(byte) = poll_key(0) {
                            if (0x40..=0x7e).contains(&byte) {
                                break;
                            }
                        }
                        continue;
                    }
                    pushback.push_back(next);
                }
                quit = true;
                continue;
            }
            match key.to_ascii_lowercase() {
                b's' => {
                    run_child("/bin/sh", Some("-i"));
                    reset_live_state(
                        &mut prev,
                        &mut last_sample,
                        &mut paused,
                        &mut live_start,
                        &mut next_refresh,
                    );
                }
                b'g' => {
                    set_tty(&["icanon", "echo"]);
                    leave_screen();
                    let _ = Command::new("/mnt/share/game-appliance")
                        .current_dir("/mnt/share")
                        .stdin(Stdio::inherit())
                        .stdout(Stdio::inherit())
                        .stderr(Stdio::inherit())
                        .status();
                    raw_tty();
                    begin_screen();
                    reset_live_state(
                        &mut prev,
                        &mut last_sample,
                        &mut paused,
                        &mut live_start,
                        &mut next_refresh,
                    );
                }
                b'p' => {
                    if !paused {
                        paused = true;
                        next_refresh = None;
                        if let Some(sample) = &last_sample {
                            render(sample, false, 0);
                        }
                    }
                }
                b'r' => {
                    reset_live_state(
                        &mut prev,
                        &mut last_sample,
                        &mut paused,
                        &mut live_start,
                        &mut next_refresh,
                    );
                }
                b'q' => {
                    quit = true;
                }
                _ => {}
            }
        }
    }

    set_tty(&["icanon", "echo"]);
    leave_screen();
}
