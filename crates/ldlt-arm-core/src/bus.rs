/*!
 * The memory / MMIO boundary.
 *
 * The CPU only knows this trait.  A native harness can back it with a flat
 * array, a booting system can map device registers onto it, and a wasm build
 * can forward it to a JS memory object.  All accesses are fallible so a bad
 * address becomes a [`Trap`] instead of a panic.
 */

use crate::trap::Trap;

/// A byte-addressable memory or device bus.
///
/// Only byte accesses are required; the default word methods compose them
/// little-endian (the guest's configured endianness for the B16 subset).  A
/// device that has native word registers can override the word methods.
pub trait Bus {
    fn read_u8(&mut self, addr: u32) -> Result<u8, Trap>;
    fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap>;

    fn read_u32(&mut self, addr: u32) -> Result<u32, Trap> {
        let mut value = 0u32;
        for i in 0..4 {
            value |= u32::from(self.read_u8(addr.wrapping_add(i))?) << (8 * i);
        }
        Ok(value)
    }

    fn write_u32(&mut self, addr: u32, value: u32) -> Result<(), Trap> {
        for i in 0..4 {
            self.write_u8(addr.wrapping_add(i), (value >> (8 * i)) as u8)?;
        }
        Ok(())
    }

    /// Halfword read.  Composed from bytes by default; MMIO buses that have
    /// native 16-bit registers should override this so a single guest access
    /// is a single device access (important for queued registers like UART DR).
    fn read_u16(&mut self, addr: u32) -> Result<u16, Trap> {
        let lo = self.read_u8(addr)?;
        let hi = self.read_u8(addr.wrapping_add(1))?;
        Ok(u16::from(lo) | (u16::from(hi) << 8))
    }

    /// Halfword write.  See [`Bus::read_u16`] for why devices override it.
    fn write_u16(&mut self, addr: u32, value: u16) -> Result<(), Trap> {
        self.write_u8(addr, value as u8)?;
        self.write_u8(addr.wrapping_add(1), (value >> 8) as u8)
    }
}

/// A flat little-endian byte array implementing [`Bus`].
///
/// `N` is the size in bytes.  Accesses outside `0..N` return
/// [`Trap::DataAbort`]; [`crate::Cpu::step`] converts a failed fetch into
/// [`Trap::PrefetchAbort`].
pub struct Memory<const N: usize> {
    data: [u8; N],
}

impl<const N: usize> Memory<N> {
    pub const fn new() -> Self {
        Self { data: [0; N] }
    }

    /// Copy `words` into memory at `base`, little-endian, silently truncating
    /// anything that does not fit.  This is a test/loader convenience, not a
    /// bus access, so it never records as a guest write.
    pub fn load_words(&mut self, base: u32, words: &[u32]) {
        for (i, word) in words.iter().enumerate() {
            let addr = base.wrapping_add((i as u32).wrapping_mul(4));
            for b in 0..4 {
                if let Some(slot) = self.data.get_mut((addr as usize).wrapping_add(b)) {
                    *slot = (word >> (8 * b)) as u8;
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        N
    }

    pub fn is_empty(&self) -> bool {
        N == 0
    }
}

impl<const N: usize> Default for Memory<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Bus for Memory<N> {
    fn read_u8(&mut self, addr: u32) -> Result<u8, Trap> {
        self.data.get(addr as usize).copied().ok_or(Trap::DataAbort)
    }

    fn write_u8(&mut self, addr: u32, value: u8) -> Result<(), Trap> {
        let slot = self.data.get_mut(addr as usize).ok_or(Trap::DataAbort)?;
        *slot = value;
        Ok(())
    }
}
