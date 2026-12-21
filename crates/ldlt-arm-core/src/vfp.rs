/*!
 * ARMv7 VFPv3 register state, system registers, and data-processing
 * instructions.
 *
 * The CPU owns one [`Vfp`] instance and performs CPACR/FPEXC access checks
 * before calling into this module.  Keeping the VFP register file and
 * arithmetic helpers separate from the A32 decoder lets a future NEON
 * implementation share the D-register bank and the same access gate.
 *
 * Everything here is deterministic, allocation-free, and uses only Rust
 * core arithmetic (`no_std`, `#![forbid(unsafe_code)]`).  Square root is
 * implemented in software because core does not expose `f64::sqrt`.
 */

use crate::trap::Trap;

/// FPEXC.EN: enables execution of VFP data-processing and load/store
/// instructions.
pub const FPEXC_EN: u32 = 1 << 30;
/// FPEXC.EX: exception flag saved/restored by Linux's lazy switch code.
pub const FPEXC_EX: u32 = 1 << 31;
/// FPEXC.DEX: divide-by-zero / exception flag.
pub const FPEXC_DEX: u32 = 1 << 29;

/// FPSCR cumulative exception bits.
pub const FPSCR_IOC: u32 = 1 << 0;
pub const FPSCR_DZC: u32 = 1 << 1;
pub const FPSCR_OFC: u32 = 1 << 2;
pub const FPSCR_UFC: u32 = 1 << 3;
pub const FPSCR_IXC: u32 = 1 << 4;
pub const FPSCR_IDC: u32 = 1 << 7;

/// FPSCR control bits.
pub const FPSCR_RMODE_SHIFT: u32 = 22;
pub const FPSCR_RMODE_MASK: u32 = 3 << FPSCR_RMODE_SHIFT;
pub const FPSCR_FZ: u32 = 1 << 24;
pub const FPSCR_DN: u32 = 1 << 25;
pub const FPSCR_NZCV_MASK: u32 = 0xf000_0000;

/// Read-only VFP identification registers (Cortex-A9-like VFPv3-D32).
/// A_SIMD = 2 advertises 32 double-precision registers (D0-D31).
pub const FPSID: u32 = 0x4103_30c0;
pub const MVFR0: u32 = 0x1011_0222;
/// No Advanced SIMD / NEON and no VFPv4 fused-MAC advertising.  The kernel
/// uses this to avoid exposing HWCAP_NEON until NEON is actually modeled.
pub const MVFR1: u32 = 0;

/// VFP rounding mode (FPSCR[23:22]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FpRound {
    NearestEven = 0,
    PlusInf = 1,
    MinusInf = 2,
    Zero = 3,
}

/// VFP register file plus FPSCR/FPEXC and exception instruction registers.
#[derive(Debug, Clone)]
pub struct Vfp {
    /// Double-precision registers D0-D31.  S0-S31 alias the low/high halves
    /// of D0-D15.
    pub d: [u64; 32],
    /// Floating-point status and control register.
    pub fpscr: u32,
    /// Floating-point exception control register.
    pub fpexc: u32,
    /// VFP exception instruction registers (saved/restored by Linux).
    pub fpinst: u32,
    pub fpinst2: u32,
}

impl Default for Vfp {
    fn default() -> Self {
        Self::new()
    }
}

impl Vfp {
    pub const fn new() -> Self {
        Self {
            d: [0; 32],
            fpscr: 0,
            fpexc: 0,
            fpinst: 0,
            fpinst2: 0,
        }
    }

    /// True when VFP instruction execution is enabled by FPEXC.EN.
    #[inline]
    pub const fn enabled(&self) -> bool {
        self.fpexc & FPEXC_EN != 0
    }

    #[inline]
    pub fn s(&self, reg: u32) -> u32 {
        let d = self.d[(reg >> 1) as usize];
        if reg & 1 == 0 {
            d as u32
        } else {
            (d >> 32) as u32
        }
    }

    #[inline]
    pub fn set_s(&mut self, reg: u32, value: u32) {
        let d = self.d[(reg >> 1) as usize];
        let new = if reg & 1 == 0 {
            (d & 0xffff_ffff_0000_0000) | u64::from(value)
        } else {
            (d & 0x0000_0000_ffff_ffff) | (u64::from(value) << 32)
        };
        self.d[(reg >> 1) as usize] = new;
    }

    #[inline]
    pub fn d(&self, reg: u32) -> u64 {
        self.d[reg as usize]
    }

    #[inline]
    pub fn set_d(&mut self, reg: u32, value: u64) {
        self.d[reg as usize] = value;
    }

    #[inline]
    fn get_reg(&self, double: bool, reg: u32) -> u64 {
        if double {
            self.d(reg)
        } else {
            u64::from(self.s(reg))
        }
    }

    #[inline]
    fn set_reg(&mut self, double: bool, reg: u32, value: u64) {
        if double {
            self.set_d(reg, value);
        } else {
            self.set_s(reg, value as u32);
        }
    }

