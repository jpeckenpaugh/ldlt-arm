/*!
 * Kernel boot profiles.
 *
 * The table mirrors the browser machine's kernel selector (`web/linux/linux.js`):
 * Linux 2.6 has no device tree and is booted with ATAGS, while 3.19 and newer
 * receive a VExpress DTB. The initramfs base is part of the profile because
 * newer kernels have a larger decompressed Image and need the ramdisk moved to
 * 16 MiB.
 */

/// A supported Linux kernel release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kernel {
    /// Linux 2.6.39.4 — pre-device-tree, ATAGS boot.
    Linux2_6_39_4,
    /// Linux 3.19.8 — the default browser/native target.
    Linux3_19_8,
    /// Linux 4.19.325.
    Linux4_19_325,
    /// Linux 5.15.227.
    Linux5_15_227,
    /// Linux 6.19.14.
    Linux6_19_14,
}

impl Kernel {
    /// Stable human-readable release label, e.g. `"3.19.8"`.
    pub const fn label(self) -> &'static str {
        match self {
            Kernel::Linux2_6_39_4 => "2.6.39.4",
            Kernel::Linux3_19_8 => "3.19.8",
            Kernel::Linux4_19_325 => "4.19.325",
            Kernel::Linux5_15_227 => "5.15.227",
            Kernel::Linux6_19_14 => "6.19.14",
        }
    }

    /// Index into [`PROFILES`].
    pub const fn index(self) -> usize {
        match self {
            Kernel::Linux2_6_39_4 => 0,
            Kernel::Linux3_19_8 => 1,
            Kernel::Linux4_19_325 => 2,
            Kernel::Linux5_15_227 => 3,
            Kernel::Linux6_19_14 => 4,
        }
    }

    /// The matching entry in [`PROFILES`].
    pub const fn profile(self) -> BootProfile {
        PROFILES[self.index()]
    }
}

/// How the kernel receives boot parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BootProtocol {
    /// Pre-device-tree ATAGS at [`crate::ATAGS_BASE`], passed in `r2`.
    Atags,
    /// A device tree blob at [`crate::DTB_BASE`], passed in `r2`.
    Dtb,
}

/// Static details for one kernel boot configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootProfile {
    /// Kernel release.
    pub kernel: Kernel,
    /// ATAGS or DTB boot.
    pub protocol: BootProtocol,
    /// Conventional kernel Image file name used by the demo harness.
    pub image_name: &'static str,
    /// Conventional DTB file name, or `None` for an ATAGS boot.
    pub dtb_name: Option<&'static str>,
    /// Conventional initramfs file name used by the demo harness.
    pub initramfs_name: &'static str,
    /// Default guest physical address for the initramfs.
    pub initramfs_base: u32,
    /// Guest-visible RAM sizes this kernel is exercised with.
    pub ram_tiers: &'static [u32],
    /// RAM size the browser selects when no stored preference applies.
    pub default_ram_mb: u32,
}

impl BootProfile {
    /// Whether `mb` is one of this profile's supported RAM tiers.
    pub fn supports_ram(&self, mb: u32) -> bool {
        self.ram_tiers.contains(&mb)
    }

    /// The DTB file name, if this is a device-tree boot.
    pub const fn dtb_name(&self) -> Option<&'static str> {
        self.dtb_name
    }
}

/// Linux 2.6.39.4: ATAGS, 16 MiB initramfs base, 32..512 MiB.
pub const LINUX_2_6_39_4: BootProfile = BootProfile {
    kernel: Kernel::Linux2_6_39_4,
    protocol: BootProtocol::Atags,
    image_name: "Image-2.6.39.4",
    dtb_name: None,
    initramfs_name: "initramfs-2.6.39.4.cpio.gz",
    initramfs_base: 0x0100_0000,
    ram_tiers: &[32, 64, 128, 256, 512],
    default_ram_mb: 128,
};

/// Linux 3.19.8: DTB, 8 MiB initramfs base, 64..512 MiB (64 default).
pub const LINUX_3_19_8: BootProfile = BootProfile {
    kernel: Kernel::Linux3_19_8,
    protocol: BootProtocol::Dtb,
    image_name: "Image-3.19.8",
    dtb_name: Some("vexpress-brix-3.19.dtb"),
    initramfs_name: "initramfs-3.19.8.cpio.gz",
    initramfs_base: 0x0080_0000,
    ram_tiers: &[64, 128, 256, 512],
    default_ram_mb: 64,
};

