/*!
 * SP804 dual timer.
 *
 * This is a direct port of the JS `DualTimer`, which is the reference Linux
 * 3.10 boots against.  Counters and interrupt deadlines are derived only from
 * the `now_ns` value handed to [`Timer::poll`]; there is no host clock here.
 *
 * Register map (each timer's block is 0x20 bytes):
 *
 * ```text
 * +0x00 Load      +0x04 Value     +0x08 Control   +0x0c IntClr
 * +0x20 Load2     +0x24 Value2    +0x28 Control2  +0x2c IntClr2
 * ```
 *
 * Control bits: En=7, Mode(periodic)=6, IntEnable=5, Pre=3:2, Size(32-bit)=1,
 * OneShot=0.  Prescale Pre=0/1/2 maps to 1/16/256.
 */

/// Timer 1 load register (offset from the timer base).
pub const LOAD1: u32 = 0x00;
/// Timer 1 value register.
pub const VALUE1: u32 = 0x04;
/// Timer 1 control register.
pub const CONTROL1: u32 = 0x08;
/// Timer 1 interrupt clear.
pub const INTCLR1: u32 = 0x0c;
/// Timer 2 load register.
pub const LOAD2: u32 = 0x20;
/// Timer 2 value register.
pub const VALUE2: u32 = 0x24;
/// Timer 2 control register.
pub const CONTROL2: u32 = 0x28;
/// Timer 2 interrupt clear.
pub const INTCLR2: u32 = 0x2c;
/// Raw interrupt status (timer 1).
pub const RAWIRQ1: u32 = 0x10;
/// Raw interrupt status (timer 2).
pub const RAWIRQ2: u32 = 0x30;

/// Timer clock is 1 MHz, i.e. 1000 ns per tick at prescale 1.
const NS_PER_TICK: u64 = 1000;

const CTL_ONE_SHOT: u32 = 1 << 0;
const CTL_SIZE32: u32 = 1 << 1;
const CTL_INT_ENABLE: u32 = 1 << 5;
const CTL_PERIODIC: u32 = 1 << 6;
const CTL_ENABLE: u32 = 1 << 7;

const NEVER: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct Channel {
    load: u32,
    control: u32,
    /// Time at which the counter held `start_value`.
    start_ns: u64,
    /// Value at `start_ns`.
    start_value: u32,
    /// Absolute time of the next interrupt (`NEVER` when disarmed).
    deadline_ns: u64,
    /// Latched interrupt output, cleared by `IntClr`.
    asserted: bool,
}

impl Channel {
    const fn new() -> Self {
        Self {
            load: 0,
            control: 0,
            start_ns: 0,
            start_value: 0,
            deadline_ns: NEVER,
            asserted: false,
        }
    }
}

/// The two-channel SP804 model.
pub struct Timer {
    now_ns: u64,
    channels: [Channel; 2],
}

impl Timer {
    /// A timer with both channels disabled.
    pub fn new() -> Self {
        Self {
            now_ns: 0,
            channels: [Channel::new(), Channel::new()],
        }
    }

    /// Last time value observed through [`Timer::poll`].
    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    /// Advance the model to `now_ns` and return true if a channel expired
    /// during this call (whether or not its interrupt is enabled).
    pub fn poll(&mut self, now_ns: u64) -> bool {
        self.now_ns = now_ns;
        let mut fired = false;
        for id in 0..2 {
            let deadline = self.channels[id].deadline_ns;
            if deadline != NEVER && now_ns >= deadline {
                let ctl = self.channels[id].control;
                let int_enabled = ctl & CTL_INT_ENABLE != 0;
                if int_enabled {
                    self.channels[id].asserted = true;
                    fired = true;
                }
                self.channels[id].deadline_ns = NEVER;
                // Wrapping timers reload automatically; one-shots stop.
                if ctl & CTL_ONE_SHOT == 0 && ctl & CTL_ENABLE != 0 {
                    self.program(id);
                }
            }
        }
        fired
    }

    /// True when either channel is asserting the shared IRQ line.
    pub fn irq_high(&self) -> bool {
        self.channels[0].asserted || self.channels[1].asserted
    }

