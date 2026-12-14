/*!
 * PL011 UART (UART0 in the VExpress map).
 *
 * Output is buffered in `tx` until the host drains it with [`Uart::take_tx`];
 * input is queued by [`Uart::push_rx`].  The FIFO model matches the JS
 * reference closely enough for the Linux driver:
 *
 * - TX is treated as always-empty (the JS drains it immediately),
 * - RX-empty / RX-full are derived from the byte queue,
 * - `MIS = RIS & IMSC`, so an RX byte only raises IRQ 37 once the guest sets
 *   the matching `IMSC` bit.
 */

use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// Data register.
pub const DR: u32 = 0x00;
/// Receive status / error clear.
pub const RSR: u32 = 0x04;
/// Flag register.
pub const FR: u32 = 0x18;
/// Integer baud divisor.
pub const IBRD: u32 = 0x24;
/// Fractional baud divisor.
pub const FBRD: u32 = 0x28;
/// Line control.
pub const LCR_H: u32 = 0x2c;
/// Control register.
pub const CR: u32 = 0x30;
/// Interrupt FIFO level select.
pub const IFLS: u32 = 0x34;
/// Interrupt mask set/clear.
pub const IMSC: u32 = 0x38;
/// Raw interrupt status.
pub const RIS: u32 = 0x3c;
/// Masked interrupt status.
pub const MIS: u32 = 0x40;
/// Interrupt clear.
pub const ICR: u32 = 0x44;

/// RX interrupt bit in `IMSC` / `RIS`.
pub const INT_RX: u32 = 1 << 4;
/// TX interrupt bit in `IMSC` / `RIS`.
pub const INT_TX: u32 = 1 << 5;
/// RX FIFO full bit in `RIS`.
pub const INT_RT: u32 = 1 << 6;

const FIFO_LEN: usize = 16;

/// PL011 UART state.
pub struct Uart {
    tx: Vec<u8>,
    rx: VecDeque<u8>,
    ibrd: u32,
    fbrd: u32,
    lcr_h: u32,
    cr: u32,
    ifls: u32,
    imsc: u32,
}

impl Uart {
    /// A powered-on UART with FIFOs disabled and no interrupts masked in.
    pub fn new() -> Self {
        Self {
            tx: Vec::new(),
            rx: VecDeque::new(),
            ibrd: 0,
            fbrd: 0,
            lcr_h: 0,
            cr: 0x300,
            ifls: 0,
            imsc: 0,
        }
    }

    /// Read `offset` (a word-aligned register address) as a 32-bit value.
    /// Unknown offsets read as zero.
    pub fn read_reg(&mut self, offset: u32) -> u32 {
        match offset & !3 {
            DR => u32::from(self.rx.pop_front().unwrap_or(0)),
            RSR => 0,
            FR => self.flags(),
            IBRD => self.ibrd,
            FBRD => self.fbrd,
            LCR_H => self.lcr_h,
            CR => self.cr,
            IFLS => self.ifls,
            IMSC => self.imsc,
            RIS => self.raw_status(),
            MIS => self.masked_status(),
            // PrimeCell identification registers, mirrored from js/vexpress.js.
            0xfe0 => 0x11,
            0xfe4 => 0x10,
            0xfe8 => 0x34,
            0xfec => 0x00,
            0xff0 => 0x0d,
            0xff4 => 0xf0,
            0xff8 => 0x05,
            0xffc => 0xb1,
            _ => 0,
        }
    }

    /// Write `value` to `offset` (word-aligned).  Unknown offsets are ignored.
    pub fn write_reg(&mut self, offset: u32, value: u32) {
        match offset & !3 {
            DR => self.tx.push((value & 0xff) as u8),
            RSR => {}
            FR => {}
            IBRD => self.ibrd = value & 0xffff,
            FBRD => self.fbrd = value & 0x3f,
            LCR_H => self.lcr_h = value,
            CR => self.cr = value,
            IFLS => self.ifls = value,
            IMSC => self.imsc = value & 0x7ff,
            ICR => {
                // All status bits here are derived from the queues, so an
                // explicit clear only has to drop the latched RX source.
                // RX is still present in the FIFO, matching real hardware.
            }
            _ => {}
        }
    }

    /// Drain the bytes the guest has written to `DR`.
    pub fn take_tx(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.tx)
    }

    /// Queue host input for the guest.  The returned bool is true when this
    /// raises the UART interrupt line (`IMSC` RX bit set).
    pub fn push_rx(&mut self, bytes: &[u8]) -> bool {
        for &b in bytes {
            self.rx.push_back(b);
        }
        self.irq_asserted()
    }

    /// Drain queued host-input bytes (test convenience).
    pub fn take_rx(&mut self) -> Vec<u8> {
        self.rx.drain(..).collect()
    }

    /// True when at least one input byte is waiting to be read from `DR`.
    pub fn rx_ready(&self) -> bool {
        !self.rx.is_empty()
    }

    /// Current flag-register value: TX empty, RX full, RX empty.
    pub fn flags(&self) -> u32 {
        let mut f = 0;
        if self.tx.is_empty() {
            f |= 1 << 7; // TXFE
        }
        if self.rx.len() >= FIFO_LEN {
            f |= 1 << 6; // RXFF
        }
        if self.rx.is_empty() {
            f |= 1 << 4; // RXFE
        }
        f
    }

    /// Raw interrupt status.  TX-empty is always asserted (output is drained
    /// asynchronously, as in the JS model).
    pub fn raw_status(&self) -> u32 {
        let mut ris = INT_TX;
        if !self.rx.is_empty() {
            ris |= INT_RX;
        }
        if self.rx.len() >= FIFO_LEN {
            ris |= INT_RT;
        }
        ris
    }

    /// Masked interrupt status (`RIS & IMSC`).
    pub fn masked_status(&self) -> u32 {
        self.raw_status() & self.imsc
    }

    /// True when the UART is driving its interrupt line.
    pub fn irq_asserted(&self) -> bool {
        self.masked_status() != 0
    }

    /// Current `IMSC` value (test convenience).
    pub fn imsc(&self) -> u32 {
        self.imsc
    }
}

impl Default for Uart {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_bytes_and_rx_interrupt() {
        let mut uart = Uart::new();
        uart.write_reg(DR, u32::from(b'h'));
        uart.write_reg(DR, u32::from(b'i'));
        assert_eq!(uart.take_tx(), b"hi");
        assert_eq!(uart.flags() & (1 << 7), 1 << 7);

        assert!(!uart.rx_ready());
        assert!(!uart.push_rx(b"x"));
        assert!(uart.rx_ready());
        assert_eq!(uart.flags() & (1 << 4), 0);

        uart.write_reg(IMSC, INT_RX);
        assert!(uart.irq_asserted());
        assert_eq!(uart.masked_status() & INT_RX, INT_RX);

        assert_eq!(uart.read_reg(DR), u32::from(b'x'));
        assert!(!uart.rx_ready());
        assert!(!uart.irq_asserted());

        // Peripheral ID bytes match the JS reference.
        assert_eq!(uart.read_reg(0xfe0) & 0xff, 0x11);
        assert_eq!(uart.read_reg(0xffc) & 0xff, 0xb1);
    }
}
