/*!
 * The physical Versatile Express machine.
 *
 * [`Machine`] owns flat RAM plus the devices and implements [`ldlt_arm_core::Bus`],
 * so the CPU can run against it directly.  The address map is the subset of
 * the VExpress device tree used by Linux 3.10:
 *
 * ```text
 * 0x0000_0000  RAM                  ram_size (default 20 MiB)
 * 0x1000_0000  system registers     0x1000
 * 0x1000_1000  system controller    0x8000 (CTRL0; CTRL1 modelled as zero)
 * 0x1000_9000  UART0 (PL011)        0x1000, IRQ 37
 * 0x1001_1000  SP804 dual timer     0x1000, IRQ 34
 * 0x1001_5000  virtio-mmio 9P     0x1000, IRQ 47 (stub when no share)
 * 0x1001_6000  virtio-mmio net    0x1000, IRQ 48 (stub when no NIC)
 * 0x1002_0000  Brix virtual GPU    2 MiB display/input window (no IRQ)
 * 0x1e00_0000  GIC                  0x2000 (CPU iface +0x100, dist +0x1000)
 * ```
 *
 * Accesses outside RAM and these windows return [`Trap::DataAbort`].  Every
 * other access is total.
 */

use alloc::boxed::Box;
use alloc::vec::Vec;

use ldlt_arm9p::HostFs;
use ldlt_arm_core::{Bus, Trap};

use crate::brix_gpu::{BrixGpu, BRIX_GPU_BASE, BRIX_GPU_SIZE};
use crate::gic::Gic;
use crate::ram::Ram;
use crate::sysctl::SysCtrl;
use crate::sysreg::SysRegs;
use crate::timer::Timer;
use crate::uart::Uart;
use crate::virtio9p::{Virtio9p, VIRTIO_IRQ};
use crate::virtio_net::{VirtioNet, VIRTIO_NET_IRQ};

/// Default RAM size: 20 MiB.
pub const DEFAULT_RAM_SIZE: usize = 20 * 1024 * 1024;

/// System-register block base.
pub const SYSREG_BASE: u32 = 0x1000_0000;
/// System-controller (SP810) base.
pub const SYSCTL_BASE: u32 = 0x1000_1000;
/// UART0 base.
pub const UART0_BASE: u32 = 0x1000_9000;
/// Dual-timer base.
pub const TIMER_BASE: u32 = 0x1001_1000;
/// virtio-mmio 9P base.
pub const VIRTIO_BASE: u32 = 0x1001_5000;
/// virtio-mmio network device base.
pub const VIRTIO_NET_BASE: u32 = 0x1001_6000;
/// GIC base (CPU interface at +0x100, distributor at +0x1000).
pub const GIC_BASE: u32 = 0x1e00_0000;

/// UART0 interrupt id.
pub const UART0_IRQ: u32 = 37;
/// Dual-timer interrupt id.
pub const TIMER_IRQ: u32 = 34;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Region {
    SysRegs,
    SysCtrl,
    Uart,
    Timer,
    Virtio,
    VirtioNet,
    Gic,
}

/// The complete machine: RAM + all devices.
pub struct Machine {
    ram: Ram,
    sysreg: SysRegs,
    sysctl: SysCtrl,
    uart: Uart,
    timer: Timer,
    gic: Gic,
    virtio9p: Option<Virtio9p>,
    virtio_net: Option<VirtioNet>,
    brix_gpu: BrixGpu,
    now_ns: u64,
    /// Previous state of the timer IRQ line, for rising-edge delivery.
    timer_irq_prev: bool,
}

impl Machine {
    /// Build a machine with `ram_size` bytes of contiguous RAM at physical 0.
    pub fn new(ram_size: usize) -> Self {
        Self::with_ram(Ram::new(ram_size))
    }

    /// Build a Brix guest machine: up to 256 MiB at physical zero and any
    /// additional RAM in a high bank above the fixed MMIO/GIC window.
    pub fn new_guest(ram_size: usize) -> Self {
        Self::with_ram(Ram::with_guest_layout(ram_size))
    }