    /// Read a VFP system register selected by `MRC p10, 7, Rt, cN, c0, 0`.
    pub fn read_sysreg(&self, crn: u8) -> Option<u32> {
        match crn {
            0 => Some(FPSID),
            1 => Some(self.fpscr),
            6 => Some(MVFR1),
            7 => Some(MVFR0),
            8 => Some(self.fpexc),
            9 => Some(self.fpinst),
            10 => Some(self.fpinst2),
            _ => None,
        }
    }

    /// Write a VFP system register.  Writes to the read-only ID registers
    /// (FPSID, MVFR1, MVFR0) are architecturally ignored; returns `false` for
    /// unallocated registers so the CPU can raise Undefined.
    pub fn write_sysreg(&mut self, crn: u8, value: u32) -> bool {
        match crn {
            0 | 6 | 7 => {}
            1 => self.fpscr = value,
            8 => self.fpexc = value,
            9 => self.fpinst = value,
            10 => self.fpinst2 = value,
            _ => return false,
        }
        true
    }

    #[inline]
    fn rounding(&self) -> FpRound {
        match (self.fpscr >> FPSCR_RMODE_SHIFT) & 3 {
            0 => FpRound::NearestEven,
            1 => FpRound::PlusInf,
            2 => FpRound::MinusInf,
            _ => FpRound::Zero,
        }
    }

    #[inline]
    fn default_nan(&self) -> bool {
        self.fpscr & FPSCR_DN != 0
    }

    #[inline]
    fn flush_to_zero(&self) -> bool {
        self.fpscr & FPSCR_FZ != 0
    }

    #[inline]
    fn raise(&mut self, bits: u32) {
        self.fpscr |= bits;
    }

    // --- register number helpers ---------------------------------------------

    #[inline]
    fn reg_vn(inst: u32, double: bool) -> u32 {
        let field = (inst >> 16) & 0xf;
        let bit = (inst >> 7) & 1;
        if double {
            (bit << 4) | field
        } else {
            (field << 1) | bit
        }
    }

    #[inline]
    fn reg_vd(inst: u32, double: bool) -> u32 {
        let field = (inst >> 12) & 0xf;
        let bit = (inst >> 22) & 1;
        if double {
            (bit << 4) | field
        } else {
            (field << 1) | bit
        }
    }

    #[inline]
    fn reg_vm(inst: u32, double: bool) -> u32 {
        let field = inst & 0xf;
        let bit = (inst >> 5) & 1;
        if double {
            (bit << 4) | field
        } else {
            (field << 1) | bit
        }
    }

    // --- data-processing execution -------------------------------------------

    /// Execute a VFP data-processing instruction word (bits[27:24] == 0xE,
    /// bit4 == 0, CP10/CP11 already access-checked by the CPU).
    pub(crate) fn execute_data(&mut self, inst: u32) -> Result<(), Trap> {
        let double = (inst >> 8) & 1 != 0;
        let bit23 = (inst >> 23) & 1 != 0;
        let opc = (inst >> 20) & 3;
        let bit6 = (inst >> 6) & 1 != 0;

        if !bit23 {
            // Three-register arithmetic: VMLA/VMLS/VNMLS/VNMLA/VMUL/VNMUL/VADD/VSUB.
            let vn = Self::reg_vn(inst, double);
            let vd = Self::reg_vd(inst, double);
            let vm = Self::reg_vm(inst, double);
            self.exec_three_reg(opc, bit6, double, vn, vd, vm);
            return Ok(());
        }

        match opc {
            0 => {
                // VDIV: bit6 is reserved zero in the encoding.
                if bit6 {
                    return Err(Trap::Undefined);
                }
                let vn = Self::reg_vn(inst, double);
                let vd = Self::reg_vd(inst, double);
                let vm = Self::reg_vm(inst, double);
                if double {
                    let a = self.f64_in(vn);
                    let b = self.f64_in(vm);
                    let result = self.div_f64(a, b);
                    self.store_f64(vd, result);
                } else {
                    let a = self.f32_in(vn);
                    let b = self.f32_in(vm);
                    let result = self.div_f32(a, b);
                    self.store_f32(vd, result);
                }
            }
            1 => {
                // VFNMA (bit6 == 0) / VFNMS (bit6 == 1), VFPv4.
                let vn = Self::reg_vn(inst, double);
                let vd = Self::reg_vd(inst, double);
                let vm = Self::reg_vm(inst, double);
                self.exec_fused_family(bit6, true, double, vn, vd, vm);
            }
            2 => {
                // VFMA (bit6 == 0) / VFMS (bit6 == 1), VFPv4.
                let vn = Self::reg_vn(inst, double);
                let vd = Self::reg_vd(inst, double);
                let vm = Self::reg_vm(inst, double);
                self.exec_fused_family(bit6, false, double, vn, vd, vm);
            }
            3 => self.exec_other_dp(inst, double)?,
            _ => return Err(Trap::Undefined),
        }
        Ok(())
    }

