//! Machine arithmetic for values whose range is proved where they are used
//! (hardening gate H-05).
//!
//! `overflow-checks = true` tests every `+`, `-` and `*`. On samples, transform
//! coefficients and search coordinates that test is not one branch: a loop of
//! eight or sixteen lanes stays scalar because each lane needs its own way to
//! panic. Where the operands' range already rules a wrap out, [`Ex`] states so: its
//! operators are the plain machine ones in every release build, and a
//! `debug_assert!` checks each result in debug and fuzz builds.
//!
//! Every use says what bounds its operands. A value that a bitstream or a caller can
//! make arbitrarily large keeps ordinary arithmetic, which the shipped build tests.
//! ([`crate::geom::Ix`] is the same thing for sample and block indices.)

/// A number whose arithmetic cannot leave its type; see the module docs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Ex<T>(pub T);

macro_rules! ex_op {
    ($t:ty: $($tr:ident $f:ident $wrap:ident $chk:ident),*) => {$(
        impl core::ops::$tr<$t> for Ex<$t> {
            type Output = Ex<$t>;
            #[inline(always)]
            fn $f(self, o: $t) -> Ex<$t> {
                debug_assert!(self.0.$chk(o).is_some(), "bounded arithmetic wrapped");
                Ex(self.0.$wrap(o))
            }
        }
        impl core::ops::$tr<Ex<$t>> for Ex<$t> {
            type Output = Ex<$t>;
            #[inline(always)]
            fn $f(self, o: Ex<$t>) -> Ex<$t> {
                core::ops::$tr::$f(self, o.0)
            }
        }
    )*};
}
macro_rules! ex {
    ($($t:ty)*) => {$(
        ex_op!($t: Add add wrapping_add checked_add, Sub sub wrapping_sub checked_sub,
            Mul mul wrapping_mul checked_mul);
        impl core::ops::Shr<u32> for Ex<$t> {
            type Output = Ex<$t>;
            #[inline(always)]
            fn shr(self, n: u32) -> Ex<$t> {
                debug_assert!(n < <$t>::BITS);
                Ex(self.0.wrapping_shr(n))
            }
        }
        impl core::ops::AddAssign<$t> for Ex<$t> {
            #[inline(always)]
            fn add_assign(&mut self, o: $t) {
                *self = *self + o;
            }
        }
    )*};
}
ex!(i32 i64 u16 u32 isize);