    fn with_ram(ram: Ram) -> Self {
        Self {
            ram,
            sysreg: SysRegs::new(),
            sysctl: SysCtrl::new(),
            uart: Uart::new(),
            timer: Timer::new(),
            gic: Gic::new(),
            virtio9p: None,
            virtio_net: None,
            brix_gpu: BrixGpu::new(),
            now_ns: 0,
            timer_irq_prev: false,
        }
    }

    /// Build a machine with a real virtio-9p device over `host`, exported to
    /// the guest under the 9P mount `tag`.
    pub fn with_9p(ram_size: usize, host: Box<dyn HostFs>, tag: &[u8]) -> Self {
        let mut machine = Self::new(ram_size);
        machine.install_9p(host, tag);
        machine
    }

    /// Guest-layout sibling of [`Machine::with_9p`].
    pub fn with_9p_guest(ram_size: usize, host: Box<dyn HostFs>, tag: &[u8]) -> Self {
        let mut machine = Self::new_guest(ram_size);
        machine.install_9p(host, tag);
        machine
    }

    /// Install (or replace) the virtio-9p backend on an existing machine.
    pub fn install_9p(&mut self, host: Box<dyn HostFs>, tag: &[u8]) {
        self.virtio9p = Some(Virtio9p::new(host, tag));
    }

    /// Install (or replace) the virtio-net NIC with a persistent MAC address.
    pub fn install_net(&mut self, mac: [u8; 6]) {
        self.virtio_net = Some(VirtioNet::new(mac));
    }

    /// Build a machine with a virtio-net NIC using `mac`.
    pub fn with_net(ram_size: usize, mac: [u8; 6]) -> Self {
        let mut machine = Self::new(ram_size);
        machine.install_net(mac);
        machine
    }

    /// Take all Ethernet frames the guest transmitted (virtio net headers
    /// stripped).  Empty when no NIC is installed.
    pub fn take_net_tx_frames(&mut self) -> Vec<Vec<u8>> {
        match self.virtio_net.as_mut() {
            Some(dev) => dev.drain_tx_frames(),
            None => Vec::new(),
        }
    }

    /// Take the oldest Ethernet frame the guest transmitted, if any.
    pub fn take_net_tx_frame(&mut self) -> Option<Vec<u8>> {
        match self.virtio_net.as_mut() {
            Some(dev) => dev.take_tx_frame(),
            None => None,
        }
    }

    /// Inject one Ethernet frame toward the guest's virtio-net RX queue.
    /// Returns false when no NIC is installed or no RX buffer is available.
    pub fn push_net_rx_frame(&mut self, frame: &[u8]) -> bool {
        let pushed = match self.virtio_net.as_mut() {
            Some(dev) => dev.push_rx_frame(&mut self.ram, frame),
            None => false,
        };
        if let Some(dev) = self.virtio_net.as_mut() {
            if dev.take_irq() {
                self.gic.send_irq(VIRTIO_NET_IRQ);
            }
        }
        pushed
    }

    /// Build the default machine (20 MiB RAM).
    pub fn with_defaults() -> Self {
        Self::new(DEFAULT_RAM_SIZE)
    }

    /// Load bytes into RAM as a loader operation (no device effects).
    pub fn load(&mut self, addr: u32, bytes: &[u8]) -> Result<(), Trap> {
        self.ram.load(addr, bytes)
    }

    /// Last guest time supplied to [`Machine::poll`].
    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    /// Advance device time.  The timer model derives counters and deadlines
    /// solely from `now_ns`; the system clock register follows it too.
    pub fn poll(&mut self, now_ns: u64) {
        self.now_ns = now_ns;
        self.sysreg.set_now(now_ns);
        let fired = self.timer.poll(now_ns);
        let high = self.timer.irq_high();
        if fired || (high && !self.timer_irq_prev) {
            self.gic.send_irq(TIMER_IRQ);
        }
        self.timer_irq_prev = high;

        // RX is level-triggered: if input is still queued and the RX
        // interrupt is unmasked, keep the line asserted after an EOI.
        if self.uart.rx_ready() && self.uart.imsc() & crate::uart::INT_RX != 0 {
            self.gic.send_irq(UART0_IRQ);
        }
    }