    /// Nearest absolute interrupt deadline, or `u64::MAX` if none is armed.
    pub fn next_deadline_ns(&self) -> u64 {
        self.channels[0]
            .deadline_ns
            .min(self.channels[1].deadline_ns)
    }

    /// Current counter value for channel `id` (0 or 1).
    pub fn value(&self, id: usize) -> u32 {
        if id > 1 {
            return 0;
        }
        self.value_of(id, self.now_ns)
    }

    /// Current control register for channel `id`.
    pub fn control(&self, id: usize) -> u32 {
        self.channels.get(id).map_or(0, |c| c.control)
    }

    /// Current load register for channel `id`.
    pub fn load(&self, id: usize) -> u32 {
        self.channels.get(id).map_or(0, |c| c.load)
    }

    /// Read a word-aligned timer register.  Value registers are sampled at the
    /// last `poll` time; unknown offsets read as zero.
    pub fn read_reg(&mut self, offset: u32) -> u32 {
        match offset & !3 {
            LOAD1 => self.channels[0].load,
            VALUE1 => self.value(0),
            CONTROL1 => self.channels[0].control,
            INTCLR1 => 0,
            RAWIRQ1 => u32::from(self.channels[0].asserted),
            LOAD2 => self.channels[1].load,
            VALUE2 => self.value(1),
            CONTROL2 => self.channels[1].control,
            INTCLR2 => 0,
            RAWIRQ2 => u32::from(self.channels[1].asserted),
            _ => 0,
        }
    }

    /// Write a word-aligned timer register.  Unknown offsets are ignored.
    pub fn write_reg(&mut self, offset: u32, value: u32) {
        match offset & !3 {
            LOAD1 => self.write_load(0, value),
            VALUE1 => {} // read-only in the JS reference (Linux writes it anyway)
            CONTROL1 => self.write_control(0, value),
            INTCLR1 => self.channels[0].asserted = false,
            LOAD2 => self.write_load(1, value),
            VALUE2 => {}
            CONTROL2 => self.write_control(1, value),
            INTCLR2 => self.channels[1].asserted = false,
            _ => {}
        }
    }

    fn write_load(&mut self, id: usize, value: u32) {
        let now = self.now_ns;
        let ch = &mut self.channels[id];
        ch.load = value;
        ch.start_ns = now;
        ch.start_value = value;
        self.program(id);
    }

    fn write_control(&mut self, id: usize, value: u32) {
        let now = self.now_ns;
        let old = self.channels[id].control;
        if old & CTL_ENABLE != 0 {
            // Preserve the count when reconfiguring a running timer, as the
            // JS reference does.
            self.channels[id].start_value = self.value_of(id, now);
        }
        self.channels[id].control = value;
        self.channels[id].start_ns = now;
        self.program(id);
    }

    fn program(&mut self, id: usize) {
        let deadline = self.deadline_for(id, self.now_ns);
        self.channels[id].deadline_ns = deadline;
    }

    fn prescale(control: u32) -> u64 {
        match (control >> 2) & 3 {
            0 => 1,
            1 => 16,
            2 => 256,
            _ => 256,
        }
    }

    fn ns_per_cycle(control: u32) -> u64 {
        NS_PER_TICK * Self::prescale(control)
    }

    /// Wrap period in cycles.  Periodic mode reloads from `Load`, so the
    /// period is `Load + 1`; free-running wraps at the counter width.
    fn period_cycles(load: u32, control: u32) -> u64 {
        if control & CTL_PERIODIC != 0 {
            if control & CTL_SIZE32 != 0 {
                u64::from(load) + 1
            } else {
                u64::from(load & 0xffff) + 1
            }
        } else if control & CTL_SIZE32 != 0 {
            1u64 << 32
        } else {
            1u64 << 16
        }
    }

    fn value_of(&self, id: usize, now: u64) -> u32 {
        let ch = &self.channels[id];
        if ch.control & CTL_ENABLE == 0 {
            return ch.start_value;
        }
        let nsc = Self::ns_per_cycle(ch.control);
        let elapsed = (now.saturating_sub(ch.start_ns) / nsc) as i128;
        let v = i128::from(ch.start_value) - elapsed;
        if ch.control & CTL_ONE_SHOT != 0 {
            if v < 0 {
                0
            } else {
                v as u32
            }
        } else {
            let period = i128::from(Self::period_cycles(ch.load, ch.control));
            let m = ((v % period) + period) % period;
            m as u32
        }
    }

