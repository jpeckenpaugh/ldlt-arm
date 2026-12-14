/*!
 * Device tree blob helpers.
 *
 * The VExpress DTBs carry a fixed-width `mem=NNNM` boot argument. Guests use
 * that string rather than the `/memory` node size to decide how much RAM to
 * manage, so the selected RAM tier is applied by rewriting the three digits in
 * place. This is a straight port of the browser host's `patchDtbRam`.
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

/// Rewrite the first `mem=NNNM` boot argument to `mem=<mb>M`.
///
/// `mb` must fit in three decimal digits. The patcher scans for the ASCII bytes
/// `mem=`, requires exactly three digits followed by `M`, and replaces only the
/// digits. Returns [`BootError::DtbMissingMemTier`] when no such argument exists.
pub fn patch_dtb_mem(bytes: &mut [u8], mb: u32) -> Result<(), BootError> {
    if mb > 999 {
        return Err(BootError::RamOutOfRange(mb));
    }
    let digits = [
        b'0' + ((mb / 100) % 10) as u8,
        b'0' + ((mb / 10) % 10) as u8,
        b'0' + (mb % 10) as u8,
    ];
    if bytes.len() < 8 {
        return Err(BootError::DtbMissingMemTier);
    }
    for i in 0..=bytes.len() - 8 {
        if &bytes[i..i + 4] != b"mem=" {
            continue;
        }
        if !bytes[i + 4..i + 7].iter().all(u8::is_ascii_digit) {
            continue;
        }
        if bytes[i + 7] != b'M' {
            continue;
        }
        bytes[i + 4..i + 7].copy_from_slice(&digits);
        return Ok(());
    }
    Err(BootError::DtbMissingMemTier)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn dtb_with_bootargs(bootargs: &[u8]) -> Vec<u8> {
        // Magic + padding, then a plausible bootargs string. The patcher does
        // not parse the FDT structure; it scans for the fixed-width token.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&DTB_MAGIC.to_be_bytes());
        bytes.extend_from_slice(&[0u8; 12]);
        bytes.extend_from_slice(bootargs);
        bytes.push(0);
        bytes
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

    fn bootargs(bytes: &[u8]) -> &str {
        core::str::from_utf8(&bytes[16..])
            .unwrap()
            .trim_end_matches('\0')
    }

    #[test]
    fn patches_first_mem_tier() {
        let mut bytes = dtb_with_bootargs(b"console=ttyAMA0 mem=064M rdinit=/init");
        patch_dtb_mem(&mut bytes, 128).unwrap();
        let text = bootargs(&bytes);
        assert!(text.contains("mem=128M"));
        assert!(!text.contains("mem=064M"));
    }

    #[test]
    fn pads_small_tiers_to_three_digits() {
        let mut bytes = dtb_with_bootargs(b"mem=128M");
        patch_dtb_mem(&mut bytes, 64).unwrap();
        assert_eq!(bootargs(&bytes), "mem=064M");
    }

    #[test]
    fn skips_near_misses() {
        let mut bytes = dtb_with_bootargs(b"mem=12M mem=12xM mem=064M");
        patch_dtb_mem(&mut bytes, 32).unwrap();
        assert_eq!(bootargs(&bytes), "mem=12M mem=12xM mem=032M");
    }

    #[test]
    fn missing_tier_is_an_error() {
        let mut bytes = dtb_with_bootargs(b"console=ttyAMA0");
        assert_eq!(
            patch_dtb_mem(&mut bytes, 64),
            Err(BootError::DtbMissingMemTier)
        );
    }

    #[test]
    fn rejects_more_than_three_digits() {
        let mut bytes = dtb_with_bootargs(b"mem=064M");
        assert_eq!(
            patch_dtb_mem(&mut bytes, 1000),
            Err(BootError::RamOutOfRange(1000))
        );
    }
}