    /// True when the GIC has an interrupt ready for the CPU.
    pub fn irq_pending(&self) -> bool {
        self.gic.pending()
    }

    /// Acknowledge the highest-priority interrupt (1023 when none).
    pub fn ack_irq(&mut self) -> u32 {
        self.gic.ack()
    }

    /// End-of-interrupt for `irq`.
    pub fn eoi(&mut self, irq: u32) {
        self.gic.eoi(irq);
    }

    /// Drain bytes written to UART0's data register.
    pub fn take_uart_tx(&mut self) -> Vec<u8> {
        self.uart.take_tx()
    }

    /// Feed host input to UART0, raising IRQ 37 when the RX interrupt is
    /// unmasked.
    pub fn push_uart_rx(&mut self, bytes: &[u8]) {
        self.uart.push_rx(bytes);
        if self.uart.irq_asserted() {
            self.gic.send_irq(UART0_IRQ);
        }
    }

    /// True when UART0 has input waiting to be read.
    pub fn uart_rx_ready(&self) -> bool {
        self.uart.rx_ready()
    }

    /// Borrow the Brix virtual GPU display window.
    pub fn brix_gpu(&self) -> &BrixGpu {
        &self.brix_gpu
    }

    /// Mutably borrow the Brix virtual GPU display window.
    pub fn brix_gpu_mut(&mut self) -> &mut BrixGpu {
        &mut self.brix_gpu
    }

    /// Borrow RAM.
    pub fn ram(&self) -> &Ram {
        &self.ram
    }

    /// Mutably borrow RAM.
    pub fn ram_mut(&mut self) -> &mut Ram {
        &mut self.ram
    }

    /// Borrow the UART.
    pub fn uart(&self) -> &Uart {
        &self.uart
    }

    /// Mutably borrow the UART.
    pub fn uart_mut(&mut self) -> &mut Uart {
        &mut self.uart
    }

    /// Borrow the GIC.
    pub fn gic(&self) -> &Gic {
        &self.gic
    }

    /// Mutably borrow the GIC.
    pub fn gic_mut(&mut self) -> &mut Gic {
        &mut self.gic
    }

    /// Borrow the timer.
    pub fn timer(&self) -> &Timer {
        &self.timer
    }

    /// Mutably borrow the timer.
    pub fn timer_mut(&mut self) -> &mut Timer {
        &mut self.timer
    }

    /// Borrow the system registers.
    pub fn sysreg(&self) -> &SysRegs {
        &self.sysreg
    }

    /// Mutably borrow the system registers.
    pub fn sysreg_mut(&mut self) -> &mut SysRegs {
        &mut self.sysreg
    }

    /// Borrow the system controller.
    pub fn sysctl(&self) -> &SysCtrl {
        &self.sysctl
    }

    // -- Address decoding ---------------------------------------------------

    fn gpu_offset(addr: u32) -> Option<usize> {
        let relative = addr.checked_sub(BRIX_GPU_BASE)? as usize;
        if relative < BRIX_GPU_SIZE {
            Some(relative)
        } else {
            None
        }
    }

