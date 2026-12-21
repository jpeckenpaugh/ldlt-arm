/*!
 * Device tree blob helpers.
 *
 * The Brix DTBs describe `/memory` with room for two `(base, size)` banks.
 * Rewriting those banks applies the selected RAM tier without rebuilding the
 * DTB: up to 256 MiB at physical zero, then any remainder at `0x2000_0000`
 * above the fixed VExpress MMIO/GIC window. The `/chosen` initrd bounds are
 * patched separately to track the actually loaded initramfs.
 */

/// Big-endian DTB magic (`0xd00d_feed`).
pub const DTB_MAGIC: u32 = 0xd00d_feed;

use crate::error::BootError;

/// Validate the DTB header magic.
///
/// Returns the big-endian magic on success. A blob shorter than four bytes is
/// [`BootError::DtbTooShort`]; a wrong magic is [`BootError::DtbBadMagic`].
pub fn validate_dtb(bytes: &[u8]) -> Result<u32, BootError> {
    if bytes.len() < 4 {
        return Err(BootError::DtbTooShort);
    }
    let magic = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if magic != DTB_MAGIC {
        return Err(BootError::DtbBadMagic { found: magic });
    }
    Ok(magic)
}

use ldlt_arm_devs::RAM_HIGH_BASE;

/// Rewrite the `/memory` node's `reg` property for a Brix guest RAM tier.
///
/// The node carries room for two `(base, size)` pairs. Up to 256 MiB stays in
/// the low bank at physical zero; larger tiers keep that low bank at 256 MiB
/// and put the rest at [`RAM_HIGH_BASE`] above the fixed VExpress MMIO and GIC
/// window. The unused second entry is zero-sized (ignored by Linux).
pub fn patch_dtb_mem(bytes: &mut [u8], mb: u32) -> Result<(), BootError> {
    const MIB: u32 = 1024 * 1024;
    const LOW_MAX_MB: u32 = 256;
    if !(crate::runner::MIN_RAM_MB..=crate::runner::MAX_RAM_MB).contains(&mb) || mb % 4 != 0 {
        return Err(BootError::RamOutOfRange(mb));
    }
    let (value_off, len) = find_fdt_property(bytes, b"reg", |name| {
        name == b"memory" || name.starts_with(b"memory@")
    })
    .ok_or(BootError::DtbMissingMemTier)?;
    if len < 8 || (mb > LOW_MAX_MB && len < 16) {
        return Err(BootError::DtbMissingMemTier);
    }
    let bank0_size = mb.min(LOW_MAX_MB) * MIB;
    let bank1_base = if mb > LOW_MAX_MB { RAM_HIGH_BASE } else { 0 };
    let bank1_size = mb.saturating_sub(LOW_MAX_MB) * MIB;
    let words = [0u32, bank0_size, bank1_base, bank1_size];
    let entries = if len >= 16 { 4 } else { 2 };
    for (i, word) in words[..entries].iter().enumerate() {
        let off = value_off + i * 4;
        let slot = bytes
            .get_mut(off..off + 4)
            .ok_or(BootError::DtbMissingMemTier)?;
        slot.copy_from_slice(&word.to_be_bytes());
    }
    Ok(())
}

