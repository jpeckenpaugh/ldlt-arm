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

/// Byte-addressable little-endian RAM.
pub struct Ram {
    data: Vec<u8>,
}

impl Ram {
    /// Allocate `size` zero-filled bytes.
    pub fn new(size: usize) -> Self {
        Self {
            data: vec![0u8; size],
        }
    }

    /// Number of bytes in the array.
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// True when the array has zero length.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Borrow the raw bytes (test/loader convenience).
    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    /// Mutably borrow the raw bytes (test/loader convenience).
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Copy `bytes` to `addr` as a loader operation.  Not a bus access, so it
    /// never has device side effects.  Returns [`Trap::DataAbort`] if any byte
    /// falls outside RAM.
    pub fn load(&mut self, addr: u32, bytes: &[u8]) -> Result<(), Trap> {
        let start = addr as usize;
        let end = start.checked_add(bytes.len()).ok_or(Trap::DataAbort)?;
        if end > self.data.len() {
            return Err(Trap::DataAbort);
        }
        self.data[start..end].copy_from_slice(bytes);
        Ok(())
    }

    fn check(&self, addr: u32, width: usize) -> Result<usize, Trap> {
        let start = addr as usize;
        let end = start.checked_add(width).ok_or(Trap::DataAbort)?;
        if end > self.data.len() {
            return Err(Trap::DataAbort);
        }
        Ok(start)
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
}
