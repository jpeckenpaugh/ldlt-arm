/*!
 * ARM Generic Interrupt Controller (GICv1/v2, single CPU, 64 IRQs).
 *
 * The distributor lives at `base + 0x1000`; the CPU interface at `base + 0x100`
 * (matching the DTB in the Versatile Express device tree).  SPIs are numbered
 * from 32, so the UART is 37 and the dual timer is 34.
 *
 * Model:
 *
 * - `ISER`/`ICER` set/clear the per-IRQ enable bits,
 * - `ISPR`/`ICPR` set/clear pending bits (software generated interrupts),
 * - `IPR` holds 8-bit priorities (lower value = higher priority),
 * - `IPTR` holds 8-bit CPU targets,
 * - reading `IAR` acknowledges the highest-priority pending enabled IRQ
 *   (returning 1023 when there is none),
 * - writing `EOIR` clears the active bit.
 *
 * Unknown offsets read as zero and ignore writes; nothing here can panic on a
 * guest-chosen offset.
 */

const MAX_IRQ: usize = 64;
const SPURIOUS: u32 = 1023;

// Distributor offsets (relative to base + 0x1000).
const DCR: u32 = 0x000;
const ICTR: u32 = 0x004;
const ISER: u32 = 0x100;
const ICER: u32 = 0x180;
const ISPR: u32 = 0x200;
const ICPR: u32 = 0x280;
const ISACTIVER: u32 = 0x300;
const ICACTIVER: u32 = 0x380;
const IPR: u32 = 0x400;
const IPTR: u32 = 0x800;
const ICFR: u32 = 0xc00;

// Second 32-IRQ bank of each register set (IRQs 32..63).
const ISER1: u32 = ISER + 4;
const ICER1: u32 = ICER + 4;
const ISPR1: u32 = ISPR + 4;
const ICPR1: u32 = ICPR + 4;
const ISACTIVER1: u32 = ISACTIVER + 4;
const ICACTIVER1: u32 = ICACTIVER + 4;

// CPU interface offsets (relative to base + 0x100).
const CICR: u32 = 0x000;
const IPMR: u32 = 0x004;
const IPBR: u32 = 0x008;
const IAR: u32 = 0x00c;
const EOIR: u32 = 0x010;
const RPR: u32 = 0x014;
const HPPIR: u32 = 0x018;

/// GIC state for one CPU.
pub struct Gic {
    enabled: u64,
    pending: u64,
    active: u64,
    priority: [u8; MAX_IRQ],
    target: [u8; MAX_IRQ],
    config: [u32; 4],
    distributor_control: u32,
    cpu_control: u32,
    priority_mask: u32,
    binary_point: u32,
}

impl Gic {
    /// An empty GIC: no IRQ enabled, none pending, priority mask open.
    pub fn new() -> Self {
        Self {
            enabled: 0,
            pending: 0,
            active: 0,
            priority: [0; MAX_IRQ],
            target: [0x01; MAX_IRQ],
            config: [0; 4],
            distributor_control: 0,
            cpu_control: 0,
            priority_mask: 0,
            binary_point: 0,
        }
    }

    /// Route a device interrupt into the distributor.  Out-of-range IRQ ids
    /// and the special spurious id are ignored.
    pub fn send_irq(&mut self, irq: u32) {
        if let Some(bit) = bit(irq) {
            self.pending |= bit;
        }
    }

    /// True when an enabled, pending, non-active IRQ is ready to deliver.
    pub fn pending(&self) -> bool {
        self.select().is_some()
    }

    /// Acknowledge the highest-priority pending IRQ, marking it active and
    /// clearing its pending bit.  Returns 1023 when nothing is pending.
    pub fn ack(&mut self) -> u32 {
        match self.select() {
            Some(irq) => {
                let mask = 1u64 << irq;
                self.pending &= !mask;
                self.active |= mask;
                irq
            }
            None => SPURIOUS,
        }
    }

    /// End-of-interrupt: drop the active bit for `irq`.
    pub fn eoi(&mut self, irq: u32) {
        if let Some(mask) = bit(irq) {
            self.active &= !mask;
        }
    }

    /// True when `irq` has its distributor enable bit set.
    pub fn is_enabled(&self, irq: u32) -> bool {
        bit(irq).is_some_and(|m| self.enabled & m != 0)
    }

    /// Set (or clear) the enable bit for `irq` (test/board convenience).
    pub fn set_enabled(&mut self, irq: u32, enabled: bool) {
        if let Some(mask) = bit(irq) {
            if enabled {
                self.enabled |= mask;
            } else {
                self.enabled &= !mask;
            }
        }
    }

