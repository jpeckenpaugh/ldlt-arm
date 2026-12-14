/*!
 * ARM ATAGS builder.
 *
 * Pre-device-tree kernels receive a linked list of tag structures at
 * [`crate::ATAGS_BASE`]. The on-wire header order is **size, then tag**
 * (`struct tag_header`), followed by payload words.
 *
 * The 2.6 numbering is important: `ATAG_INITRD` is `0x5441_0005` (deprecated)
 * while `ATAG_INITRD2` is `0x5442_0005`. This builder emits `ATAG_INITRD2`,
 * whose handler does not apply `__virt_to_phys` a second time.
 */

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

/// Terminates the ATAG list.
pub const ATAG_NONE: u32 = 0x0000_0000;
/// `ATAG_CORE`: flags, page size, root device.
pub const ATAG_CORE: u32 = 0x5441_0001;
/// `ATAG_MEM`: memory size and physical start.
pub const ATAG_MEM: u32 = 0x5441_0002;
/// Deprecated one-shot ramdisk tag (`0x5441_0005`).
pub const ATAG_INITRD: u32 = 0x5441_0005;
/// `ATAG_INITRD2`: compressed ramdisk start and size (`0x5442_0005`).
pub const ATAG_INITRD2: u32 = 0x5442_0005;
/// `ATAG_CMDLINE`: NUL-terminated kernel command line.
pub const ATAG_CMDLINE: u32 = 0x5441_0009;

/// Build the default Linux command line for an ATAGS boot.
///
/// The MiB value is zero-padded to three digits to mirror the fixed-width
/// `mem=NNNM` string the browser machine writes (32 MiB becomes `032`).
pub fn command_line(ram_mb: u32) -> String {
    let mut out = String::with_capacity(48);
    // `write!` to a String cannot fail.
    let _ = write!(
        out,
        "console=ttyAMA0 mem={:03}M rdinit=/init",
        ram_mb.min(999)
    );
    out
}

fn push_word(blob: &mut Vec<u8>, word: u32) {
    blob.extend_from_slice(&word.to_le_bytes());
}

/// Append an ATAG header (`size`, then `tag`).
fn push_header(blob: &mut Vec<u8>, size: u32, tag: u32) {
    push_word(blob, size);
    push_word(blob, tag);
}

/// Build a minimal ATAG list: CORE, MEM (physical 0), INITRD2 (when present),
/// CMDLINE, and NONE.
pub fn build_atags(ram_size: u32, initrd_base: u32, initrd_len: u32, cmdline: &[u8]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(256);

    // ATAG_CORE: flags, pagesize, rootdev (all zero = defaults).
    push_header(&mut blob, 5, ATAG_CORE);
    push_word(&mut blob, 0);
    push_word(&mut blob, 0);
    push_word(&mut blob, 0);

    // ATAG_MEM: the emulator maps RAM at physical 0.
    push_header(&mut blob, 4, ATAG_MEM);
    push_word(&mut blob, ram_size);
    push_word(&mut blob, 0);

    // ATAG_INITRD2: compressed ramdisk start/size.
    if initrd_len != 0 {
        push_header(&mut blob, 4, ATAG_INITRD2);
        push_word(&mut blob, initrd_base);
        push_word(&mut blob, initrd_len);
    }

    // ATAG_CMDLINE: header + NUL-terminated data, padded to a word.
    let data_words = (cmdline.len() + 4) / 4;
    push_header(&mut blob, 2 + data_words as u32, ATAG_CMDLINE);
    blob.extend_from_slice(cmdline);
    blob.push(0);
    while blob.len() % 4 != 0 {
        blob.push(0);
    }

    // ATAG_NONE terminates the list.
    push_header(&mut blob, 0, ATAG_NONE);

    blob
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(blob: &[u8]) -> Vec<u32> {
        blob.chunks_exact(4)
            .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .collect()
    }

    #[test]
    fn command_line_is_fixed_width() {
        assert_eq!(command_line(128), "console=ttyAMA0 mem=128M rdinit=/init");
        assert_eq!(command_line(32), "console=ttyAMA0 mem=032M rdinit=/init");
        assert_eq!(command_line(64), "console=ttyAMA0 mem=064M rdinit=/init");
    }

    #[test]
    fn core_header_uses_size_then_tag() {
        let blob = build_atags(32 * 1024 * 1024, 0, 0, b"console=ttyAMA0");
        let words = words(&blob);
        // size=5, tag=ATAG_CORE, flags/page/rootdev = 0.
        assert_eq!(words[..5], [5, ATAG_CORE, 0, 0, 0]);
        // size=4, tag=ATAG_MEM, size bytes, start=0.
        assert_eq!(words[5..9], [4, ATAG_MEM, 32 * 1024 * 1024, 0]);
    }

    #[test]
    fn initrd2_is_only_emitted_when_present() {
        let without = build_atags(64 * 1024 * 1024, 0x0100_0000, 0, b"x");
        assert!(!without
            .chunks_exact(4)
            .any(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]) == ATAG_INITRD2));

        let with = build_atags(64 * 1024 * 1024, 0x0100_0000, 1234, b"x");
        let words = words(&with);
        let at = words
            .iter()
            .position(|word| *word == ATAG_INITRD2)
            .expect("INITRD2 tag");
        assert_eq!(words[at - 1], 4);
        assert_eq!(words[at + 1], 0x0100_0000);
        assert_eq!(words[at + 2], 1234);
    }

    #[test]
    fn command_line_payload_is_nul_terminated_and_padded() {
        let blob = build_atags(64 * 1024 * 1024, 0, 0, b"abcde");
        let words = words(&blob);
        let at = words
            .iter()
            .position(|word| *word == ATAG_CMDLINE)
            .expect("CMDLINE tag");
        // Two words of payload: "abcd", "e\0\0\0".
        assert_eq!(words[at - 1], 4);
        assert_eq!(words[at + 1], u32::from_le_bytes(*b"abcd"));
        assert_eq!(words[at + 2], u32::from_le_bytes(*b"e\0\0\0"));
    }

    #[test]
    fn list_terminates_with_none() {
        let blob = build_atags(64 * 1024 * 1024, 0, 0, b"x");
        assert_eq!(blob.len() % 4, 0);
        let words = words(&blob);
        assert_eq!(words[words.len() - 2..], [0, ATAG_NONE]);
    }

    #[test]
    fn tag_numbers_match_linux_2_6() {
        assert_eq!(ATAG_CORE, 0x5441_0001);
        assert_eq!(ATAG_MEM, 0x5441_0002);
        assert_eq!(ATAG_INITRD, 0x5441_0005);
        assert_eq!(ATAG_INITRD2, 0x5442_0005);
        assert_eq!(ATAG_CMDLINE, 0x5441_0009);
        assert_ne!(ATAG_INITRD, ATAG_INITRD2);
    }
}
