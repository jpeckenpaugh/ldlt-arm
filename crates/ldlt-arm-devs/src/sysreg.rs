/*!
 * Versatile Express system registers (SYS_ID / SYS_SW / clocks / config).
 *
 * Mirrors `SystemRegisters` in `js/vexpress.js`.  `CLOCK_24MHZ` is derived
 * from the last value passed to [`SysRegs::set_now`], so guest time never
 * leaks the host clock.  The configuration interface is write-accepting but
 * always reports "complete"; reads return whatever was written (or zero).
 */

/// SYS_ID: Rev B, HBI 0x190, build 0xf, AXI 0x5, FPGA build 0.
pub const SYS_ID: u32 = 0x1190_f500;
/// PROCID0: CA9x4, CoreTile Express.
pub const PROCID0: u32 = 0x0c00_0191;

/// SYS_ID register offset.
pub const ID: u32 = 0x00;
/// SYS_SW register offset (read-only).
pub const SW: u32 = 0x04;
/// SYS_LED register offset (read-only).
pub const LED: u32 = 0x08;
/// 24 MHz clock register offset.
pub const CLOCK_24MHZ: u32 = 0x5c;
/// SYS_MISC register offset (read-only).
pub const MISC: u32 = 0x60;
/// PROCID0 register offset.
pub const PROCID0_OFF: u32 = 0x84;
/// Configuration data register.
pub const CFGDATA: u32 = 0xa0;
/// Configuration control register.
pub const CFGCTRL: u32 = 0xa4;
/// Configuration status register.
pub const CFGSTAT: u32 = 0xa8;

/// System-register block state.
pub struct SysRegs {
    now_ns: u64,
    cfgdata: u32,
    cfgctrl: u32,
    cfgstat: u32,
}

impl SysRegs {
    /// Registers with the clock at zero and no configuration in flight.
    pub fn new() -> Self {
        Self {
            now_ns: 0,
            cfgdata: 0,
            cfgctrl: 0,
            cfgstat: 0,
        }
    }

    /// Record the current guest time; this drives `CLOCK_24MHZ`.
    pub fn set_now(&mut self, now_ns: u64) {
        self.now_ns = now_ns;
    }

    /// `CLOCK_24MHZ` for the most recently recorded time.
    pub fn clock_24mhz(&self) -> u32 {
        // 24 MHz => 24 cycles per microsecond (1000 ns).
        ((u128::from(self.now_ns) * 24 / 1000) & 0xffff_ffff) as u32
    }

    /// Read a word-aligned register.  Unknown offsets read as zero.
    pub fn read_reg(&mut self, offset: u32) -> u32 {
        match offset & !3 {
            ID => SYS_ID,
            SW => 0,
            LED => 0,
            CLOCK_24MHZ => self.clock_24mhz(),
            MISC => 0,
            PROCID0_OFF => PROCID0,
            CFGDATA => self.cfgdata,
            CFGCTRL => self.cfgctrl,
            CFGSTAT => self.cfgstat,
            _ => 0,
        }
    }

    /// Write a word-aligned register.  Read-only registers ignore writes.
    pub fn write_reg(&mut self, offset: u32, value: u32) {
        match offset & !3 {
            CFGDATA => self.cfgdata = value,
            CFGCTRL => {
                // Clear the "busy" bit and report completion, as the JS model
                // does; vexpress-osc only needs the status handshake.
                self.cfgctrl = value & !(1 << 31);
                self.cfgstat = 1;
            }
            CFGSTAT => self.cfgstat = value,
            _ => {}
        }
    }
}

impl Default for SysRegs {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_scales_with_now() {
        let mut r = SysRegs::new();
        assert_eq!(r.read_reg(CLOCK_24MHZ), 0);
        r.set_now(1_000_000); // 1 ms
        assert_eq!(r.clock_24mhz(), 24_000);
        r.set_now(1_000_000_000); // 1 s
        assert_eq!(r.clock_24mhz(), 24_000_000);
        r.set_now(u64::MAX);
        assert_eq!(
            r.clock_24mhz(),
            ((u128::from(u64::MAX) * 24 / 1000) & 0xffff_ffff) as u32
        );
    }

    #[test]
    fn constants_and_config_handshake() {
        let mut r = SysRegs::new();
        assert_eq!(r.read_reg(ID), SYS_ID);
        assert_eq!(r.read_reg(PROCID0_OFF), PROCID0);
        assert_eq!(r.read_reg(SW), 0);
        assert_eq!(r.read_reg(0x1234), 0);

        r.write_reg(CFGCTRL, 0x8000_0005);
        assert_eq!(r.read_reg(CFGCTRL), 0x0000_0005);
        assert_eq!(r.read_reg(CFGSTAT), 1);
        r.write_reg(CFGDATA, 0xdead_beef);
        assert_eq!(r.read_reg(CFGDATA), 0xdead_beef);
    }
}