    fn exec_three_reg(&mut self, opc: u32, sub: bool, double: bool, vn: u32, vd: u32, vm: u32) {
        if double {
            let n = self.f64_in(vn);
            let m = self.f64_in(vm);
            let d = self.f64_raw(vd);
            let product = self.mul_f64(n, m);
            let result = match (opc, sub) {
                (0, false) => self.add_f64(d, product),
                (0, true) => self.sub_f64(d, product),
                (1, false) => self.sub_f64(product, d),
                (1, true) => {
                    let sum = self.add_f64(d, product);
                    self.neg_f64(sum)
                }
                (2, false) => product,
                (2, true) => self.neg_f64(product),
                (3, false) => self.add_f64(n, m),
                _ => self.sub_f64(n, m),
            };
            self.store_f64(vd, result);
        } else {
            let n = self.f32_in(vn);
            let m = self.f32_in(vm);
            let d = self.f32_raw(vd);
            let product = self.mul_f32(n, m);
            let result = match (opc, sub) {
                (0, false) => self.add_f32(d, product),
                (0, true) => self.sub_f32(d, product),
                (1, false) => self.sub_f32(product, d),
                (1, true) => {
                    let sum = self.add_f32(d, product);
                    self.neg_f32(sum)
                }
                (2, false) => product,
                (2, true) => self.neg_f32(product),
                (3, false) => self.add_f32(n, m),
                _ => self.sub_f32(n, m),
            };
            self.store_f32(vd, result);
        }
    }

    fn exec_fused_family(
        &mut self,
        sub: bool,
        negated: bool,
        double: bool,
        vn: u32,
        vd: u32,
        vm: u32,
    ) {
        if double {
            let n = self.f64_in(vn);
            let m = self.f64_in(vm);
            let d = self.f64_raw(vd);
            let product = n * m;
            let mut result = if sub { d - product } else { d + product };
            if negated {
                result = -result;
            }
            result = self.f64_finish(result);
            self.store_f64(vd, result);
        } else {
            let n = self.f32_in(vn);
            let m = self.f32_in(vm);
            let d = self.f32_raw(vd);
            // A single-precision fused operation is exact in f64 before the
            // final rounding, which gives the architecturally fused result.
            let product = f64::from(n) * f64::from(m);
            let mut wide = if sub {
                f64::from(d) - product
            } else {
                f64::from(d) + product
            };
            if negated {
                wide = -wide;
            }
            let result = self.f32_finish(wide as f32);
            self.store_f32(vd, result);
        }
    }

