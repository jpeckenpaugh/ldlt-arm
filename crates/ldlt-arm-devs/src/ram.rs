/*!
 * Flat physical RAM.
 *
 * The JS `MemoryController` falls through to the host `Uint8Array` for any
 * address not claimed by an I/O device.  This is the same idea with an
 * explicit bound: accesses outside `0..len` are [`Trap::DataAbort`]s.
 */

use alloc::vec;
use alloc::vec::Vec;

use ldlt_arm_core::{Bus, Trap};

/// End of the low RAM bank on the Brix machine. Addresses at and above this
/// point belong to the fixed VExpress MMIO window (`0x1000_0000..0x1022_0000`
/// and the GIC at `0x1e00_0000`) until [`RAM_HIGH_BASE`].
pub const RAM_LOW_MAX: usize = 0x1000_0000;
/// Start of the optional high RAM bank used when the guest selects more than
/// 256 MiB, leaving the MMIO/GIC window as a physical hole.
pub const RAM_HIGH_BASE: u32 = 0x2000_0000;

/// Byte-addressable little-endian RAM.
///
/// A contiguous `Ram::new(size)` maps physical `0..size`. The guest layout
/// (`Ram::with_guest_layout`) keeps the compact backing store (the holes are
/// not allocated) but maps anything above [`RAM_LOW_MAX`] at
/// [`RAM_HIGH_BASE`], so the Brix MMIO window stays visible to the machine.
pub struct Ram {
    data: Vec<u8>,
    low_len: usize,
    high_base: Option<u32>,
}

impl Ram {
    /// Allocate `size` zero-filled bytes at physical zero.
    pub fn new(size: usize) -> Self {
        Self {
            data: vec![0u8; size],
            low_len: size,
            high_base: None,
        }
    }

    /// Allocate a Brix guest RAM layout: up to 256 MiB at physical zero, then
    /// the remainder at [`RAM_HIGH_BASE`] above the fixed device window.
    pub fn with_guest_layout(size: usize) -> Self {
        if size > RAM_LOW_MAX {
            Self {
                data: vec![0u8; size],
                low_len: RAM_LOW_MAX,
                high_base: Some(RAM_HIGH_BASE),
            }
        } else {
            Self::new(size)
        }
    }

    /// Number of bytes in the backing array.
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// True when the array has zero length.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Borrow the raw backing bytes (test/loader convenience for flat RAM).
    ///
    /// For a guest layout with a high bank this is the compact backing store,
    /// not an address-indexed view; use [`Ram::slice`] for physical addresses.
    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    /// Mutably borrow the raw backing bytes (test/loader convenience).
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Borrow `len` bytes starting at physical address `addr`.
    pub fn slice(&self, addr: u32, len: usize) -> Option<&[u8]> {
        let start = self.offset(addr, len)?;
        self.data.get(start..start + len)
    }

