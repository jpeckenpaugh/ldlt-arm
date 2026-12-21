/*!
 * Small error type shared by the Linux boot layer.
 */

use core::fmt;

use ldlt_arm_core::Trap;

/// A validation, load, or boot failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootError {
    /// A blob was empty.
    EmptyBlob,
    /// The DTB is shorter than its four-byte magic.
    DtbTooShort,
    /// The DTB magic was not `0xd00d_feed`.
    DtbBadMagic { found: u32 },
    /// The DTB had no compatible `/memory` reg property to patch.
    DtbMissingMemTier,
    /// The requested guest RAM size is outside the supported 32..=512 MiB
    /// range or is not a multiple of 4 MiB.
    RamOutOfRange(u32),
    /// The requested RAM tier does not fit in the machine's backing RAM.
    RamExceedsMachine { requested_mb: u32, machine_mb: u32 },
    /// The initramfs load address overlaps the Image or is not word-aligned.
    InitramfsBaseOutOfRange(u32),
    /// The guest-time scale is outside 100..=1000 ns per instruction.
    TimeScaleOutOfRange(u32),
    /// The machine rejected the blob (it did not fit guest RAM).
    Load(Trap),
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootError::EmptyBlob => write!(f, "blob is empty"),
            BootError::DtbTooShort => write!(f, "device tree is shorter than four bytes"),
            BootError::DtbBadMagic { found } => write!(
                f,
                "device tree magic is {:#010x} (expected {:#010x})",
                found,
                crate::dtb::DTB_MAGIC
            ),
            BootError::DtbMissingMemTier => {
                write!(f, "device tree has no patchable /memory reg property")
            }
            BootError::RamOutOfRange(mb) => {
                write!(
                    f,
                    "RAM tier {mb} MiB is not a supported 4 MiB multiple in 32..=512"
                )
            }
            BootError::RamExceedsMachine {
                requested_mb,
                machine_mb,
            } => write!(
                f,
                "RAM tier {requested_mb} MiB exceeds the {machine_mb} MiB machine"
            ),
            BootError::InitramfsBaseOutOfRange(addr) => write!(
                f,
                "initramfs base {addr:#010x} must be word-aligned and at least {:#010x}",
                crate::runner::IMAGE_BASE + 0x0010_0000
            ),
            BootError::TimeScaleOutOfRange(ns) => {
                write!(f, "guest time scale {ns} ns is outside 100..=1000")
            }
            BootError::Load(trap) => write!(f, "guest RAM load failed ({})", trap.name()),
        }
    }
}

impl From<Trap> for BootError {
    fn from(trap: Trap) -> Self {
        BootError::Load(trap)
    }
}
