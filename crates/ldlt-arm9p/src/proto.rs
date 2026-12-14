//! 9P2000.u wire constants and small protocol structs.

pub const HEADER_SIZE: usize = 4 + 1 + 2; // size + id + tag
pub const IOUNIT: u32 = 4096;
pub const MAX_MSIZE: u32 = 64 * 1024;
pub const VERSION: &[u8] = b"9P2000.u";

// Requests
pub const TVERSION: u8 = 100;
pub const TAUTH: u8 = 102;
pub const TATTACH: u8 = 104;
pub const TFLUSH: u8 = 108;
pub const TWALK: u8 = 110;
pub const TOPEN: u8 = 112;
pub const TCREATE: u8 = 114;
pub const TREAD: u8 = 116;
pub const TWRITE: u8 = 118;
pub const TCLUNK: u8 = 120;
pub const TREMOVE: u8 = 122;
pub const TSTAT: u8 = 124;
pub const TWSTAT: u8 = 126;

// Replies (request id + 1)
pub const RVERSION: u8 = 101;
pub const RAUTH: u8 = 103;
pub const RATTACH: u8 = 105;
pub const RERROR: u8 = 107;
pub const RFLUSH: u8 = 109;
pub const RWALK: u8 = 111;
pub const ROPEN: u8 = 113;
pub const RCREATE: u8 = 115;
pub const RREAD: u8 = 117;
pub const RWRITE: u8 = 119;
pub const RCLUNK: u8 = 121;
pub const RREMOVE: u8 = 123;
pub const RSTAT: u8 = 125;
pub const RWSTAT: u8 = 127;

/// QID type bits.
pub const QT_DIR: u8 = 0x80;
pub const QT_APPEND: u8 = 0x40;
pub const QT_EXCL: u8 = 0x20;
pub const QT_AUTH: u8 = 0x08;
pub const QT_TMP: u8 = 0x04;
pub const QT_SYMLINK: u8 = 0x02;

/// Open mode bits.
pub const O_TRUNC: u8 = 0x10;

/// Twalk / Tcreate directory permission bit.
pub const DMDIR: u32 = 0x8000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Qid {
    pub typ: u8,
    pub version: u32,
    pub path: u32,
}