    /// Read a word-aligned register at `offset` from the GIC base.  Both the
    /// CPU interface and distributor windows are decoded here.
    pub fn read_reg(&mut self, offset: u32) -> u32 {
        let offset = offset & !3;
        if (0x100..0x200).contains(&offset) {
            return self.read_cpu(offset - 0x100);
        }
        if (0x1000..0x2000).contains(&offset) {
            return self.read_dist(offset - 0x1000);
        }
        0
    }

    /// Write a word-aligned register at `offset` from the GIC base.
    pub fn write_reg(&mut self, offset: u32, value: u32) {
        let offset = offset & !3;
        if (0x100..0x200).contains(&offset) {
            self.write_cpu(offset - 0x100, value);
        } else if (0x1000..0x2000).contains(&offset) {
            self.write_dist(offset - 0x1000, value);
        }
    }

    fn select(&self) -> Option<u32> {
        let mut best: Option<(u32, u32)> = None; // (priority, irq)
        for irq in 0..MAX_IRQ {
            let mask = 1u64 << irq;
            if self.enabled & mask == 0 || self.pending & mask == 0 || self.active & mask != 0 {
                continue;
            }
            let prio = u32::from(self.priority[irq]);
            if self.priority_mask != 0 && prio >= self.priority_mask {
                continue;
            }
            match best {
                None => best = Some((prio, irq as u32)),
                Some((bp, _)) if prio < bp => best = Some((prio, irq as u32)),
                _ => {}
            }
        }
        best.map(|(_, irq)| irq)
    }

    fn read_dist(&mut self, offset: u32) -> u32 {
        match offset {
            DCR => self.distributor_control,
            ICTR => 0x1, // 64 IRQs (ITLinesNumber = 1), one CPU
            ISER | ISER1 => self.enabled_bank(offset == ISER1),
            ICER | ICER1 => self.enabled_bank(offset == ICER1),
            ISPR | ISPR1 => self.pending_bank(offset == ISPR1),
            ICPR | ICPR1 => self.pending_bank(offset == ICPR1),
            ISACTIVER | ISACTIVER1 => self.active_bank(offset == ISACTIVER1),
            ICACTIVER | ICACTIVER1 => self.active_bank(offset == ICACTIVER1),
            _ => self.read_bytes(offset),
        }
    }

    fn read_bytes(&self, offset: u32) -> u32 {
        if (IPR..IPR + 0x40).contains(&offset) {
            return self.priority_word(offset - IPR);
        }
        if (IPTR..IPTR + 0x40).contains(&offset) {
            return self.target_word(offset - IPTR);
        }
        if (ICFR..ICFR + 0x10).contains(&offset) {
            return self.config[(offset - ICFR) as usize / 4];
        }
        0
    }

    fn write_dist(&mut self, offset: u32, value: u32) {
        match offset {
            DCR => self.distributor_control = value & 1,
            ISER | ISER1 => {
                let bank = u32::from(offset == ISER1);
                self.enabled |= u64::from(value) << (bank * 32);
            }
            ICER | ICER1 => {
                let bank = u32::from(offset == ICER1);
                self.enabled &= !(u64::from(value) << (bank * 32));
            }
            ISPR | ISPR1 => {
                let bank = u32::from(offset == ISPR1);
                self.pending |= u64::from(value) << (bank * 32);
            }
            ICPR | ICPR1 => {
                let bank = u32::from(offset == ICPR1);
                self.pending &= !(u64::from(value) << (bank * 32));
            }
            ISACTIVER | ISACTIVER1 => {
                let bank = u32::from(offset == ISACTIVER1);
                self.active |= u64::from(value) << (bank * 32);
            }
            ICACTIVER | ICACTIVER1 => {
                let bank = u32::from(offset == ICACTIVER1);
                self.active &= !(u64::from(value) << (bank * 32));
            }
            _ => self.write_bytes(offset, value),
        }
    }

    fn write_bytes(&mut self, offset: u32, value: u32) {
        if (IPR..IPR + 0x40).contains(&offset) {
            let base = (offset - IPR) as usize;
            for i in 0..4 {
                if base + i < MAX_IRQ {
                    self.priority[base + i] = (value >> (8 * i)) as u8;
                }
            }
        } else if (IPTR..IPTR + 0x40).contains(&offset) {
            let base = (offset - IPTR) as usize;
            for i in 0..4 {
                if base + i < MAX_IRQ {
                    self.target[base + i] = (value >> (8 * i)) as u8;
                }
            }
        } else if (ICFR..ICFR + 0x10).contains(&offset) {
            self.config[(offset - ICFR) as usize / 4] = value;
        }
    }