    fn exec_other_dp(&mut self, inst: u32, double: bool) -> Result<(), Trap> {
        let opc2 = (inst >> 16) & 0xf;
        let bit7 = (inst >> 7) & 1 != 0;
        let bit6 = (inst >> 6) & 1 != 0;

        // VMOV immediate: the low nibble (bits[7:4]) is zero and bits[19:16]
        // hold the high nibble of the modified immediate.
        if inst & 0xf0 == 0 {
            let imm8 = ((opc2 << 4) | (inst & 0xf)) as u8;
            if double {
                let vd = Self::reg_vd(inst, true);
                self.set_d(vd, vfp_expand_imm64(imm8));
            } else {
                let vd = Self::reg_vd(inst, false);
                self.set_s(vd, vfp_expand_imm32(imm8));
            }
            return Ok(());
        }

        match opc2 {
            0 => {
                if !bit6 {
                    return Err(Trap::Undefined);
                }
                let vd = Self::reg_vd(inst, double);
                let vm = Self::reg_vm(inst, double);
                if bit7 {
                    // VABS
                    let value = self.get_reg(double, vm);
                    let mask = if double { 1u64 << 63 } else { 1u64 << 31 };
                    self.set_reg(double, vd, value & !mask);
                } else {
                    // VMOV register
                    let value = self.get_reg(double, vm);
                    self.set_reg(double, vd, value);
                }
            }
            1 => {
                if !bit6 {
                    return Err(Trap::Undefined);
                }
                let vd = Self::reg_vd(inst, double);
                let vm = Self::reg_vm(inst, double);
                if bit7 {
                    // VSQRT
                    if double {
                        let value = self.f64_in(vm);
                        let result = self.sqrt_f64(value);
                        self.store_f64(vd, result);
                    } else {
                        let value = self.f32_in(vm);
                        let result = self.sqrt_f32(value);
                        self.store_f32(vd, result);
                    }
                } else {
                    // VNEG
                    let value = self.get_reg(double, vm);
                    let mask = if double { 1u64 << 63 } else { 1u64 << 31 };
                    self.set_reg(double, vd, value ^ mask);
                }
            }
            2 => {
                // VCVTB/TT from half: VCVT.F32.F16 / VCVT.F64.F16.
                if !bit6 {
                    return Err(Trap::Undefined);
                }
                let dest = Self::reg_vd(inst, double);
                let src = Self::reg_vm(inst, false);
                let word = self.s(src);
                let half = if bit7 {
                    (word >> 16) as u16
                } else {
                    word as u16
                };
                let wide = f64::from_bits(f16_to_f64_bits(half));
                if double {
                    let value = self.f64_finish(wide);
                    self.store_f64(dest, value);
                } else {
                    let value = self.f32_finish(wide as f32);
                    self.store_f32(dest, value);
                }
            }
            3 => {
                // VCVTB/TT to half: VCVT.F16.F32 / VCVT.F16.F64.
                if !bit6 {
                    return Err(Trap::Undefined);
                }
                let dest = Self::reg_vd(inst, false);
                let (wide, round) = if double {
                    let src = Self::reg_vm(inst, true);
                    (self.f64_in(src), self.rounding())
                } else {
                    let src = Self::reg_vm(inst, false);
                    (f64::from(self.f32_in(src)), self.rounding())
                };
                let half = f64_to_f16_bits(wide, self.default_nan(), round);
                let old = self.s(dest);
                let new = if bit7 {
                    (old & 0x0000_ffff) | (u32::from(half) << 16)
                } else {
                    (old & 0xffff_0000) | u32::from(half)
                };
                self.set_s(dest, new);
            }
            4 | 5 => {
                // VCMP / VCMPE, register or #0.0.
                if !bit6 {
                    return Err(Trap::Undefined);
                }
                let zero_cmp = opc2 & 1 != 0;
                let signal = bit7;
                let first = Self::reg_vd(inst, double);
                if zero_cmp {
                    if double {
                        let a = self.f64_in(first);
                        self.compare_f64(a, 0.0, signal);
                    } else {
                        let a = self.f32_in(first);
                        self.compare_f32(a, 0.0, signal);
                    }
                } else {
                    let second = Self::reg_vm(inst, double);
                    if double {
                        let a = self.f64_in(first);
                        let b = self.f64_in(second);
                        self.compare_f64(a, b, signal);
                    } else {
                        let a = self.f32_in(first);
                        let b = self.f32_in(second);
                        self.compare_f32(a, b, signal);
                    }
                }
            }
            7 if bit7 && bit6 => {
                // VCVT single <-> double.  Bit8 selects the source precision;
                // the destination uses the opposite register bank.
                if double {
                    let dest = Self::reg_vd(inst, false);
                    let src = Self::reg_vm(inst, true);
                    let value = self.f64_in(src);
                    self.store_f32(dest, value as f32);
                } else {
                    let dest = Self::reg_vd(inst, true);
                    let src = Self::reg_vm(inst, false);
                    let value = self.f32_in(src);
                    self.store_f64(dest, f64::from(value));
                }
            }
            8 => {
                // VCVT integer -> float (non-fixed).  Bit7 signed flag.
                if !bit6 {
                    return Err(Trap::Undefined);
                }
                let signed = bit7;
                let src = Self::reg_vm(inst, false);
                let raw = self.s(src);
                if double {
                    let value = if signed {
                        f64::from(raw as i32)
                    } else {
                        f64::from(raw)
                    };
                    let dest = Self::reg_vd(inst, true);
                    self.store_f64(dest, value);
                } else {
                    let value = if signed {
                        (raw as i32) as f32
                    } else {
                        raw as f32
                    };
                    let dest = Self::reg_vd(inst, false);
                    self.store_f32(dest, value);
                }
            }
            0xa | 0xb | 0xe | 0xf => {
                // Fixed-point conversion.  opc2 bit2 is direction (0 int->float,
                // 1 float->int); bit0 is signedness; bit7 selects 32-bit fixed
                // (1) or 16-bit fixed (0).  The #fbits immediate is encoded in
                // the Vm/M single-register field.
                if !bit6 {
                    return Err(Trap::Undefined);
                }
                let to_int = opc2 & 4 != 0;
                let unsigned = opc2 & 1 != 0;
                let width: u8 = if bit7 { 32 } else { 16 };
                let imm = Self::reg_vm(inst, false);
                if imm >= u32::from(width) {
                    return Err(Trap::Undefined);
                }
                let fbits = width - imm as u8;
                let reg = Self::reg_vd(inst, double);
                let container = self.get_reg(double, reg);
                if !to_int {
                    let raw = container & if width == 16 { 0xffff } else { 0xffff_ffff };
                    let value = if width == 16 {
                        if unsigned {
                            f64::from(raw as u16)
                        } else {
                            f64::from(raw as u16 as i16)
                        }
                    } else if unsigned {
                        f64::from(raw as u32)
                    } else {
                        f64::from(raw as u32 as i32)
                    };
                    let scaled = value * pow2_f64(-i32::from(fbits));
                    if double {
                        self.set_d(reg, scaled.to_bits());
                    } else {
                        self.set_s(reg, (scaled as f32).to_bits());
                    }
                } else {
                    let value = if double {
                        f64::from_bits(container)
                    } else {
                        f64::from(f32::from_bits(container as u32))
                    };
                    let (magnitude, invalid) =
                        f64_to_scaled_int(value, !unsigned, width, fbits, FpRound::Zero);
                    if invalid {
                        self.raise(FPSCR_IOC);
                    }
                    let extended = extend_fixed_result(magnitude, unsigned, width, double);
                    if double {
                        self.set_d(reg, extended);
                    } else {
                        self.set_s(reg, extended as u32);
                    }
                }
            }
            0xc | 0xd => {
                // VCVT/VCVTR float -> integer.  Bit7 clear selects VCVTR
                // (FPSCR rounding); set selects truncation toward zero.
                if !bit6 {
                    return Err(Trap::Undefined);
                }
                let signed = opc2 & 1 != 0;
                let round = if bit7 { FpRound::Zero } else { self.rounding() };
                let value = if double {
                    let src = Self::reg_vm(inst, true);
                    f64::from_bits(self.d(src))
                } else {
                    let src = Self::reg_vm(inst, false);
                    f64::from(f32::from_bits(self.s(src)))
                };
                let (magnitude, invalid) = f64_to_scaled_int(value, signed, 32, 0, round);
                if invalid {
                    self.raise(FPSCR_IOC);
                }
                let dest = Self::reg_vd(inst, false);
                let bits = if signed {
                    magnitude as i32 as u32
                } else {
                    magnitude as u32
                };
                self.set_s(dest, bits);
            }
            _ => return Err(Trap::Undefined),
        }
        Ok(())
    }