    fn deadline_for(&self, id: usize, now: u64) -> u64 {
        let ch = &self.channels[id];
        if ch.control & CTL_ENABLE == 0 || ch.control & CTL_INT_ENABLE == 0 {
            return NEVER;
        }
        let nsc = Self::ns_per_cycle(ch.control);
        let elapsed = (now.saturating_sub(ch.start_ns) / nsc) as i128;
        let e: i128 = if ch.control & CTL_ONE_SHOT != 0 {
            let e = i128::from(ch.start_value);
            if e <= elapsed {
                return now;
            }
            e
        } else {
            let period = i128::from(Self::period_cycles(ch.load, ch.control));
            let v = i128::from(ch.start_value) % period;
            let mut e = v + (elapsed - v).div_euclid(period) * period + period;
            while e <= elapsed {
                e += period;
            }
            if e <= 0 {
                e = period;
            }
            e
        };
        let deadline = i128::from(ch.start_ns) + e * i128::from(nsc);
        if deadline < 0 {
            0
        } else if deadline > i128::from(u64::MAX) {
            NEVER
        } else {
            deadline as u64
        }
    }
}

impl Default for Timer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// En | IntEnable | Periodic | 32-bit.
    const PERIODIC_32: u32 = CTL_ENABLE | CTL_INT_ENABLE | CTL_PERIODIC | CTL_SIZE32;

    #[test]
    fn periodic_expiry_and_intclr() {
        let mut t = Timer::new();
        t.poll(0);
        t.write_reg(LOAD1, 1000);
        t.write_reg(CONTROL1, PERIODIC_32);

        // Load=1000 fires after 1000 ticks = 1_000_000 ns.
        assert!(!t.poll(999_999));
        assert!(!t.irq_high());

        assert!(t.poll(1_000_000));
        assert!(t.irq_high());
        assert_eq!(t.read_reg(RAWIRQ1) & 1, 1);

        t.write_reg(INTCLR1, 1);
        assert!(!t.irq_high());
        assert_eq!(t.read_reg(RAWIRQ1), 0);

        // It was reprogrammed, so the next expiry is one full period later.
        assert!(!t.poll(2_000_000));
        assert!(t.poll(2_001_000));
        assert!(t.irq_high());
    }

    #[test]
    fn value_decreases_with_now() {
        let mut t = Timer::new();
        t.poll(0);
        t.write_reg(LOAD1, 1000);
        t.write_reg(CONTROL1, PERIODIC_32);
        assert_eq!(t.value(0), 1000);

        t.poll(500_000);
        assert_eq!(t.value(0), 500);
        t.poll(750_000);
        assert_eq!(t.value(0), 250);
    }

    #[test]
    fn oneshot_stops_at_zero() {
        let mut t = Timer::new();
        t.poll(0);
        t.write_reg(LOAD1, 100);
        // En | IntEnable | OneShot | 32-bit
        t.write_reg(
            CONTROL1,
            CTL_ENABLE | CTL_INT_ENABLE | CTL_ONE_SHOT | CTL_SIZE32,
        );
        assert!(t.poll(100_000));
        assert!(t.irq_high());
        t.write_reg(INTCLR1, 1);
        assert_eq!(t.value(0), 0);
        // No reschedule: the deadline stays disarmed.
        assert!(!t.poll(10_000_000));
        assert_eq!(t.next_deadline_ns(), NEVER);
    }

    #[test]
    fn prescale_16_slows_the_counter() {
        let mut t = Timer::new();
        t.poll(0);
        t.write_reg(LOAD1, 1000);
        // Pre=1 -> divide by 16.
        t.write_reg(CONTROL1, PERIODIC_32 | (1 << 2));
        t.poll(16_000);
        assert_eq!(t.value(0), 999);
        assert_eq!(t.next_deadline_ns(), 16_000_000);
    }
}
