//! Integer dot products for the exact vector scan (D132).
//!
//! Portable x86_64 builds target SSE2, where the plain loop widens bytes slowly. So on
//! x86_64 a copy of the loop is compiled for AVX2 and picked at run time when the CPU has
//! it. Both copies sum the same integer products, so they return the same value.
//!
//! [`dot_i8_rows`] scores many rows per call. It checks the CPU once, and its AVX2 copy
//! inlines the row loop.

/// The dot product of 2 rows of signed bytes, over the shorter row's length.
///
/// Each product widens to i32. So the sum can't overflow for up to 131,071 values, or
/// 133,144 when neither row holds -128.
#[inline]
pub fn dot_i8(a: &[i8], b: &[i8]) -> i32 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: `dot_avx2` only needs the CPU to support AVX2, checked just above.
        return unsafe { dot_avx2(a, b) };
    }
    dot_portable(a, b)
}

/// Sets `out[i]` to [`dot_i8`] of `query` and row `i` of `rows`. Rows are `query.len()`
/// bytes each. It fills as many slots as `rows` has whole rows, up to `out.len()`.
pub fn dot_i8_rows(query: &[i8], rows: &[i8], out: &mut [i32]) {
    if query.is_empty() {
        out.fill(0);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: `rows_avx2` only needs the CPU to support AVX2, checked just above.
        return unsafe { rows_avx2(query, rows, out) };
    }
    rows_portable(query, rows, out);
}

/// Which copy [`dot_i8`] runs on this CPU: `avx2` or `portable`.
pub fn dot_i8_kernel() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        return "avx2";
    }
    "portable"
}

/// The loop for any CPU. Integer sums are associative, so the compiler vectorizes it.
#[inline(always)]
fn dot_portable(a: &[i8], b: &[i8]) -> i32 {
    a.iter().zip(b).map(|(&a, &b)| i32::from(a) * i32::from(b)).sum::<i32>()
}

/// The row loop for any CPU. `query` isn't empty.
#[inline(always)]
fn rows_portable(query: &[i8], rows: &[i8], out: &mut [i32]) {
    for (out, row) in out.iter_mut().zip(rows.chunks_exact(query.len())) {
        *out = dot_portable(query, row);
    }
}

/// The same loop compiled for AVX2. It becomes sign extends and `vpmaddwd`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn dot_avx2(a: &[i8], b: &[i8]) -> i32 {
    dot_portable(a, b)
}

/// The row loop compiled for AVX2. The dot inlines into it, so each row costs no call.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn rows_avx2(query: &[i8], rows: &[i8], out: &mut [i32]) {
    rows_portable(query, rows, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seeded rows of every byte value, -128 included.
    fn rows(seed: u64, len: usize) -> (Vec<i8>, Vec<i8>) {
        let mut state = seed;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 56) as u8 as i8
        };
        let a = (0..len).map(|_| next()).collect();
        let b = (0..len).map(|_| next()).collect();
        (a, b)
    }

    #[test]
    fn dot_i8_matches_a_plain_sum() {
        for (seed, len) in [(1, 0), (2, 1), (3, 7), (4, 31), (5, 256), (6, 1000)] {
            let (a, b) = rows(seed, len);
            let want: i64 = a.iter().zip(&b).map(|(&a, &b)| i64::from(a) * i64::from(b)).sum();
            assert_eq!(i64::from(dot_i8(&a, &b)), want, "len {len}");
            assert_eq!(dot_i8(&a, &b[..len / 2]), dot_portable(&a[..len / 2], &b[..len / 2]));
        }
        let extreme = vec![-128i8; 4096];
        assert_eq!(dot_i8(&extreme, &extreme), 4096 * 16_384);
        assert!(["avx2", "portable"].contains(&dot_i8_kernel()));
    }

    #[test]
    fn dot_i8_rows_matches_dot_i8_per_row() {
        for (seed, dim, count) in [(1, 1, 5), (2, 15, 9), (3, 256, 70), (4, 257, 3), (5, 33, 0)] {
            let (query, _) = rows(seed, dim);
            let (table, _) = rows(seed + 100, dim * count);
            // 1 slot more than rows, and a partial row: both are left alone.
            let mut table = table;
            table.extend(query.iter().take(dim / 2));
            let mut out = vec![7; count + 1];
            dot_i8_rows(&query, &table, &mut out);
            for (row, &got) in table.chunks_exact(dim).zip(&out) {
                assert_eq!(got, dot_i8(&query, row), "dim {dim}");
                assert_eq!(got, dot_portable(&query, row), "dim {dim}");
            }
            assert_eq!(out[count], 7, "dim {dim}");
        }
        let mut out = [9; 3];
        dot_i8_rows(&[], &[1, 2, 3], &mut out);
        assert_eq!(out, [0; 3]);
    }

    #[test]
    fn the_avx2_dot_equals_the_portable_dot() {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // Around the 16 and 32 byte vector widths, and the model's 256.
            let lens = [0, 1, 15, 16, 17, 31, 32, 33, 64, 255, 256, 257, 768, 1024];
            for seed in 0..2000u64 {
                let len = lens[seed as usize % lens.len()];
                let (a, b) = rows(seed, len);
                // SAFETY: the CPU has AVX2, checked above.
                let fast = unsafe { dot_avx2(&a, &b) };
                assert_eq!(fast, dot_portable(&a, &b), "seed {seed}, len {len}");
            }
            for (seed, dim) in [(7, 1), (8, 31), (9, 256), (10, 257)] {
                let (query, _) = rows(seed, dim);
                let (table, _) = rows(seed + 100, dim * 50);
                let (mut fast, mut slow) = (vec![0; 50], vec![0; 50]);
                // SAFETY: the CPU has AVX2, checked above.
                unsafe { rows_avx2(&query, &table, &mut fast) };
                rows_portable(&query, &table, &mut slow);
                assert_eq!(fast, slow, "dim {dim}");
            }
            let extreme = vec![-128i8; 4096];
            // SAFETY: the CPU has AVX2, checked above.
            assert_eq!(unsafe { dot_avx2(&extreme, &extreme) }, dot_portable(&extreme, &extreme));
            assert_eq!(dot_i8_kernel(), "avx2");
            return;
        }
        println!("skipped: this CPU has no AVX2, so only the portable dot runs");
    }
}