    fn decode(addr: u32) -> Option<(Region, u32)> {
        if (SYSREG_BASE..SYSREG_BASE + 0x1000).contains(&addr) {
            Some((Region::SysRegs, addr - SYSREG_BASE))
        } else if (SYSCTL_BASE..SYSCTL_BASE + 0x8000).contains(&addr) {
            Some((Region::SysCtrl, addr - SYSCTL_BASE))
        } else if (UART0_BASE..UART0_BASE + 0x1000).contains(&addr) {
            Some((Region::Uart, addr - UART0_BASE))
        } else if (TIMER_BASE..TIMER_BASE + 0x1000).contains(&addr) {
            Some((Region::Timer, addr - TIMER_BASE))
        } else if (VIRTIO_BASE..VIRTIO_BASE + 0x1000).contains(&addr) {
            Some((Region::Virtio, addr - VIRTIO_BASE))
        } else if (VIRTIO_NET_BASE..VIRTIO_NET_BASE + 0x1000).contains(&addr) {
            Some((Region::VirtioNet, addr - VIRTIO_NET_BASE))
        } else if (GIC_BASE..GIC_BASE + 0x2000).contains(&addr) {
            Some((Region::Gic, addr - GIC_BASE))
        } else {
            None
        }
    }

    fn mmio_read(&mut self, region: Region, offset: u32) -> u32 {
        match region {
            Region::SysRegs => self.sysreg.read_reg(offset),
            Region::SysCtrl => self.sysctl.read_reg(offset),
            Region::Uart => self.uart.read_reg(offset),
            Region::Timer => self.timer.read_reg(offset),
            Region::Virtio => match self.virtio9p.as_mut() {
                Some(dev) => dev.read_reg(offset),
                None => 0,
            },
            Region::VirtioNet => match self.virtio_net.as_mut() {
                Some(dev) => dev.read_reg(offset, &self.ram),
                None => 0,
            },
            Region::Gic => self.gic.read_reg(offset),
        }
    }

    fn mmio_write(&mut self, region: Region, offset: u32, value: u32) {
        match region {
            Region::SysRegs => self.sysreg.write_reg(offset, value),
            Region::SysCtrl => self.sysctl.write_reg(offset, value),
            Region::Uart => {
                self.uart.write_reg(offset, value);
                if self.uart.irq_asserted() {
                    self.gic.send_irq(UART0_IRQ);
                }
            }
            Region::Timer => self.timer.write_reg(offset, value),
            Region::Virtio => {
                if let Some(dev) = self.virtio9p.as_mut() {
                    dev.write_reg(offset, value, &mut self.ram);
                    if dev.take_irq() {
                        self.gic.send_irq(VIRTIO_IRQ);
                    }
                }
            }
            Region::VirtioNet => {
                if let Some(dev) = self.virtio_net.as_mut() {
                    dev.write_reg(offset, value, &mut self.ram);
                    if dev.take_irq() {
                        self.gic.send_irq(VIRTIO_NET_IRQ);
                    }
                }
            }
            Region::Gic => self.gic.write_reg(offset, value),
        }
    }

    fn read8(&mut self, addr: u32) -> Result<u8, Trap> {
        if self.ram.contains(addr, 1) {
            return self.ram.read_u8(addr);
        }
        if let Some(offset) = Self::gpu_offset(addr) {
            return Ok(self.brix_gpu.read_u8(offset));
        }
        if let Some((region, offset)) = Self::decode(addr) {
            let word = self.mmio_read(region, offset & !3);
            return Ok((word >> (8 * (offset & 3))) as u8);
        }
        Err(Trap::DataAbort)
    }

    fn write8(&mut self, addr: u32, value: u8) -> Result<(), Trap> {
        if self.ram.contains(addr, 1) {
            return self.ram.write_u8(addr, value);
        }
        if let Some(offset) = Self::gpu_offset(addr) {
            self.brix_gpu.write_u8(offset, value);
            return Ok(());
        }
        if let Some((region, offset)) = Self::decode(addr) {
            let aligned = offset & !3;
            if offset & 3 == 0 {
                self.mmio_write(region, aligned, u32::from(value));
            } else {
                let shift = 8 * (offset & 3);
                let old = self.mmio_read(region, aligned);
                let merged = (old & !(0xffu32 << shift)) | (u32::from(value) << shift);
                self.mmio_write(region, aligned, merged);
            }
            return Ok(());
        }
        Err(Trap::DataAbort)
    }