    // --- arithmetic helpers ---------------------------------------------------

    #[inline]
    fn f32_raw(&self, reg: u32) -> f32 {
        f32::from_bits(self.s(reg))
    }

    #[inline]
    fn f64_raw(&self, reg: u32) -> f64 {
        f64::from_bits(self.d(reg))
    }

    #[inline]
    fn f32_in(&self, reg: u32) -> f32 {
        self.f32_finish_input(f32::from_bits(self.s(reg)))
    }

    #[inline]
    fn f64_in(&self, reg: u32) -> f64 {
        self.f64_finish_input(f64::from_bits(self.d(reg)))
    }

    #[inline]
    fn store_f32(&mut self, reg: u32, value: f32) {
        self.set_s(reg, self.f32_finish(value).to_bits());
    }

    #[inline]
    fn store_f64(&mut self, reg: u32, value: f64) {
        self.set_d(reg, self.f64_finish(value).to_bits());
    }

    fn f32_finish_input(&self, value: f32) -> f32 {
        let bits = value.to_bits();
        if self.flush_to_zero() && bits & 0x7f80_0000 == 0 && bits & 0x007f_ffff != 0 {
            f32::from_bits(bits & 0x8000_0000)
        } else if self.default_nan() && value.is_nan() {
            f32::from_bits(0x7fc0_0000)
        } else {
            value
        }
    }

    fn f64_finish_input(&self, value: f64) -> f64 {
        let bits = value.to_bits();
        if self.flush_to_zero()
            && bits & 0x7ff0_0000_0000_0000 == 0
            && bits & 0x000f_ffff_ffff_ffff != 0
        {
            f64::from_bits(bits & 0x8000_0000_0000_0000)
        } else if self.default_nan() && value.is_nan() {
            f64::from_bits(0x7ff8_0000_0000_0000)
        } else {
            value
        }
    }

    fn f32_finish(&self, value: f32) -> f32 {
        let bits = value.to_bits();
        if self.flush_to_zero() && bits & 0x7f80_0000 == 0 && bits & 0x007f_ffff != 0 {
            f32::from_bits(bits & 0x8000_0000)
        } else if self.default_nan() && value.is_nan() {
            f32::from_bits(0x7fc0_0000)
        } else {
            value
        }
    }

    fn f64_finish(&self, value: f64) -> f64 {
        let bits = value.to_bits();
        if self.flush_to_zero()
            && bits & 0x7ff0_0000_0000_0000 == 0
            && bits & 0x000f_ffff_ffff_ffff != 0
        {
            f64::from_bits(bits & 0x8000_0000_0000_0000)
        } else if self.default_nan() && value.is_nan() {
            f64::from_bits(0x7ff8_0000_0000_0000)
        } else {
            value
        }
    }

    fn add_f64(&mut self, a: f64, b: f64) -> f64 {
        let r = a + b;
        self.note_arith(a, b, r);
        self.f64_finish(r)
    }

    fn sub_f64(&mut self, a: f64, b: f64) -> f64 {
        let r = a - b;
        self.note_arith(a, b, r);
        self.f64_finish(r)
    }

    fn mul_f64(&mut self, a: f64, b: f64) -> f64 {
        let r = a * b;
        self.note_arith(a, b, r);
        self.f64_finish(r)
    }

    fn div_f64(&mut self, a: f64, b: f64) -> f64 {
        let r = a / b;
        if b == 0.0 && a != 0.0 && !a.is_nan() {
            self.raise(FPSCR_DZC);
        } else if r.is_nan() && !a.is_nan() && !b.is_nan() {
            self.raise(FPSCR_IOC);
        } else if r.is_infinite() && a.is_finite() && b.is_finite() && b != 0.0 {
            self.raise(FPSCR_OFC);
        }
        self.f64_finish(r)
    }