/// Linux 4.19.325: DTB, 16 MiB initramfs base, 64..512 MiB (64 default).
pub const LINUX_4_19_325: BootProfile = BootProfile {
    kernel: Kernel::Linux4_19_325,
    protocol: BootProtocol::Dtb,
    image_name: "Image-4.19.325",
    dtb_name: Some("vexpress-brix-4.19.dtb"),
    initramfs_name: "initramfs-4.19.325.cpio.gz",
    initramfs_base: 0x0100_0000,
    ram_tiers: &[64, 128, 256, 512],
    default_ram_mb: 64,
};

/// Linux 5.15.227: DTB, 16 MiB initramfs base, 64..512 MiB (128 default).
pub const LINUX_5_15_227: BootProfile = BootProfile {
    kernel: Kernel::Linux5_15_227,
    protocol: BootProtocol::Dtb,
    image_name: "Image-5.15.227",
    dtb_name: Some("vexpress-brix-5.15.dtb"),
    initramfs_name: "initramfs-5.15.227.cpio.gz",
    initramfs_base: 0x0100_0000,
    ram_tiers: &[64, 128, 256, 512],
    default_ram_mb: 128,
};

/// Linux 6.19.14: DTB, 16 MiB initramfs base, 64..512 MiB (128 default).
pub const LINUX_6_19_14: BootProfile = BootProfile {
    kernel: Kernel::Linux6_19_14,
    protocol: BootProtocol::Dtb,
    image_name: "Image-6.19.14",
    dtb_name: Some("vexpress-brix-6.19.dtb"),
    initramfs_name: "initramfs-6.19.14.cpio.gz",
    initramfs_base: 0x0100_0000,
    ram_tiers: &[64, 128, 256, 512],
    default_ram_mb: 128,
};

/// All supported profiles, in [`Kernel::index`] order.
pub const PROFILES: [BootProfile; 5] = [
    LINUX_2_6_39_4,
    LINUX_3_19_8,
    LINUX_4_19_325,
    LINUX_5_15_227,
    LINUX_6_19_14,
];

/// Look up a profile by kernel.
pub const fn profile(kernel: Kernel) -> BootProfile {
    kernel.profile()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_matches_kernel_order() {
        for (index, profile) in PROFILES.iter().enumerate() {
            assert_eq!(profile.kernel.index(), index);
            assert_eq!(profile.kernel.profile(), *profile);
        }
    }

    #[test]
    fn two_six_uses_atags_and_all_tiers() {
        let p = LINUX_2_6_39_4;
        assert_eq!(p.kernel, Kernel::Linux2_6_39_4);
        assert_eq!(p.protocol, BootProtocol::Atags);
        assert_eq!(p.dtb_name, None);
        assert_eq!(p.initramfs_base, 0x0100_0000);
        assert_eq!(p.ram_tiers, &[32, 64, 128, 256, 512]);
        assert_eq!(p.default_ram_mb, 128);
        assert!(p.supports_ram(32));
        assert!(p.supports_ram(512));
        assert!(!p.supports_ram(1024));
        assert!(!p.supports_ram(96));
    }

    #[test]
    fn device_tree_profiles_have_dtbs() {
        for p in &PROFILES[1..] {
            assert_eq!(p.protocol, BootProtocol::Dtb);
            assert!(p.dtb_name.is_some());
        }
    }

    #[test]
    fn initramfs_bases_match_the_browser_table() {
        assert_eq!(LINUX_2_6_39_4.initramfs_base, 0x0100_0000);
        assert_eq!(LINUX_3_19_8.initramfs_base, 0x0080_0000);
        assert_eq!(LINUX_4_19_325.initramfs_base, 0x0100_0000);
        assert_eq!(LINUX_5_15_227.initramfs_base, 0x0100_0000);
        assert_eq!(LINUX_6_19_14.initramfs_base, 0x0100_0000);
    }

    #[test]
    fn ram_defaults_match_the_browser_table() {
        assert_eq!(LINUX_2_6_39_4.default_ram_mb, 128);
        assert_eq!(LINUX_3_19_8.default_ram_mb, 64);
        assert_eq!(LINUX_4_19_325.default_ram_mb, 64);
        assert_eq!(LINUX_5_15_227.default_ram_mb, 128);
        assert_eq!(LINUX_6_19_14.default_ram_mb, 128);
    }

    #[test]
    fn labels_match_the_table() {
        let labels: [&str; 5] = ["2.6.39.4", "3.19.8", "4.19.325", "5.15.227", "6.19.14"];
        for (profile, label) in PROFILES.iter().zip(labels) {
            assert_eq!(profile.kernel.label(), label);
        }
    }
}