    fn enabled_bank(&self, high: bool) -> u32 {
        (self.enabled >> if high { 32 } else { 0 }) as u32
    }

    fn pending_bank(&self, high: bool) -> u32 {
        (self.pending >> if high { 32 } else { 0 }) as u32
    }

    fn active_bank(&self, high: bool) -> u32 {
        (self.active >> if high { 32 } else { 0 }) as u32
    }

    fn priority_word(&self, byte_offset: u32) -> u32 {
        let mut word = 0u32;
        for i in 0..4 {
            if let Some(p) = self.priority.get((byte_offset as usize) + i) {
                word |= u32::from(*p) << (8 * i);
            }
        }
        word
    }

    fn target_word(&self, byte_offset: u32) -> u32 {
        let mut word = 0u32;
        for i in 0..4 {
            if let Some(t) = self.target.get((byte_offset as usize) + i) {
                word |= u32::from(*t) << (8 * i);
            }
        }
        word
    }

    fn read_cpu(&mut self, offset: u32) -> u32 {
        match offset {
            CICR => self.cpu_control,
            IPMR => self.priority_mask,
            IPBR => self.binary_point,
            IAR => self.ack(),
            EOIR => 0,
            RPR => 0,
            HPPIR => self.select().unwrap_or(SPURIOUS),
            _ => 0,
        }
    }

    fn write_cpu(&mut self, offset: u32, value: u32) {
        match offset {
            CICR => self.cpu_control = value & 1,
            IPMR => self.priority_mask = value & 0xff,
            IPBR => self.binary_point = value & 7,
            IAR => {}
            EOIR => self.eoi(value & 0x3ff),
            _ => {}
        }
    }
}

impl Default for Gic {
    fn default() -> Self {
        Self::new()
    }
}

fn bit(irq: u32) -> Option<u64> {
    if (irq as usize) < MAX_IRQ {
        Some(1u64 << irq)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ack_eoi_and_spurious() {
        let mut gic = Gic::new();
        assert_eq!(gic.ack(), SPURIOUS);
        assert!(!gic.pending());

        gic.write_reg(0x1100, 1 << 2); // ISER0: enable IRQ 2
        gic.send_irq(34);
        // IRQ 34 is disabled, so it must not be delivered.
        assert!(!gic.pending());

        gic.set_enabled(34, true);
        assert!(gic.pending());
        assert_eq!(gic.ack(), 34);
        assert!(!gic.pending());

        // While active it must not be acknowledged again.
        gic.send_irq(34);
        assert!(!gic.pending());

        gic.eoi(34);
        assert_eq!(gic.ack(), 34);
    }

    #[test]
    fn iar_read_acknowledges_and_eoir_retires() {
        let mut gic = Gic::new();
        gic.set_enabled(37, true);
        gic.send_irq(37);
        assert_eq!(gic.read_reg(0x10c), 37); // CPU IAR
        assert_eq!(gic.read_reg(0x10c), SPURIOUS);
        gic.write_reg(0x110, 37); // EOIR
        gic.send_irq(37);
        assert_eq!(gic.read_reg(0x10c), 37);
    }

    #[test]
    fn priority_orders_acknowledgement() {
        let mut gic = Gic::new();
        gic.set_enabled(34, true);
        gic.set_enabled(37, true);
        // IPR word for IRQs 32..35 covers IRQ 34 at byte 2.
        gic.write_reg(0x1420, 0x00ff_0000); // IRQ 34 priority = 0xff
                                            // IRQ 36..39 word: IRQ 37 at byte 1.
        gic.write_reg(0x1424, 0x0000_1000); // IRQ 37 priority = 0x10
        gic.send_irq(34);
        gic.send_irq(37);
        assert_eq!(gic.ack(), 37);
        assert_eq!(gic.ack(), 34);
    }

    #[test]
    fn enable_bank_two_reaches_irq_32_plus() {
        let mut gic = Gic::new();
        gic.write_reg(0x1104, 1 << 2); // ISER1: IRQ 34
        assert!(gic.is_enabled(34));
        gic.write_reg(0x1184, 1 << 2); // ICER1
        assert!(!gic.is_enabled(34));
    }
}