    fn neg_f64(&mut self, a: f64) -> f64 {
        f64::from_bits(a.to_bits() ^ (1u64 << 63))
    }

    fn add_f32(&mut self, a: f32, b: f32) -> f32 {
        let r = a + b;
        self.note_arith_f32(a, b, r);
        self.f32_finish(r)
    }

    fn sub_f32(&mut self, a: f32, b: f32) -> f32 {
        let r = a - b;
        self.note_arith_f32(a, b, r);
        self.f32_finish(r)
    }

    fn mul_f32(&mut self, a: f32, b: f32) -> f32 {
        let r = a * b;
        self.note_arith_f32(a, b, r);
        self.f32_finish(r)
    }

    fn div_f32(&mut self, a: f32, b: f32) -> f32 {
        let r = a / b;
        if b == 0.0 && a != 0.0 && !a.is_nan() {
            self.raise(FPSCR_DZC);
        } else if r.is_nan() && !a.is_nan() && !b.is_nan() {
            self.raise(FPSCR_IOC);
        } else if r.is_infinite() && a.is_finite() && b.is_finite() && b != 0.0 {
            self.raise(FPSCR_OFC);
        }
        self.f32_finish(r)
    }

    fn neg_f32(&mut self, a: f32) -> f32 {
        f32::from_bits(a.to_bits() ^ (1u32 << 31))
    }

    fn note_arith(&mut self, a: f64, b: f64, r: f64) {
        if r.is_nan() && !a.is_nan() && !b.is_nan() {
            self.raise(FPSCR_IOC);
        } else if r.is_infinite() && a.is_finite() && b.is_finite() {
            self.raise(FPSCR_OFC);
        }
    }

    fn note_arith_f32(&mut self, a: f32, b: f32, r: f32) {
        if r.is_nan() && !a.is_nan() && !b.is_nan() {
            self.raise(FPSCR_IOC);
        } else if r.is_infinite() && a.is_finite() && b.is_finite() {
            self.raise(FPSCR_OFC);
        }
    }

    fn sqrt_f64(&mut self, value: f64) -> f64 {
        if value.is_nan() {
            return self.f64_finish(value);
        }
        let bits = value.to_bits();
        if bits & 0x7fff_ffff_ffff_ffff == 0 {
            return value; // +0 or -0
        }
        if bits >> 63 != 0 {
            self.raise(FPSCR_IOC);
            return self.f64_finish(f64::from_bits(0x7ff8_0000_0000_0000));
        }
        if value.is_infinite() {
            return value;
        }
        let r = sqrt_f64(value);
        self.f64_finish(r)
    }

    fn sqrt_f32(&mut self, value: f32) -> f32 {
        if value.is_nan() {
            return self.f32_finish(value);
        }
        let bits = value.to_bits();
        if bits & 0x7fff_ffff == 0 {
            return value;
        }
        if bits >> 31 != 0 {
            self.raise(FPSCR_IOC);
            return self.f32_finish(f32::from_bits(0x7fc0_0000));
        }
        if value.is_infinite() {
            return value;
        }
        let r = sqrt_f64(f64::from(value)) as f32;
        self.f32_finish(r)
    }

    fn compare_f64(&mut self, a: f64, b: f64, signal: bool) {
        let nzcv = if a.is_nan() || b.is_nan() {
            if signal || is_snan_f64(a) || is_snan_f64(b) {
                self.raise(FPSCR_IOC);
            }
            0x3000_0000
        } else if a == b {
            0x6000_0000
        } else if a < b {
            0x8000_0000
        } else {
            0x2000_0000
        };
        self.fpscr = (self.fpscr & !FPSCR_NZCV_MASK) | nzcv;
    }

    fn compare_f32(&mut self, a: f32, b: f32, signal: bool) {
        let nzcv = if a.is_nan() || b.is_nan() {
            if signal || is_snan_f32(a) || is_snan_f32(b) {
                self.raise(FPSCR_IOC);
            }
            0x3000_0000
        } else if a == b {
            0x6000_0000
        } else if a < b {
            0x8000_0000
        } else {
            0x2000_0000
        };
        self.fpscr = (self.fpscr & !FPSCR_NZCV_MASK) | nzcv;
    }
}

// --- software arithmetic / conversions --------------------------------------

#[inline]
fn pow2_f64(exp: i32) -> f64 {
    if (-1022..=1023).contains(&exp) {
        f64::from_bits(((exp + 1023) as u64) << 52)
    } else if exp > 1023 {
        f64::from_bits(0x7ff0_0000_0000_0000)
    } else {
        0.0
    }
}

