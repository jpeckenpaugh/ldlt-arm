/*!
 * SP810 PrimeXsys system controller.
 *
 * Only the two control registers are modelled.  `CTRL0` reports the bits the
 * JS reference sets (15, 17, 19, 21); `CTRL1` reads as zero.  All other
 * offsets are total no-ops.
 */

/// CTRL0 register offset.
pub const CTRL0: u32 = 0x0000;
/// CTRL1 register offset.
pub const CTRL1: u32 = 0xa000;

const CTRL0_VALUE: u32 = (1 << 15) | (1 << 17) | (1 << 19) | (1 << 21);

/// System-controller register state.
#[derive(Debug, Default, Clone, Copy)]
pub struct SysCtrl;

impl SysCtrl {
    /// A controller with the reference CTRL0 value.
    pub const fn new() -> Self {
        Self
    }

    /// Read a word-aligned register.  Unknown offsets read as zero.
    pub fn read_reg(&mut self, offset: u32) -> u32 {
        match offset & !3 {
            CTRL0 => CTRL0_VALUE,
            CTRL1 => 0,
            _ => 0,
        }
    }

    /// Control registers are read-only; all writes are ignored.
    pub fn write_reg(&mut self, _offset: u32, _value: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl0_bits_and_ctrl1_zero() {
        let mut c = SysCtrl::new();
        assert_eq!(c.read_reg(CTRL0), 0x002a_8000);
        for b in [15, 17, 19, 21] {
            assert_eq!(c.read_reg(CTRL0) & (1 << b), 1 << b);
        }
        assert_eq!(c.read_reg(CTRL1), 0);
        assert_eq!(c.read_reg(0x40), 0);
        c.write_reg(CTRL0, 0xffff_ffff);
        assert_eq!(c.read_reg(CTRL0), 0x002a_8000);
    }
}