    /// Mutably borrow `len` bytes starting at physical address `addr`.
    pub fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
        let start = self.offset(addr, len)?;
        self.data.get_mut(start..start + len)
    }

    /// True when `[addr, addr + width)` lies in RAM.
    #[inline]
    pub fn contains(&self, addr: u32, width: usize) -> bool {
        self.offset(addr, width).is_some()
    }

    fn offset(&self, addr: u32, width: usize) -> Option<usize> {
        let start = addr as usize;
        let end = start.checked_add(width)?;
        if end <= self.low_len {
            return Some(start);
        }
        let high_base = usize::try_from(self.high_base?).ok()?;
        if start < high_base {
            return None;
        }
        let rel = start - high_base;
        let high_len = self.data.len().checked_sub(self.low_len)?;
        if rel.checked_add(width)? <= high_len {
            Some(self.low_len + rel)
        } else {
            None
        }
    }

    /// Copy `bytes` to `addr` as a loader operation.  Not a bus access, so it
    /// never has device side effects.  Returns [`Trap::DataAbort`] if any byte
    /// falls outside RAM.
    pub fn load(&mut self, addr: u32, bytes: &[u8]) -> Result<(), Trap> {
        let slot = self.slice_mut(addr, bytes.len()).ok_or(Trap::DataAbort)?;
        slot.copy_from_slice(bytes);
        Ok(())
    }

    fn check(&self, addr: u32, width: usize) -> Result<usize, Trap> {
        self.offset(addr, width).ok_or(Trap::DataAbort)
    }

    /// Little-endian byte read.
    pub fn read_u8(&self, addr: u32) -> Result<u8, Trap> {
        let i = self.check(addr, 1)?;
        Ok(self.data[i])
    }

    /// Little-endian byte write.
    pub fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap> {
        let i = self.check(addr, 1)?;
        self.data[i] = value;
        Ok(())
    }

    /// Little-endian halfword read.
    pub fn read_u16(&self, addr: u32) -> Result<u16, Trap> {
        let i = self.check(addr, 2)?;
        Ok(u16::from_le_bytes([self.data[i], self.data[i + 1]]))
    }

    /// Little-endian halfword write.
    pub fn write_u16(&mut self, addr: u32, value: u16) -> Result<(), Trap> {
        let i = self.check(addr, 2)?;
        self.data[i..i + 2].copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    /// Little-endian word read.
    pub fn read_u32(&self, addr: u32) -> Result<u32, Trap> {
        let i = self.check(addr, 4)?;
        Ok(u32::from_le_bytes([
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]))
    }

    /// Little-endian word write.
    pub fn write_u32(&mut self, addr: u32, value: u32) -> Result<(), Trap> {
        let i = self.check(addr, 4)?;
        self.data[i..i + 4].copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
}

impl Bus for Ram {
    fn read_u8(&mut self, addr: u32) -> Result<u8, Trap> {
        Ram::read_u8(self, addr)
    }

    fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap> {
        Ram::write_u8(self, addr, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_store_and_unmapped_fault() {
        let mut ram = Ram::new(64);
        ram.write_u8(3, 0xab).unwrap();
        assert_eq!(ram.read_u8(3).unwrap(), 0xab);

        ram.write_u32(4, 0x1122_3344).unwrap();
        assert_eq!(ram.read_u32(4).unwrap(), 0x1122_3344);
        assert_eq!(ram.read_u16(6).unwrap(), 0x1122);

        ram.load(8, b"hello").unwrap();
        assert_eq!(&ram.as_slice()[8..13], b"hello");

        assert_eq!(ram.read_u8(64), Err(Trap::DataAbort));
        assert_eq!(ram.read_u32(61), Err(Trap::DataAbort));
        assert_eq!(ram.write_u8(64, 1), Err(Trap::DataAbort));
        assert_eq!(ram.load(62, b"abcd"), Err(Trap::DataAbort));
    }

    #[test]
    fn guest_layout_leaves_device_hole_unmapped() {
        let size = RAM_LOW_MAX + 0x1000_0000; // 512 MiB
        let mut ram = Ram::with_guest_layout(size);
        assert_eq!(ram.len(), size);
        assert!(ram.contains(0, 4));
        assert!(ram.contains(RAM_LOW_MAX as u32 - 4, 4));
        assert!(!ram.contains(RAM_LOW_MAX as u32, 4));
        assert!(!ram.contains(0x1002_0000, 4));
        assert!(!ram.contains(0x1e00_0000, 4));
        assert!(ram.contains(RAM_HIGH_BASE, 4));
        assert!(ram.write_u32(RAM_HIGH_BASE, 0x1122_3344).is_ok());
        assert_eq!(ram.read_u32(RAM_HIGH_BASE).unwrap(), 0x1122_3344);
        assert!(ram.write_u8(RAM_HIGH_BASE + 0x1000_0000, 1).is_err());
        let flat = Ram::new(0x1000);
        assert!(flat.contains(0x800, 4));
        assert!(!flat.contains(0xffe, 4));
    }
}