fn sqrt_f64(value: f64) -> f64 {
    let bits = value.to_bits();
    if value.is_nan() {
        return value;
    }
    let sign = bits >> 63 != 0;
    let abs = bits & 0x7fff_ffff_ffff_ffff;
    if abs == 0 {
        return value;
    }
    if sign {
        return f64::from_bits(0x7ff8_0000_0000_0000);
    }
    if abs >= 0x7ff0_0000_0000_0000 {
        return value; // +inf
    }

    let exp_raw = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    let (mant, exponent) = if exp_raw == 0 {
        let p = 63 - frac.leading_zeros() as i32;
        (frac << (52 - p), p - 1074)
    } else {
        ((1u64 << 52) | frac, exp_raw - 1023)
    };

    // Make the exponent even so sqrt(mant * 2^exponent) is
    // sqrt(mant) * 2^(exponent/2).  Compute 53 significant bits with an
    // exact integer square root and round to nearest (a square-root midpoint
    // is never an integer here, so the nearest rounding decision is exact).
    let odd = exponent & 1 != 0;
    let q = if odd { mant << 1 } else { mant };
    let k = (exponent - if odd { 1 } else { 0 }) / 2 - 26;
    let radicand = u128::from(q) << 52;
    let mut root = isqrt_u128(radicand);
    let rem = radicand - root * root;
    if rem > root {
        root += 1;
    }
    let mut biased_exp = k + 26 + 1023;
    if root == (1u128 << 53) {
        root >>= 1;
        biased_exp += 1;
    }
    let fraction = (root - (1u128 << 52)) as u64;
    f64::from_bits(((biased_exp as u64) << 52) | fraction)
}

/// Floor of the integer square root of `n`.
fn isqrt_u128(n: u128) -> u128 {
    if n == 0 {
        return 0;
    }
    let bits = 128 - n.leading_zeros();
    let mut x = 1u128 << ((bits + 1) / 2);
    loop {
        let y = (x + n / x) >> 1;
        if y >= x {
            return x;
        }
        x = y;
    }
}

#[inline]
fn is_snan_f64(value: f64) -> bool {
    let bits = value.to_bits();
    let exp = (bits >> 52) & 0x7ff;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    exp == 0x7ff && frac != 0 && (frac & (1u64 << 51)) == 0
}

#[inline]
fn is_snan_f32(value: f32) -> bool {
    let bits = value.to_bits();
    let exp = (bits >> 23) & 0xff;
    let frac = bits & 0x007f_ffff;
    exp == 0xff && frac != 0 && (frac & (1u32 << 22)) == 0
}

/// Round a positive width-bit magnitude `value` (with `fbits` fractional
/// bits) after scaling by 2^fbits.  Returns the rounded integer magnitude and
/// whether any exception was raised.  Saturates like the ARM VFP conversion
/// instructions; NaN converts to zero.
fn f64_to_scaled_int(
    value: f64,
    signed: bool,
    width: u8,
    fbits: u8,
    round: FpRound,
) -> (i64, bool) {
    let bits = value.to_bits();
    let sign = bits >> 63 != 0;
    let exp_raw = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;

    let max_unsigned = if width >= 32 {
        i64::from(u32::MAX)
    } else {
        (1i64 << width) - 1
    };
    let max_signed = if width >= 32 {
        i64::from(i32::MAX)
    } else {
        (1i64 << (width - 1)) - 1
    };
    let min_neg_mag = if width >= 32 {
        1i64 << 31
    } else {
        1i64 << (width - 1)
    };

    if exp_raw == 0x7ff {
        if frac != 0 {
            return (0, true); // NaN -> 0, invalid
        }
        // Infinity saturates.
        if signed {
            return (if sign { -min_neg_mag } else { max_signed }, true);
        }
        return (if sign { 0 } else { max_unsigned }, true);
    }
    if exp_raw == 0 && frac == 0 {
        return (0, false);
    }

    let (sig, exp) = if exp_raw == 0 {
        let p = 63 - frac.leading_zeros() as i32;
        (frac << (52 - p), p - 1074)
    } else {
        ((1u64 << 52) | frac, exp_raw - 1023)
    };
    let shift = exp - 52 + i32::from(fbits);
    let mag = if shift >= 0 {
        let amount = shift as u32;
        if amount >= 64 {
            u64::MAX
        } else {
            sig.checked_shl(amount).unwrap_or(u64::MAX)
        }
    } else {
        round_shift_right(sig, (-shift) as u32, round, sign)
    };

    // Range check and sign application.
    if sign {
        if signed {
            if mag > min_neg_mag as u64 {
                (-min_neg_mag, true)
            } else {
                (-(mag as i64), false)
            }
        } else if mag == 0 {
            (0, false)
        } else {
            (0, true)
        }
    } else if signed {
        if mag > max_signed as u64 {
            (max_signed, true)
        } else {
            (mag as i64, false)
        }
    } else if mag > max_unsigned as u64 {
        (max_unsigned, true)
    } else {
        (mag as i64, false)
    }
}