/// Locate a property value inside the first flat-device-tree node matching
/// `node_match`, returning `(value_offset, length)`.
fn find_fdt_property<F>(bytes: &[u8], prop_name: &[u8], node_match: F) -> Option<(usize, usize)>
where
    F: Fn(&[u8]) -> bool,
{
    if read_be_u32(bytes, 0)? != DTB_MAGIC {
        return None;
    }
    let totalsize = read_be_u32(bytes, 4)? as usize;
    let off_struct = read_be_u32(bytes, 8)? as usize;
    let off_strings = read_be_u32(bytes, 12)? as usize;
    let size_strings = read_be_u32(bytes, 32)? as usize;
    let size_struct = read_be_u32(bytes, 36)? as usize;
    let end_struct = off_struct.checked_add(size_struct)?;
    let end_strings = off_strings.checked_add(size_strings)?;
    if totalsize > bytes.len() || end_struct > totalsize || end_strings > totalsize {
        return None;
    }
    let mut pos = off_struct;
    let mut depth = 0usize;
    let mut matched_depth = None;
    while pos.checked_add(4)? <= end_struct {
        let token = read_be_u32(bytes, pos)?;
        pos += 4;
        match token {
            1 => {
                let name_start = pos;
                let mut nul = pos;
                while nul < end_struct && bytes[nul] != 0 {
                    nul += 1;
                }
                if nul >= end_struct {
                    return None;
                }
                pos = (nul + 4) & !3;
                depth += 1;
                // FDT root is depth 1, so top-level nodes such as /memory
                // are depth 2.
                if depth == 2 && node_match(&bytes[name_start..nul]) {
                    matched_depth = Some(depth);
                }
            }
            2 => {
                if matched_depth == Some(depth) {
                    matched_depth = None;
                }
                depth = depth.saturating_sub(1);
            }
            3 => {
                let len = read_be_u32(bytes, pos)? as usize;
                let nameoff = read_be_u32(bytes, pos + 4)? as usize;
                pos += 8;
                let value_end = pos.checked_add(len)?;
                if value_end > end_struct {
                    return None;
                }
                let name_start = off_strings.checked_add(nameoff)?;
                if name_start < end_strings {
                    let mut name_end = name_start;
                    while name_end < end_strings && bytes[name_end] != 0 {
                        name_end += 1;
                    }
                    if name_end < end_strings
                        && matched_depth == Some(depth)
                        && &bytes[name_start..name_end] == prop_name
                    {
                        return Some((pos, len));
                    }
                }
                pos = (value_end + 3) & !3;
            }
            4 => {}
            9 => break,
            _ => return None,
        }
    }
    None
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let b = bytes.get(offset..end)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Rewrite `/chosen`'s `linux,initrd-start` and `linux,initrd-end` in a
/// flattened device tree to `start` and `end`.
///
/// The committed DTBs bake the original initramfs size, which truncates a
/// larger repacked initramfs. Returns true when at least one matching
/// property was written; malformed trees are left untouched.
pub fn patch_dtb_initrd(dtb: &mut [u8], start: u32, end: u32) -> bool {
    fn inner(dtb: &mut [u8], start: u32, end: u32) -> Option<bool> {
        if read_be_u32(dtb, 0)? != DTB_MAGIC {
            return Some(false);
        }
        let totalsize = read_be_u32(dtb, 4)? as usize;
        let off_struct = read_be_u32(dtb, 8)? as usize;
        let off_strings = read_be_u32(dtb, 12)? as usize;
        let size_strings = read_be_u32(dtb, 32)? as usize;
        let size_struct = read_be_u32(dtb, 36)? as usize;
        let end_struct = off_struct.checked_add(size_struct)?;
        let end_strings = off_strings.checked_add(size_strings)?;
        if totalsize > dtb.len() || end_struct > totalsize || end_strings > totalsize {
            return Some(false);
        }

        let mut pos = off_struct;
        let mut changed = false;
        while pos.checked_add(4)? <= end_struct {
            let token = read_be_u32(dtb, pos)?;
            pos += 4;
            match token {
                1 => {
                    // FDT_BEGIN_NODE: NUL-terminated name padded to 4 bytes.
                    let mut nul = pos;
                    while nul < end_struct && dtb[nul] != 0 {
                        nul += 1;
                    }
                    if nul >= end_struct {
                        return Some(changed);
                    }
                    pos = (nul + 4) & !3;
                }
                2 | 4 => {}
                3 => {
                    // FDT_PROP: length, name offset into strings block, value.
                    let len = read_be_u32(dtb, pos)? as usize;
                    let nameoff = read_be_u32(dtb, pos + 4)? as usize;
                    pos += 8;
                    let value_end = pos.checked_add(len)?;
                    if value_end > end_struct {
                        return Some(changed);
                    }
                    let name_start = off_strings.checked_add(nameoff)?;
                    if name_start >= end_strings {
                        return Some(changed);
                    }
                    let mut name_end = name_start;
                    while name_end < end_strings && dtb[name_end] != 0 {
                        name_end += 1;
                    }
                    if name_end >= end_strings {
                        return Some(changed);
                    }
                    let is_start = &dtb[name_start..name_end] == b"linux,initrd-start";
                    let is_end = &dtb[name_start..name_end] == b"linux,initrd-end";
                    if (is_start || is_end) && len == 4 {
                        let bytes = if is_start { start } else { end }.to_be_bytes();
                        if let Some(slot) = dtb.get_mut(pos..pos + 4) {
                            slot.copy_from_slice(&bytes);
                            changed = true;
                        }
                    }
                    pos = (value_end + 3) & !3;
                }
                9 => break,
                _ => return Some(changed),
            }
        }
        Some(changed)
    }
    inner(dtb, start, end).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn dtb_with_memory(reg_len: usize) -> Vec<u8> {
        let mut blob = vec![0u8; 40];
        let off_struct = blob.len() as u32;
        // Root node with an empty name (4-byte header + 4-byte padded name).
        blob.extend_from_slice(&1u32.to_be_bytes());
        blob.extend_from_slice(b"\0\0\0\0");
        // FDT_BEGIN_NODE "memory@0" (padded to 12 bytes).
        blob.extend_from_slice(&1u32.to_be_bytes());
        blob.extend_from_slice(b"memory@0\0\0\0\0");
        // FDT_PROP "reg": len, nameoff=0, value.
        blob.extend_from_slice(&3u32.to_be_bytes());
        blob.extend_from_slice(&(reg_len as u32).to_be_bytes());
        blob.extend_from_slice(&0u32.to_be_bytes());
        let value_off = blob.len();
        blob.extend(core::iter::repeat(0u8).take(reg_len));
        while blob.len() % 4 != 0 {
            blob.push(0);
        }
        blob.extend_from_slice(&2u32.to_be_bytes()); // END_NODE (memory)
        blob.extend_from_slice(&2u32.to_be_bytes()); // END_NODE (root)
        blob.extend_from_slice(&9u32.to_be_bytes()); // END
        let size_struct = blob.len() as u32 - off_struct;
        let off_strings = blob.len() as u32;
        blob.extend_from_slice(b"reg\0");
        let size_strings = 4u32;
        let total = blob.len() as u32;
        blob[0..4].copy_from_slice(&DTB_MAGIC.to_be_bytes());
        blob[4..8].copy_from_slice(&total.to_be_bytes());
        blob[8..12].copy_from_slice(&off_struct.to_be_bytes());
        blob[12..16].copy_from_slice(&off_strings.to_be_bytes());
        blob[16..20].copy_from_slice(&40u32.to_be_bytes()); // mem rsvmap
        blob[20..24].copy_from_slice(&17u32.to_be_bytes()); // version
        blob[24..28].copy_from_slice(&16u32.to_be_bytes()); // last comp
        blob[32..36].copy_from_slice(&size_strings.to_be_bytes());
        blob[36..40].copy_from_slice(&size_struct.to_be_bytes());
        // sanity marker unused by the patcher: value offset is exposed via
        // `memory_value_offset` below.
        let _ = value_off;
        blob
    }

    fn u32_at(bytes: &[u8], off: usize) -> u32 {
        u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    }

    fn memory_words(bytes: &[u8], count: usize) -> Vec<u32> {
        // Find the reg value in the test node: header 40 + root node 8 +
        // memory node 16 + prop header 12 = offset 76.
        (0..count).map(|i| u32_at(bytes, 76 + i * 4)).collect()
    }

    #[test]
    fn accepts_big_endian_magic() {
        let bytes = DTB_MAGIC.to_be_bytes();
        assert_eq!(validate_dtb(&bytes), Ok(DTB_MAGIC));
    }

    #[test]
    fn rejects_short_and_wrong_magic() {
        assert_eq!(
            validate_dtb(&[0xd0, 0x0d, 0xfe]),
            Err(BootError::DtbTooShort)
        );
        let wrong = 0xd00d_feee_u32.to_be_bytes();
        assert_eq!(
            validate_dtb(&wrong),
            Err(BootError::DtbBadMagic { found: 0xd00d_feee })
        );
    }

    #[test]
    fn patches_small_tiers_in_low_bank_only() {
        let mut bytes = dtb_with_memory(16);
        patch_dtb_mem(&mut bytes, 128).unwrap();
        assert_eq!(memory_words(&bytes, 4), [0, 128 * 1024 * 1024, 0, 0]);
    }

    #[test]
    fn patches_256_mib_at_low_bank() {
        let mut bytes = dtb_with_memory(16);
        patch_dtb_mem(&mut bytes, 256).unwrap();
        assert_eq!(memory_words(&bytes, 4), [0, 256 * 1024 * 1024, 0, 0]);
    }

    #[test]
    fn patches_512_mib_with_high_bank_above_devices() {
        let mut bytes = dtb_with_memory(16);
        patch_dtb_mem(&mut bytes, 512).unwrap();
        assert_eq!(
            memory_words(&bytes, 4),
            [0, 256 * 1024 * 1024, RAM_HIGH_BASE, 256 * 1024 * 1024]
        );
    }

    #[test]
    fn legacy_eight_byte_reg_only_supports_low_tiers() {
        let mut bytes = dtb_with_memory(8);
        patch_dtb_mem(&mut bytes, 64).unwrap();
        assert_eq!(memory_words(&bytes, 2), [0, 64 * 1024 * 1024]);
        let mut bytes = dtb_with_memory(8);
        assert_eq!(
            patch_dtb_mem(&mut bytes, 512),
            Err(BootError::DtbMissingMemTier)
        );
    }

    #[test]
    fn missing_memory_node_is_an_error() {
        let mut bytes = vec![0u8; 64];
        bytes[0..4].copy_from_slice(&DTB_MAGIC.to_be_bytes());
        assert_eq!(
            patch_dtb_mem(&mut bytes, 64),
            Err(BootError::DtbMissingMemTier)
        );
    }

    #[test]
    fn rejects_out_of_range_tiers() {
        let mut bytes = dtb_with_memory(16);
        assert_eq!(
            patch_dtb_mem(&mut bytes, 0),
            Err(BootError::RamOutOfRange(0))
        );
        assert_eq!(
            patch_dtb_mem(&mut bytes, 130),
            Err(BootError::RamOutOfRange(130))
        );
        assert_eq!(
            patch_dtb_mem(&mut bytes, 1024),
            Err(BootError::RamOutOfRange(1024))
        );
    }
}
