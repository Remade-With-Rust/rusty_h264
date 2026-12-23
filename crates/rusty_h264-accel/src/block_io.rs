//! Small blocks in and out of a plane with ONE bounds check.
//!
//! A column of neighbours or a block of rows read through safe slices is checked once
//! per row, because the compiler does not derive `r * stride <= (N - 1) * stride` from
//! `r < N`. The whole window is tested here, once.

/// Whether `rows` rows of `width` samples at `off`, `stride` apart, lie inside `len`.
#[inline(always)]
fn window(len: usize, off: usize, stride: usize, rows: usize, width: usize) -> bool {
    // `stride` is bounded so that the product cannot wrap; `rows` is a small constant.
    len.checked_sub(off).is_some_and(|room| stride < 1 << 30 && (rows - 1) * stride + width <= room)
}

/// `N` samples of one column, top to bottom. Panics if the column leaves the plane.
#[inline(always)]
pub fn column<const N: usize>(plane: &[u8], off: usize, stride: usize) -> [u8; N] {
    const { assert!(N > 0 && N <= 64) };
    assert!(window(plane.len(), off, stride, N, 1));
    // SAFETY: the last row's sample was just shown to be inside the plane, and every
    // other row lies before it.
    core::array::from_fn(|r| unsafe { *plane.get_unchecked(off.wrapping_add(r.wrapping_mul(stride))) })
}

/// Stores the `N * N` block `src` (packed rows) at `off`. Panics if `src` is shorter
/// than the block or the block leaves the plane.
#[inline(always)]
pub fn put_block<const N: usize>(src: &[u8], plane: &mut [u8], off: usize, stride: usize) {
    const { assert!(N > 0 && N <= 64) };
    assert!(src.len() >= N * N && stride >= N && window(plane.len(), off, stride, N, N));
    // SAFETY: both windows were just tested; a shared and an exclusive slice cannot
    // overlap.
    unsafe {
        let (s, d) = (src.as_ptr(), plane.as_mut_ptr().add(off));
        for r in 0..N {
            core::ptr::copy_nonoverlapping(s.add(r * N), crate::rows::at(d, r, stride), N);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_indexing() {
        for stride in [16usize, 19, 40] {
            let (off, len) = (5, 5 + 15 * stride + 16);
            let mut plane: Vec<u8> = (0..len).map(|i| (i * 7 + i / 13) as u8).collect();
            let col = column::<16>(&plane, off, stride);
            assert!(col.iter().enumerate().all(|(r, &v)| v == plane[off + r * stride]));
            let src: Vec<u8> = (0..256).map(|i| (i * 31) as u8).collect();
            let mut want = plane.clone();
            for r in 0..16 {
                want[off + r * stride..][..16].copy_from_slice(&src[r * 16..][..16]);
            }
            put_block::<16>(&src, &mut plane, off, stride);
            assert_eq!(plane, want, "stride {stride}");
        }
    }

    #[test]
    fn windows_are_tested() {
        let ok = |f: fn()| std::panic::catch_unwind(f).is_ok();
        assert!(ok(|| { let _ = column::<4>(&[0; 31], 0, 10); }));
        assert!(!ok(|| { let _ = column::<4>(&[0; 30], 0, 10); }));
        assert!(!ok(|| { let _ = column::<4>(&[0; 30], usize::MAX, 10); }));
        assert!(!ok(|| { let _ = column::<4>(&[0; 30], 0, usize::MAX / 3 + 1); }));
        assert!(ok(|| put_block::<4>(&[0; 16], &mut [0; 34], 0, 10)));
        assert!(!ok(|| put_block::<4>(&[0; 16], &mut [0; 33], 0, 10)));
        assert!(!ok(|| put_block::<4>(&[0; 15], &mut [0; 40], 0, 10)));
        assert!(!ok(|| put_block::<4>(&[0; 16], &mut [0; 40], usize::MAX - 2, 10)));
    }
}