fn round_shift_right(sig: u64, amount: u32, round: FpRound, sign: bool) -> u64 {
    if amount >= 64 {
        let tiny_nonzero = sig != 0;
        return match round {
            FpRound::PlusInf => u64::from(tiny_nonzero && !sign),
            FpRound::MinusInf => u64::from(tiny_nonzero && sign),
            FpRound::NearestEven | FpRound::Zero => 0,
        };
    }
    let q = sig >> amount;
    let rem = sig & ((1u64 << amount) - 1);
    let half = 1u64 << (amount - 1);
    let inc = match round {
        FpRound::Zero => false,
        FpRound::NearestEven => rem > half || (rem == half && (q & 1) != 0),
        FpRound::PlusInf => !sign && rem != 0,
        FpRound::MinusInf => sign && rem != 0,
    };
    q + u64::from(inc)
}

fn extend_fixed_result(value: i64, unsigned: bool, width: u8, double: bool) -> u64 {
    if double {
        if unsigned {
            value as u64
        } else if width == 16 {
            (value as i16 as i64) as u64
        } else {
            (value as i32 as i64) as u64
        }
    } else if unsigned {
        u64::from(value as u32)
    } else if width == 16 {
        u64::from(value as i16 as i32 as u32)
    } else {
        u64::from(value as i32 as u32)
    }
}

fn vfp_expand_imm64(imm8: u8) -> u64 {
    let sign = u64::from((imm8 >> 7) & 1);
    let b = (imm8 >> 6) & 1;
    let cd = u64::from((imm8 >> 4) & 3);
    let frac = u64::from(imm8 & 0xf);
    let rep = if b != 0 { 0xff } else { 0 };
    let exp = (u64::from(1 - b) << 10) | (rep << 2) | cd;
    (sign << 63) | (exp << 52) | (frac << 48)
}

fn vfp_expand_imm32(imm8: u8) -> u32 {
    let sign = u32::from((imm8 >> 7) & 1);
    let b = (imm8 >> 6) & 1;
    let cd = u32::from((imm8 >> 4) & 3);
    let frac = u32::from(imm8 & 0xf);
    let rep = if b != 0 { 0x1f } else { 0 };
    let exp = (u32::from(1 - b) << 7) | (rep << 2) | cd;
    (sign << 31) | (exp << 23) | (frac << 19)
}

fn f16_to_f64_bits(half: u16) -> u64 {
    let sign = u64::from(half >> 15);
    let exp = (half >> 10) & 0x1f;
    let frac = u64::from(half & 0x3ff);
    if exp == 0 {
        if frac == 0 {
            return sign << 63;
        }
        let p = 63 - frac.leading_zeros() as i32;
        let e = p - 24;
        let mant = (frac << (52 - p)) & ((1u64 << 52) - 1);
        return (sign << 63) | (((e + 1023) as u64) << 52) | mant;
    }
    if exp == 0x1f {
        if frac == 0 {
            return (sign << 63) | (0x7ffu64 << 52);
        }
        let mut mant = frac << 42;
        if mant & (1u64 << 51) == 0 {
            mant |= 1u64 << 51;
        }
        return (sign << 63) | (0x7ffu64 << 52) | mant;
    }
    let e = i32::from(exp) - 15;
    (sign << 63) | (((e + 1023) as u64) << 52) | (frac << 42)
}

fn f64_to_f16_bits(value: f64, default_nan: bool, round: FpRound) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 63) & 1) as u16;
    let exp_raw = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;

    if exp_raw == 0x7ff {
        if frac == 0 {
            return (sign << 15) | 0x7c00;
        }
        let mant = ((frac >> 42) & 0x3ff) as u16;
        let quiet = if default_nan || mant == 0 { 0x200 } else { 0 };
        return (sign << 15) | 0x7c00 | mant | quiet;
    }
    if exp_raw == 0 && frac == 0 {
        return sign << 15;
    }

    let (sig, exp) = if exp_raw == 0 {
        let p = 63 - frac.leading_zeros() as i32;
        (frac << (52 - p), p - 1074)
    } else {
        ((1u64 << 52) | frac, exp_raw - 1023)
    };
    let neg = sign != 0;

    if exp >= -14 {
        // Normal half: keep 10 fractional bits.
        let q = round_shift_right(sig, 42, round, neg);
        if q >= 2048 {
            let e = exp + 1;
            if e > 15 {
                return (sign << 15) | 0x7c00;
            }
            let exp_field = (e + 15) as u16;
            return (sign << 15) | (exp_field << 10);
        }
        let e = exp;
        if e > 15 {
            return (sign << 15) | 0x7c00;
        }
        let exp_field = (e + 15) as u16;
        let mant = (q as u16) & 0x3ff;
        (sign << 15) | (exp_field << 10) | mant
    } else {
        // Subnormal half: units of 2^-24.
        let drop = 28 - exp;
        if drop >= 64 {
            return sign << 15;
        }
        let q = round_shift_right(sig, drop as u32, round, neg);
        if q == 0 {
            return sign << 15;
        }
        if q >= 1024 {
            // Rounded up to the smallest normal half.
            return (sign << 15) | (1 << 10);
        }
        (sign << 15) | (q as u16)
    }
}