    fn read16(&mut self, addr: u32) -> Result<u16, Trap> {
        if self.ram.contains(addr, 2) {
            return self.ram.read_u16(addr);
        }
        if addr & 1 != 0 {
            return Err(Trap::Unaligned);
        }
        if let Some(offset) = Self::gpu_offset(addr) {
            return Ok(self.brix_gpu.read_u16(offset));
        }
        if let Some((region, offset)) = Self::decode(addr) {
            let word = self.mmio_read(region, offset & !3);
            return Ok((word >> (8 * (offset & 3))) as u16);
        }
        Err(Trap::DataAbort)
    }

    fn write16(&mut self, addr: u32, value: u16) -> Result<(), Trap> {
        if self.ram.contains(addr, 2) {
            return self.ram.write_u16(addr, value);
        }
        if addr & 1 != 0 {
            return Err(Trap::Unaligned);
        }
        if let Some(offset) = Self::gpu_offset(addr) {
            self.brix_gpu.write_u16(offset, value);
            return Ok(());
        }
        if let Some((region, offset)) = Self::decode(addr) {
            let aligned = offset & !3;
            if offset & 3 == 0 {
                self.mmio_write(region, aligned, u32::from(value));
            } else {
                let shift = 8 * (offset & 3);
                let old = self.mmio_read(region, aligned);
                let merged = (old & !(0xffffu32 << shift)) | (u32::from(value) << shift);
                self.mmio_write(region, aligned, merged);
            }
            return Ok(());
        }
        Err(Trap::DataAbort)
    }

    fn read32(&mut self, addr: u32) -> Result<u32, Trap> {
        if self.ram.contains(addr, 4) {
            return self.ram.read_u32(addr);
        }
        if addr & 3 == 0 {
            if let Some(offset) = Self::gpu_offset(addr) {
                return Ok(self.brix_gpu.read_u32(offset));
            }
            if let Some((region, offset)) = Self::decode(addr) {
                return Ok(self.mmio_read(region, offset));
            }
            return Err(Trap::DataAbort);
        }
        let mut value = 0u32;
        for i in 0..4 {
            value |= u32::from(self.read8(addr.wrapping_add(i))?) << (8 * i);
        }
        Ok(value)
    }

    fn write32(&mut self, addr: u32, value: u32) -> Result<(), Trap> {
        if self.ram.contains(addr, 4) {
            return self.ram.write_u32(addr, value);
        }
        if addr & 3 == 0 {
            if let Some(offset) = Self::gpu_offset(addr) {
                self.brix_gpu.write_u32(offset, value);
                return Ok(());
            }
            if let Some((region, offset)) = Self::decode(addr) {
                self.mmio_write(region, offset, value);
                return Ok(());
            }
            return Err(Trap::DataAbort);
        }
        for i in 0..4 {
            self.write8(addr.wrapping_add(i), (value >> (8 * i)) as u8)?;
        }
        Ok(())
    }

    // -- Inherent word/halfword helpers (the Bus trait also overrides these) -

    /// Native little-endian byte read (RAM or MMIO).
    pub fn read_u8(&mut self, addr: u32) -> Result<u8, Trap> {
        self.read8(addr)
    }

    /// Native little-endian byte write (RAM or MMIO).
    pub fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap> {
        self.write8(addr, value)
    }

    /// Native little-endian halfword read.
    pub fn read_u16(&mut self, addr: u32) -> Result<u16, Trap> {
        self.read16(addr)
    }

    /// Native little-endian halfword write.
    pub fn write_u16(&mut self, addr: u32, value: u16) -> Result<(), Trap> {
        self.write16(addr, value)
    }

    /// Native little-endian word read.
    pub fn read_u32(&mut self, addr: u32) -> Result<u32, Trap> {
        self.read32(addr)
    }

    /// Native little-endian word write.
    pub fn write_u32(&mut self, addr: u32, value: u32) -> Result<(), Trap> {
        self.write32(addr, value)
    }
}

impl Default for Machine {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl Bus for Machine {
    fn read_u8(&mut self, addr: u32) -> Result<u8, Trap> {
        self.read8(addr)
    }

    fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap> {
        self.write8(addr, value)
    }

    fn read_u32(&mut self, addr: u32) -> Result<u32, Trap> {
        self.read32(addr)
    }

    fn write_u32(&mut self, addr: u32, value: u32) -> Result<(), Trap> {
        self.write32(addr, value)
    }

    fn read_u16(&mut self, addr: u32) -> Result<u16, Trap> {
        self.read16(addr)
    }

    fn write_u16(&mut self, addr: u32, value: u16) -> Result<(), Trap> {
        self.write16(addr, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysctl::CTRL0;

    #[test]
    fn virtio_window_routes_to_installed_device() {
        struct EmptyFs;
        impl HostFs for EmptyFs {
            fn root(&mut self) -> Result<ldlt_arm9p::Entry, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn lookup(
                &mut self,
                _dir: ldlt_arm9p::Entry,
                _name: &[u8],
            ) -> Result<ldlt_arm9p::Entry, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn meta(
                &mut self,
                _entry: ldlt_arm9p::Entry,
            ) -> Result<ldlt_arm9p::Meta, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn read(
                &mut self,
                _entry: ldlt_arm9p::Entry,
                _offset: u64,
                _count: u32,
            ) -> Result<Vec<u8>, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn write(
                &mut self,
                _entry: ldlt_arm9p::Entry,
                _offset: u64,
                _data: &[u8],
            ) -> Result<u32, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn read_dir(
                &mut self,
                _entry: ldlt_arm9p::Entry,
            ) -> Result<Vec<ldlt_arm9p::DirEntry>, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn create(
                &mut self,
                _dir: ldlt_arm9p::Entry,
                _name: &[u8],
                _is_dir: bool,
            ) -> Result<ldlt_arm9p::Entry, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn remove(&mut self, _entry: ldlt_arm9p::Entry) -> Result<(), ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn rename(
                &mut self,
                _dir: ldlt_arm9p::Entry,
                _old: &[u8],
                _new: &[u8],
            ) -> Result<ldlt_arm9p::Entry, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
            fn truncate(
                &mut self,
                _entry: ldlt_arm9p::Entry,
            ) -> Result<ldlt_arm9p::Entry, ldlt_arm9p::Errno> {
                Err(ldlt_arm9p::Errno::NotFound)
            }
        }

        let mut m = Machine::with_9p(0x1_0000, Box::new(EmptyFs), b"share");
        assert_eq!(m.read_u32(VIRTIO_BASE).unwrap(), 0x7472_6976);
        assert_eq!(m.read_u32(VIRTIO_BASE + 0x008).unwrap(), 9);
        assert_eq!(m.read_u32(VIRTIO_BASE + 0x034).unwrap(), 256);
        assert_eq!(m.read_u32(VIRTIO_BASE + 0x100).unwrap(), 0x6873_0005);

        // A notification with no configured queue is harmless and quiet.
        m.write_u32(VIRTIO_BASE + 0x050, 0).unwrap();
        assert!(!m.irq_pending());

        // Without a share the window is still the silent stub.
        let mut stub = Machine::new(0x1000);
        assert_eq!(stub.read_u32(VIRTIO_BASE).unwrap(), 0);
        stub.write_u32(VIRTIO_BASE + 0x050, 0xffff_ffff).unwrap();
    }

    #[test]
    fn virtio_net_window_routes_and_raises_irq_48() {
        const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

        // Off by default: silent stub, no panic, no host traffic.
        let mut stub = Machine::new(0x1000);
        assert_eq!(stub.read_u32(VIRTIO_NET_BASE).unwrap(), 0);
        stub.write_u32(VIRTIO_NET_BASE + 0x050, 0xffff_ffff)
            .unwrap();
        assert!(stub.take_net_tx_frames().is_empty());
        assert!(stub.take_net_tx_frame().is_none());
        assert!(!stub.push_net_rx_frame(b"frame"));

        let mut m = Machine::with_net(0x1_0000, MAC);
        assert_eq!(m.read_u32(VIRTIO_NET_BASE).unwrap(), 0x7472_6976);
        assert_eq!(m.read_u32(VIRTIO_NET_BASE + 0x008).unwrap(), 1);
        assert_eq!(m.read_u32(VIRTIO_NET_BASE + 0x034).unwrap(), 256);
        assert_eq!(m.read_u32(VIRTIO_NET_BASE + 0x100).unwrap(), 0x1200_5452);
        assert_eq!(m.read_u32(VIRTIO_NET_BASE + 0x104).unwrap(), 0x0001_5634);

        // A notification with no configured queue is harmless and quiet.
        m.write_u32(VIRTIO_NET_BASE + 0x050, 1).unwrap();
        assert!(!m.irq_pending());

        // Configure RX queue 0 (one descriptor) and enable IRQ 48 (SPI 16,
        // ISER1 bit 16).
        m.write_u32(VIRTIO_NET_BASE + 0x028, 4096).unwrap(); // guest page size
        m.write_u32(VIRTIO_NET_BASE + 0x030, 0).unwrap(); // queue select RX
        m.write_u32(VIRTIO_NET_BASE + 0x038, 1).unwrap(); // queue num
        m.write_u32(VIRTIO_NET_BASE + 0x03c, 0).unwrap(); // queue align
        m.write_u32(VIRTIO_NET_BASE + 0x040, 1).unwrap(); // queue pfn -> 0x1000
        m.write_u32(GIC_BASE + 0x1104, 1 << 16).unwrap();

        // Descriptor 0 at 0x1000: writable 256-byte buffer at 0x2000.
        m.write_u32(0x1000, 0x2000).unwrap();
        m.write_u32(0x1004, 0).unwrap();
        m.write_u32(0x1008, 256).unwrap();
        m.write_u16(0x100c, 2).unwrap(); // DESC_F_WRITE
        m.write_u16(0x100e, 0).unwrap();
        // Avail ring at 0x1010: idx = 1, ring[0] = head 0.
        m.write_u16(0x1014, 0).unwrap();
        m.write_u16(0x1012, 1).unwrap();

        let frame = b"\xff\xff\xff\xff\xff\xff\x52\x54\x00\x12\x34\x56\x08\x06";
        assert!(m.push_net_rx_frame(frame));
        assert!(m.irq_pending());
        assert_eq!(m.ack_irq(), crate::virtio_net::VIRTIO_NET_IRQ);
        m.eoi(crate::virtio_net::VIRTIO_NET_IRQ);
        assert!(!m.irq_pending());

        // 10-byte zero header then the frame at 0x2000.
        for i in 0..10u32 {
            assert_eq!(m.read_u8(0x2000 + i).unwrap(), 0);
        }
        for (i, b) in frame.iter().enumerate() {
            assert_eq!(m.read_u8(0x2000 + 10 + i as u32).unwrap(), *b);
        }
        // Used idx at 0x1018 + 2 advanced to 1.
        assert_eq!(m.read_u16(0x101a).unwrap(), 1);
    }

    #[test]
    fn word_access_to_each_device() {
        let mut m = Machine::new(0x1000);

        // System registers.
        assert_eq!(m.read_u32(SYSREG_BASE).unwrap(), crate::sysreg::SYS_ID);
        // System controller.
        assert_eq!(m.read_u32(SYSCTL_BASE + CTRL0).unwrap(), 0x002a_8000);
        // UART data register: a word write emits one byte.
        m.write_u32(UART0_BASE, u32::from(b'Z')).unwrap();
        assert_eq!(m.take_uart_tx(), b"Z");
        // Timer load/control registers.
        m.write_u32(TIMER_BASE + crate::timer::LOAD1, 1234).unwrap();
        assert_eq!(m.read_u32(TIMER_BASE + crate::timer::LOAD1).unwrap(), 1234);
        // GIC distributor type register.
        assert_eq!(m.read_u32(GIC_BASE + 0x1004).unwrap(), 0x1);
        // virtio-mmio stub never panics and reads zero.
        assert_eq!(m.read_u32(VIRTIO_BASE).unwrap(), 0);
        m.write_u32(VIRTIO_BASE + 0x50, 0xffff_ffff).unwrap();
        // Brix virtual GPU window routes byte/word accesses to the device.
        let fb_word = crate::brix_gpu::BRIX_GPU_BASE + crate::brix_gpu::BRIX_GPU_FB_OFFSET as u32;
        m.write_u32(fb_word, 0x1122_3344).unwrap();
        assert_eq!(m.read_u32(fb_word).unwrap(), 0x1122_3344);
        assert_eq!(m.read_u8(fb_word + 1).unwrap(), 0x33);
        let seq_word = crate::brix_gpu::BRIX_GPU_BASE + 0x20;
        m.write_u32(seq_word, 9).unwrap();
        assert_eq!(m.brix_gpu().seq(), 9);
        assert_eq!(
            m.read_u32(crate::brix_gpu::BRIX_GPU_BASE + crate::brix_gpu::BRIX_GPU_SIZE as u32),
            Err(Trap::DataAbort)
        );
    }

    #[test]
    fn byte_access_to_ram_and_unmapped_fault() {
        let mut m = Machine::new(0x1000);
        m.write_u8(0x42, 0x5a).unwrap();
        assert_eq!(m.read_u8(0x42).unwrap(), 0x5a);
        m.write_u32(0x100, 0xdead_beef).unwrap();
        assert_eq!(m.read_u8(0x100).unwrap(), 0xef);
        assert_eq!(m.read_u16(0x100).unwrap(), 0xbeef);

        assert_eq!(m.read_u8(0x2000), Err(Trap::DataAbort));
        assert_eq!(m.write_u32(0x2000, 1), Err(Trap::DataAbort));
        assert_eq!(m.read_u32(0x0fff), Err(Trap::DataAbort));
    }

    #[test]
    fn clock_and_timer_irq_through_machine() {
        let mut m = Machine::new(0x1000);
        m.poll(1_000_000);
        assert_eq!(
            m.read_u32(SYSREG_BASE + crate::sysreg::CLOCK_24MHZ)
                .unwrap(),
            24_000
        );

        // Timer 1: Load=100, En | IntEnable | Periodic | 32-bit.
        m.write_u32(TIMER_BASE + crate::timer::LOAD1, 100).unwrap();
        m.write_u32(TIMER_BASE + crate::timer::CONTROL1, 0xe2)
            .unwrap();
        // Enable IRQ 34 in the GIC (ISER1, bit 2).
        m.write_u32(GIC_BASE + 0x1104, 1 << 2).unwrap();
        m.poll(1_100_000);
        assert!(m.irq_pending());
        assert_eq!(m.ack_irq(), TIMER_IRQ);
        m.eoi(TIMER_IRQ);
        assert!(!m.irq_pending());

        // IntClr drops the level; a later poll at the same time is quiet.
        m.write_u32(TIMER_BASE + crate::timer::INTCLR1, 1).unwrap();
        m.poll(1_100_000);
        assert!(!m.irq_pending());
    }

    #[test]
    fn uart_rx_raises_irq_37() {
        let mut m = Machine::new(0x1000);
        m.write_u32(UART0_BASE + crate::uart::IMSC, crate::uart::INT_RX)
            .unwrap();
        // Enable IRQ 37 in the GIC (ISER1, bit 5).
        m.write_u32(GIC_BASE + 0x1104, 1 << 5).unwrap();
        assert!(!m.irq_pending());

        m.push_uart_rx(b"hi");
        assert!(m.uart_rx_ready());
        assert!(m.irq_pending());
        assert_eq!(m.ack_irq(), UART0_IRQ);
        m.eoi(UART0_IRQ);

        assert_eq!(m.read_u8(UART0_BASE).unwrap(), b'h');
        assert_eq!(m.read_u8(UART0_BASE).unwrap(), b'i');
        assert!(!m.uart_rx_ready());
    }
}
