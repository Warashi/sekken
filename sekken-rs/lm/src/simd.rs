//! 採点経路の要素演算。exp を含む演算は libm を 1 要素ずつ呼ぶと
//! 1 要素 20 サイクルほどかかり、行数 24 の forward で行列積の 1/3 に
//! 相当した。NEON では 4 要素、x86_64 の AVX2 と FMA では 8 要素まとめて
//! 多項式で exp を求める。
//!
//! exp は Cephes の expf と同じ範囲縮小と 6 次多項式で、誤差は数 ulp。
//! どちらも無い環境は libm のままなので、環境によって最下位の桁が違いうる。
//! 累積角の sin・cos の多項式は、Legacy の `advance_angles` では NEON だけ、Official の
//! `official_angles` では NEON と AVX2 で使う。

/// `g[i] = silu(g[i]) * u[i]`。
pub fn silu_mul(g: &mut [f32], u: &[f32]) {
    silu_mul_impl(g, u);
}

/// `dst[i] = s[i] * silu(z[i])`。
pub fn mul_silu(dst: &mut [f32], s: &[f32], z: &[f32]) {
    mul_silu_impl(dst, s, z);
}

/// NEON の sin・cos の範囲縮小が数 ulp に収まる角の上限。これを超える角は
/// libm に任せる（Mamba-3 の累積角は 1 文で 1000 rad ほど）。
#[cfg(target_arch = "aarch64")]
const MAX_ANGLE: f32 = 8192.0;

/// 累積角を進めて sin と cos を求める。`phi[j] += dtheta[j]`。
pub fn advance_angles(phi: &mut [f32], dtheta: &[f32], sin: &mut [f32], cos: &mut [f32]) {
    advance_angles_impl(phi, dtheta, sin, cos);
}

/// 隣り合う 2 要素を角 j で回す。`v = src * scale + bias` として
/// `out[2j] = v0 cos + v1 sin`、`out[2j + 1] = v1 cos - v0 sin`。
pub fn rotate_pairs(
    src: &[f32],
    scale: f32,
    bias: &[f32],
    sin: &[f32],
    cos: &[f32],
    out: &mut [f32],
) {
    rotate_pairs_impl(src, scale, bias, sin, cos, out);
}

/// `Official` の累積角を進めて sin と cos を求める。
/// `phi[j] = (phi[j] + tanh(angles[j]) π dt) mod 2π`。
pub fn official_angles(phi: &mut [f32], angles: &[f32], dt: f32, sin: &mut [f32], cos: &mut [f32]) {
    let n = phi.len();
    debug_assert!(angles.len() == n && sin.len() == n && cos.len() == n);
    #[cfg(target_arch = "x86_64")]
    if n.is_multiple_of(8) && avx2::available() {
        // avx2 と fma は確かめた。
        return unsafe { avx2::official_angles(phi, angles, dt, sin, cos) };
    }
    #[cfg(target_arch = "aarch64")]
    if n.is_multiple_of(4) {
        return neon::official_angles(phi, angles, dt, sin, cos);
    }
    for j in 0..n {
        let v = phi[j] + angles[j].tanh() * std::f32::consts::PI * dt;
        phi[j] = v - std::f32::consts::TAU * (v / std::f32::consts::TAU).floor();
        (sin[j], cos[j]) = phi[j].sin_cos();
    }
}

/// `log(sum(exp(row)))`。
pub fn log_sum_exp(row: &[f32]) -> f32 {
    let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    max + sum_exp_shifted(row, max).ln()
}

fn silu(x: f32) -> f32 {
    x / (1.0 + (-x).exp())
}

#[cfg(target_arch = "aarch64")]
mod neon {
    use std::arch::aarch64::*;

    /// 4 要素の exp。入力は exp が f32 に収まる範囲に丸める。
    ///
    /// # Safety
    /// NEON は aarch64 の基本命令なので、呼び出し側の条件は無い。
    #[inline(always)]
    pub unsafe fn exp4(x: float32x4_t) -> float32x4_t {
        unsafe {
            let x = vminq_f32(
                vmaxq_f32(x, vdupq_n_f32(-87.336_54)),
                vdupq_n_f32(88.376_26),
            );
            // n = round(x / ln2)、r = x - n ln2（ln2 を 2 つに分けて誤差を抑える）
            let n = vrndnq_f32(vmulq_f32(x, vdupq_n_f32(std::f32::consts::LOG2_E)));
            let r = vfmsq_f32(x, n, vdupq_n_f32(0.693_359_4));
            let r = vfmsq_f32(r, n, vdupq_n_f32(-2.121_944_4e-4));
            // 多項式は依存の鎖を短くするため Estrin の形で評価する
            let r2 = vmulq_f32(r, r);
            let r4 = vmulq_f32(r2, r2);
            let p01 = vfmaq_f32(vdupq_n_f32(0.5), vdupq_n_f32(1.666_666_5e-1), r);
            let p23 = vfmaq_f32(vdupq_n_f32(4.166_579_6e-2), vdupq_n_f32(8.333_452e-3), r);
            let p45 = vfmaq_f32(vdupq_n_f32(1.398_2e-3), vdupq_n_f32(1.987_569_2e-4), r);
            let p = vfmaq_f32(vfmaq_f32(p01, p23, r2), p45, r4);
            let p = vfmaq_f32(r, p, r2);
            let p = vaddq_f32(p, vdupq_n_f32(1.0));
            // 2^n を指数部に置く
            let e = vshlq_n_s32::<23>(vaddq_s32(vcvtq_s32_f32(n), vdupq_n_s32(127)));
            vmulq_f32(p, vreinterpretq_f32_s32(e))
        }
    }

    /// 独立な 4 本の exp。依存の鎖が長いので、並べて out-of-order に重ねる。
    #[inline(always)]
    pub unsafe fn exp4x4(x: [float32x4_t; 4]) -> [float32x4_t; 4] {
        unsafe { std::array::from_fn(|i| exp4(x[i])) }
    }

    #[inline(always)]
    pub unsafe fn silu4x4(x: [float32x4_t; 4]) -> [float32x4_t; 4] {
        unsafe { std::array::from_fn(|i| silu4(x[i])) }
    }

    /// 4 要素の silu。exp の丸めで分母が頭打ちになる大きな負の入力は、
    /// 真の値が 1e-36 より小さいので 0 にする。
    /// 4 要素の sin と cos。Cephes の sinf/cosf と同じ π/4 ごとの範囲縮小と多項式。
    /// 範囲縮小は 3 つに分けた π/4 で行い、|x| < 8192 で誤差は数 ulp。
    ///
    /// # Safety
    /// NEON は aarch64 の基本命令なので、呼び出し側の条件は無い。
    #[inline(always)]
    pub unsafe fn sincos4(x: float32x4_t) -> (float32x4_t, float32x4_t) {
        unsafe {
            let sign_bit = vdupq_n_u32(0x8000_0000);
            let sign_x = vandq_u32(vreinterpretq_u32_f32(x), sign_bit);
            let ax = vabsq_f32(x);
            // j = 象限番号 × 2（偶数に丸める）
            let j = vcvtq_u32_f32(vmulq_f32(ax, vdupq_n_f32(1.273_239_5)));
            let j = vandq_u32(vaddq_u32(j, vdupq_n_u32(1)), vdupq_n_u32(!1));
            let y = vcvtq_f32_u32(j);
            let r = vfmsq_f32(ax, y, vdupq_n_f32(0.785_156_25));
            let r = vfmsq_f32(r, y, vdupq_n_f32(2.418_756_5e-4));
            let r = vfmsq_f32(r, y, vdupq_n_f32(3.774_895e-8));
            let z = vmulq_f32(r, r);
            // sin の多項式: ((-1.95e-4 z + 8.33e-3) z - 1.67e-1) z r + r
            let mut ps = vdupq_n_f32(-1.951_529_6e-4);
            ps = vfmaq_f32(vdupq_n_f32(8.332_161e-3), ps, z);
            ps = vfmaq_f32(vdupq_n_f32(-1.666_665_5e-1), ps, z);
            ps = vfmaq_f32(r, vmulq_f32(ps, z), r);
            // cos の多項式: ((2.44e-5 z - 1.39e-3) z + 4.17e-2) z z - 0.5 z + 1
            let mut pc = vdupq_n_f32(2.443_315_7e-5);
            pc = vfmaq_f32(vdupq_n_f32(-1.388_731_6e-3), pc, z);
            pc = vfmaq_f32(vdupq_n_f32(4.166_664_6e-2), pc, z);
            pc = vmulq_f32(pc, vmulq_f32(z, z));
            pc = vfmsq_f32(pc, vdupq_n_f32(0.5), z);
            pc = vaddq_f32(pc, vdupq_n_f32(1.0));
            // 象限が奇数なら sin と cos を入れ替える
            let swap = vtstq_u32(j, vdupq_n_u32(2));
            let sin = vbslq_f32(swap, pc, ps);
            let cos = vbslq_f32(swap, ps, pc);
            // 符号: sin は象限 2・3 と入力の符号、cos は象限 1・2
            let sin_sign = veorq_u32(sign_x, vshlq_n_u32::<29>(vandq_u32(j, vdupq_n_u32(4))));
            let cos_sign =
                vshlq_n_u32::<29>(vandq_u32(vaddq_u32(j, vdupq_n_u32(2)), vdupq_n_u32(4)));
            (
                vreinterpretq_f32_u32(veorq_u32(vreinterpretq_u32_f32(sin), sin_sign)),
                vreinterpretq_f32_u32(veorq_u32(vreinterpretq_u32_f32(cos), cos_sign)),
            )
        }
    }

    /// 4 要素の tanh。`1 - 2 / (exp(2x) + 1)` で、exp が頭打ちになる大きな入力でも ±1 に収まる。
    #[inline(always)]
    pub unsafe fn tanh4(x: float32x4_t) -> float32x4_t {
        unsafe {
            let e = exp4(vaddq_f32(x, x));
            let two = vdupq_n_f32(2.0);
            vsubq_f32(
                vdupq_n_f32(1.0),
                vdivq_f32(two, vaddq_f32(e, vdupq_n_f32(1.0))),
            )
        }
    }

    /// `super::official_angles` の NEON 版。長さは 4 の倍数。
    pub fn official_angles(
        phi: &mut [f32],
        angles: &[f32],
        dt: f32,
        sin: &mut [f32],
        cos: &mut [f32],
    ) {
        // NEON は aarch64 の基本命令。添字は長さ（4 の倍数）に収めている。
        unsafe {
            let step = vdupq_n_f32(std::f32::consts::PI * dt);
            let tau = vdupq_n_f32(std::f32::consts::TAU);
            let inv_tau = vdupq_n_f32(1.0 / std::f32::consts::TAU);
            for j in (0..phi.len()).step_by(4) {
                let t = tanh4(vld1q_f32(angles.as_ptr().add(j)));
                let v = vfmaq_f32(vld1q_f32(phi.as_ptr().add(j)), t, step);
                let p = vfmsq_f32(v, tau, vrndmq_f32(vmulq_f32(v, inv_tau)));
                vst1q_f32(phi.as_mut_ptr().add(j), p);
                let (sn, cs) = sincos4(p);
                vst1q_f32(sin.as_mut_ptr().add(j), sn);
                vst1q_f32(cos.as_mut_ptr().add(j), cs);
            }
        }
    }

    #[inline(always)]
    pub unsafe fn silu4(x: float32x4_t) -> float32x4_t {
        unsafe {
            let e = exp4(vnegq_f32(x));
            let y = vdivq_f32(x, vaddq_f32(vdupq_n_f32(1.0), e));
            vbslq_f32(vcltq_f32(x, vdupq_n_f32(-87.0)), vdupq_n_f32(0.0), y)
        }
    }
}

#[cfg(target_arch = "aarch64")]
fn silu_mul_impl(g: &mut [f32], u: &[f32]) {
    use std::arch::aarch64::*;
    // 1 要素ずつの依存の鎖が長いので、4 本を並べて out-of-order に重ねる。
    let (g16, gr) = g.as_chunks_mut::<16>();
    let (u16, ur) = u.as_chunks::<16>();
    unsafe {
        for (a, b) in g16.iter_mut().zip(u16) {
            let x: [float32x4_t; 4] = std::array::from_fn(|i| vld1q_f32(a.as_ptr().add(i * 4)));
            for (i, y) in neon::silu4x4(x).into_iter().enumerate() {
                let v = vmulq_f32(y, vld1q_f32(b.as_ptr().add(i * 4)));
                vst1q_f32(a.as_mut_ptr().add(i * 4), v);
            }
        }
    }
    for (a, b) in gr.iter_mut().zip(ur) {
        *a = silu(*a) * b;
    }
}

#[cfg(target_arch = "aarch64")]
fn mul_silu_impl(dst: &mut [f32], s: &[f32], z: &[f32]) {
    use std::arch::aarch64::*;
    let (d16, dr) = dst.as_chunks_mut::<16>();
    let (s16, sr) = s.as_chunks::<16>();
    let (z16, zr) = z.as_chunks::<16>();
    unsafe {
        for ((d, a), b) in d16.iter_mut().zip(s16).zip(z16) {
            let x: [float32x4_t; 4] = std::array::from_fn(|i| vld1q_f32(b.as_ptr().add(i * 4)));
            for (i, y) in neon::silu4x4(x).into_iter().enumerate() {
                let v = vmulq_f32(vld1q_f32(a.as_ptr().add(i * 4)), y);
                vst1q_f32(d.as_mut_ptr().add(i * 4), v);
            }
        }
    }
    for ((d, a), b) in dr.iter_mut().zip(sr).zip(zr) {
        *d = a * silu(*b);
    }
}

#[cfg(target_arch = "aarch64")]
fn advance_angles_impl(phi: &mut [f32], dtheta: &[f32], sin: &mut [f32], cos: &mut [f32]) {
    use std::arch::aarch64::*;
    let n = phi.len().min(dtheta.len()).min(sin.len()).min(cos.len());
    let n4 = n / 4;
    unsafe {
        for i in 0..n4 {
            let p = vaddq_f32(
                vld1q_f32(phi.as_ptr().add(i * 4)),
                vld1q_f32(dtheta.as_ptr().add(i * 4)),
            );
            vst1q_f32(phi.as_mut_ptr().add(i * 4), p);
            if vmaxvq_f32(vabsq_f32(p)) > MAX_ANGLE {
                for j in i * 4..i * 4 + 4 {
                    (sin[j], cos[j]) = phi[j].sin_cos();
                }
                continue;
            }
            let (s, c) = neon::sincos4(p);
            vst1q_f32(sin.as_mut_ptr().add(i * 4), s);
            vst1q_f32(cos.as_mut_ptr().add(i * 4), c);
        }
    }
    for j in n4 * 4..n {
        phi[j] += dtheta[j];
        (sin[j], cos[j]) = phi[j].sin_cos();
    }
}

#[cfg(target_arch = "aarch64")]
fn rotate_pairs_impl(
    src: &[f32],
    scale: f32,
    bias: &[f32],
    sin: &[f32],
    cos: &[f32],
    out: &mut [f32],
) {
    use std::arch::aarch64::*;
    let n = sin
        .len()
        .min(cos.len())
        .min(src.len() / 2)
        .min(bias.len() / 2)
        .min(out.len() / 2);
    let n4 = n / 4;
    unsafe {
        let sc = vdupq_n_f32(scale);
        for i in 0..n4 {
            // 偶数番と奇数番を分けて読む
            let v = vld2q_f32(src.as_ptr().add(i * 8));
            let b = vld2q_f32(bias.as_ptr().add(i * 8));
            let v0 = vaddq_f32(vmulq_f32(v.0, sc), b.0);
            let v1 = vaddq_f32(vmulq_f32(v.1, sc), b.1);
            let s = vld1q_f32(sin.as_ptr().add(i * 4));
            let c = vld1q_f32(cos.as_ptr().add(i * 4));
            let o0 = vaddq_f32(vmulq_f32(v0, c), vmulq_f32(v1, s));
            let o1 = vsubq_f32(vmulq_f32(v1, c), vmulq_f32(v0, s));
            vst2q_f32(out.as_mut_ptr().add(i * 8), float32x4x2_t(o0, o1));
        }
    }
    for j in n4 * 4..n {
        rotate_pair(src, scale, bias, sin[j], cos[j], out, j);
    }
}

#[cfg(target_arch = "aarch64")]
fn sum_exp_shifted(row: &[f32], max: f32) -> f32 {
    use std::arch::aarch64::*;
    let (r16, rr) = row.as_chunks::<16>();
    let mut total = unsafe {
        let m = vdupq_n_f32(max);
        let mut acc = [vdupq_n_f32(0.0); 4];
        for v in r16 {
            let x: [float32x4_t; 4] =
                std::array::from_fn(|i| vsubq_f32(vld1q_f32(v.as_ptr().add(i * 4)), m));
            for (a, e) in acc.iter_mut().zip(neon::exp4x4(x)) {
                *a = vaddq_f32(*a, e);
            }
        }
        vaddvq_f32(vaddq_f32(
            vaddq_f32(acc[0], acc[1]),
            vaddq_f32(acc[2], acc[3]),
        ))
    };
    for v in rr {
        total += (v - max).exp();
    }
    total
}

/// x86_64 の AVX2 と FMA の exp。式は `neon` と同じ。
#[cfg(target_arch = "x86_64")]
mod avx2 {
    use std::arch::x86_64::*;

    /// AVX2 と FMA があるか。無い CPU では libm を 1 要素ずつ呼ぶ。
    pub fn available() -> bool {
        is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")
    }

    /// 8 要素の exp。入力は exp が f32 に収まる範囲に丸める。
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    pub fn exp8(x: __m256) -> __m256 {
        let x = _mm256_min_ps(
            _mm256_max_ps(x, _mm256_set1_ps(-87.336_54)),
            _mm256_set1_ps(88.376_26),
        );
        // n = round(x / ln2)、r = x - n ln2（ln2 を 2 つに分けて誤差を抑える）
        let n = _mm256_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(
            _mm256_mul_ps(x, _mm256_set1_ps(std::f32::consts::LOG2_E)),
        );
        let r = _mm256_fnmadd_ps(n, _mm256_set1_ps(0.693_359_4), x);
        let r = _mm256_fnmadd_ps(n, _mm256_set1_ps(-2.121_944_4e-4), r);
        // 多項式は依存の鎖を短くするため Estrin の形で評価する
        let r2 = _mm256_mul_ps(r, r);
        let r4 = _mm256_mul_ps(r2, r2);
        let p01 = _mm256_fmadd_ps(_mm256_set1_ps(1.666_666_5e-1), r, _mm256_set1_ps(0.5));
        let p23 = _mm256_fmadd_ps(
            _mm256_set1_ps(8.333_452e-3),
            r,
            _mm256_set1_ps(4.166_579_6e-2),
        );
        let p45 = _mm256_fmadd_ps(
            _mm256_set1_ps(1.987_569_2e-4),
            r,
            _mm256_set1_ps(1.398_2e-3),
        );
        let p = _mm256_fmadd_ps(p45, r4, _mm256_fmadd_ps(p23, r2, p01));
        let p = _mm256_fmadd_ps(p, r2, r);
        let p = _mm256_add_ps(p, _mm256_set1_ps(1.0));
        // 2^n を指数部に置く
        let e = _mm256_slli_epi32::<23>(_mm256_add_epi32(
            _mm256_cvtps_epi32(n),
            _mm256_set1_epi32(127),
        ));
        _mm256_mul_ps(p, _mm256_castsi256_ps(e))
    }

    /// 8 要素の tanh。式は `neon::tanh4` と同じ。
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn tanh8(x: __m256) -> __m256 {
        let e = exp8(_mm256_add_ps(x, x));
        let d = _mm256_div_ps(_mm256_set1_ps(2.0), _mm256_add_ps(e, _mm256_set1_ps(1.0)));
        _mm256_sub_ps(_mm256_set1_ps(1.0), d)
    }

    /// 8 要素の sin と cos。範囲縮小と多項式は `neon::sincos4` と同じ。
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn sincos8(x: __m256) -> (__m256, __m256) {
        let sign_x = _mm256_and_si256(_mm256_castps_si256(x), _mm256_set1_epi32(i32::MIN));
        let ax = _mm256_andnot_ps(_mm256_set1_ps(-0.0), x);
        // j = 象限番号 × 2（偶数に丸める）
        let j = _mm256_cvttps_epi32(_mm256_mul_ps(ax, _mm256_set1_ps(1.273_239_5)));
        let j = _mm256_and_si256(
            _mm256_add_epi32(j, _mm256_set1_epi32(1)),
            _mm256_set1_epi32(!1),
        );
        let y = _mm256_cvtepi32_ps(j);
        let r = _mm256_fnmadd_ps(y, _mm256_set1_ps(0.785_156_25), ax);
        let r = _mm256_fnmadd_ps(y, _mm256_set1_ps(2.418_756_5e-4), r);
        let r = _mm256_fnmadd_ps(y, _mm256_set1_ps(3.774_895e-8), r);
        let z = _mm256_mul_ps(r, r);
        let mut ps = _mm256_set1_ps(-1.951_529_6e-4);
        ps = _mm256_fmadd_ps(ps, z, _mm256_set1_ps(8.332_161e-3));
        ps = _mm256_fmadd_ps(ps, z, _mm256_set1_ps(-1.666_665_5e-1));
        ps = _mm256_fmadd_ps(_mm256_mul_ps(ps, z), r, r);
        let mut pc = _mm256_set1_ps(2.443_315_7e-5);
        pc = _mm256_fmadd_ps(pc, z, _mm256_set1_ps(-1.388_731_6e-3));
        pc = _mm256_fmadd_ps(pc, z, _mm256_set1_ps(4.166_664_6e-2));
        pc = _mm256_mul_ps(pc, _mm256_mul_ps(z, z));
        pc = _mm256_fnmadd_ps(_mm256_set1_ps(0.5), z, pc);
        pc = _mm256_add_ps(pc, _mm256_set1_ps(1.0));
        // 象限が奇数なら sin と cos を入れ替える
        let swap = _mm256_castsi256_ps(_mm256_cmpeq_epi32(
            _mm256_and_si256(j, _mm256_set1_epi32(2)),
            _mm256_set1_epi32(2),
        ));
        let sin = _mm256_blendv_ps(ps, pc, swap);
        let cos = _mm256_blendv_ps(pc, ps, swap);
        // 符号: sin は象限 2・3 と入力の符号、cos は象限 1・2
        let sin_sign = _mm256_xor_si256(
            sign_x,
            _mm256_slli_epi32::<29>(_mm256_and_si256(j, _mm256_set1_epi32(4))),
        );
        let cos_sign = _mm256_slli_epi32::<29>(_mm256_and_si256(
            _mm256_add_epi32(j, _mm256_set1_epi32(2)),
            _mm256_set1_epi32(4),
        ));
        (
            _mm256_xor_ps(sin, _mm256_castsi256_ps(sin_sign)),
            _mm256_xor_ps(cos, _mm256_castsi256_ps(cos_sign)),
        )
    }

    /// `super::official_angles` の AVX2 版。長さは 8 の倍数。
    #[target_feature(enable = "avx2,fma")]
    pub fn official_angles(
        phi: &mut [f32],
        angles: &[f32],
        dt: f32,
        sin: &mut [f32],
        cos: &mut [f32],
    ) {
        let step = _mm256_set1_ps(std::f32::consts::PI * dt);
        let tau = _mm256_set1_ps(std::f32::consts::TAU);
        let inv_tau = _mm256_set1_ps(1.0 / std::f32::consts::TAU);
        for j in (0..phi.len()).step_by(8) {
            // 添字は長さ（8 の倍数）に収めている。
            unsafe {
                let t = tanh8(_mm256_loadu_ps(angles.as_ptr().add(j)));
                let v = _mm256_fmadd_ps(t, step, _mm256_loadu_ps(phi.as_ptr().add(j)));
                let p = _mm256_fnmadd_ps(tau, _mm256_floor_ps(_mm256_mul_ps(v, inv_tau)), v);
                _mm256_storeu_ps(phi.as_mut_ptr().add(j), p);
                let (sn, cs) = sincos8(p);
                _mm256_storeu_ps(sin.as_mut_ptr().add(j), sn);
                _mm256_storeu_ps(cos.as_mut_ptr().add(j), cs);
            }
        }
    }

    /// 8 要素の silu。大きな負の入力は `neon::silu4` と同じく 0 にする。
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    pub fn silu8(x: __m256) -> __m256 {
        let e = exp8(_mm256_sub_ps(_mm256_setzero_ps(), x));
        let y = _mm256_div_ps(x, _mm256_add_ps(_mm256_set1_ps(1.0), e));
        let small = _mm256_cmp_ps::<_CMP_LT_OQ>(x, _mm256_set1_ps(-87.0));
        _mm256_andnot_ps(small, y)
    }

    /// 1 要素ずつの依存の鎖が長いので、4 本を並べて out-of-order に重ねる。
    #[target_feature(enable = "avx2,fma")]
    pub fn silu_mul(g: &mut [f32], u: &[f32]) {
        let (g32, gr) = g.as_chunks_mut::<32>();
        let (u32, ur) = u.as_chunks::<32>();
        for (a, b) in g32.iter_mut().zip(u32) {
            // a と b は 32 要素。
            let x: [__m256; 4] =
                std::array::from_fn(|i| unsafe { _mm256_loadu_ps(a.as_ptr().add(i * 8)) });
            for (i, x) in x.into_iter().enumerate() {
                unsafe {
                    let v = _mm256_mul_ps(silu8(x), _mm256_loadu_ps(b.as_ptr().add(i * 8)));
                    _mm256_storeu_ps(a.as_mut_ptr().add(i * 8), v);
                }
            }
        }
        for (a, b) in gr.iter_mut().zip(ur) {
            *a = super::silu(*a) * b;
        }
    }

    #[target_feature(enable = "avx2,fma")]
    pub fn mul_silu(dst: &mut [f32], s: &[f32], z: &[f32]) {
        let (d32, dr) = dst.as_chunks_mut::<32>();
        let (s32, sr) = s.as_chunks::<32>();
        let (z32, zr) = z.as_chunks::<32>();
        for ((d, a), b) in d32.iter_mut().zip(s32).zip(z32) {
            // d、a、b は 32 要素。
            let x: [__m256; 4] =
                std::array::from_fn(|i| unsafe { _mm256_loadu_ps(b.as_ptr().add(i * 8)) });
            for (i, x) in x.into_iter().enumerate() {
                unsafe {
                    let v = _mm256_mul_ps(_mm256_loadu_ps(a.as_ptr().add(i * 8)), silu8(x));
                    _mm256_storeu_ps(d.as_mut_ptr().add(i * 8), v);
                }
            }
        }
        for ((d, a), b) in dr.iter_mut().zip(sr).zip(zr) {
            *d = a * super::silu(*b);
        }
    }

    #[target_feature(enable = "avx2,fma")]
    pub fn sum_exp_shifted(row: &[f32], max: f32) -> f32 {
        let (r32, rr) = row.as_chunks::<32>();
        let m = _mm256_set1_ps(max);
        let mut acc = [_mm256_setzero_ps(); 4];
        for v in r32 {
            for (i, a) in acc.iter_mut().enumerate() {
                // v は 32 要素。
                let x = _mm256_sub_ps(unsafe { _mm256_loadu_ps(v.as_ptr().add(i * 8)) }, m);
                *a = _mm256_add_ps(*a, exp8(x));
            }
        }
        let s = _mm256_add_ps(_mm256_add_ps(acc[0], acc[1]), _mm256_add_ps(acc[2], acc[3]));
        let mut lanes = [0.0f32; 8];
        unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), s) };
        let mut total: f32 = lanes.iter().sum();
        for v in rr {
            total += (v - max).exp();
        }
        total
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn silu_mul_impl(g: &mut [f32], u: &[f32]) {
    #[cfg(target_arch = "x86_64")]
    if avx2::available() {
        // avx2 と fma は確かめた。
        return unsafe { avx2::silu_mul(g, u) };
    }
    for (a, b) in g.iter_mut().zip(u) {
        *a = silu(*a) * b;
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn mul_silu_impl(dst: &mut [f32], s: &[f32], z: &[f32]) {
    #[cfg(target_arch = "x86_64")]
    if avx2::available() {
        // avx2 と fma は確かめた。
        return unsafe { avx2::mul_silu(dst, s, z) };
    }
    for ((d, a), b) in dst.iter_mut().zip(s).zip(z) {
        *d = a * silu(*b);
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn advance_angles_impl(phi: &mut [f32], dtheta: &[f32], sin: &mut [f32], cos: &mut [f32]) {
    for (((p, d), s), c) in phi.iter_mut().zip(dtheta).zip(sin).zip(cos) {
        *p += d;
        (*s, *c) = p.sin_cos();
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn rotate_pairs_impl(
    src: &[f32],
    scale: f32,
    bias: &[f32],
    sin: &[f32],
    cos: &[f32],
    out: &mut [f32],
) {
    let n = sin
        .len()
        .min(cos.len())
        .min(src.len() / 2)
        .min(bias.len() / 2)
        .min(out.len() / 2);
    for j in 0..n {
        rotate_pair(src, scale, bias, sin[j], cos[j], out, j);
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn sum_exp_shifted(row: &[f32], max: f32) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if avx2::available() {
        // avx2 と fma は確かめた。
        return unsafe { avx2::sum_exp_shifted(row, max) };
    }
    row.iter().map(|v| (v - max).exp()).sum()
}

/// `rotate_pairs` の 1 対分。
fn rotate_pair(
    src: &[f32],
    scale: f32,
    bias: &[f32],
    sin: f32,
    cos: f32,
    out: &mut [f32],
    j: usize,
) {
    let v0 = src[2 * j] * scale + bias[2 * j];
    let v1 = src[2 * j + 1] * scale + bias[2 * j + 1];
    out[2 * j] = v0 * cos + v1 * sin;
    out[2 * j + 1] = v1 * cos - v0 * sin;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<f32> {
        (0..1001).map(|i| (i as f32 - 500.0) * 0.2).collect()
    }

    fn assert_rel(a: f32, b: f32, rel: f32) {
        assert!((a - b).abs() <= rel * b.abs() + 1e-30, "{a} vs {b}");
    }

    #[test]
    fn silu_の積は_libm_と数_ulp_で一致する() {
        let x = samples();
        let u: Vec<f32> = x.iter().map(|v| v * 0.5 + 1.0).collect();
        let mut g = x.clone();
        silu_mul(&mut g, &u);
        for ((got, x), u) in g.iter().zip(&x).zip(&u) {
            assert_rel(*got, silu(*x) * u, 1e-6);
        }
        let mut d = vec![0.0; x.len()];
        mul_silu(&mut d, &u, &x);
        for ((got, x), u) in d.iter().zip(&x).zip(&u) {
            assert_rel(*got, u * silu(*x), 1e-6);
        }
    }

    #[test]
    fn 公式の累積角の_sin_cos_は_libm_の式に近い() {
        // SIMD の幅の倍数と端数、大きな角（tanh が飽和する）と負の角を含める。
        for n in [8, 16, 6] {
            let angles: Vec<f32> = (0..n).map(|i| (i as f32 - 3.0) * 1.7).collect();
            let mut phi: Vec<f32> = (0..n).map(|i| i as f32 * 0.9 - 2.0).collect();
            let mut want = phi.clone();
            let (mut sin, mut cos) = (vec![0.0f32; n], vec![0.0f32; n]);
            for step in 0..50 {
                let dt = 0.05 + (step % 7) as f32 * 0.3;
                official_angles(&mut phi, &angles, dt, &mut sin, &mut cos);
                for j in 0..n {
                    let v = want[j] + angles[j].tanh() * std::f32::consts::PI * dt;
                    want[j] = v - std::f32::consts::TAU * (v / std::f32::consts::TAU).floor();
                    assert!((phi[j] - want[j]).abs() < 1e-4, "n {n} step {step} j {j}");
                    // 以降の比較は同じ角で取る。
                    want[j] = phi[j];
                    let (s, c) = phi[j].sin_cos();
                    assert!((sin[j] - s).abs() < 2e-6, "{} vs {s}", sin[j]);
                    assert!((cos[j] - c).abs() < 2e-6, "{} vs {c}", cos[j]);
                }
            }
        }
    }

    #[test]
    fn 極端な入力でも_nan_にならない() {
        let x = [-1e30f32, -200.0, 0.0, 200.0, 1e30];
        let u = [1.0f32; 5];
        let mut g = x;
        silu_mul(&mut g, &u);
        assert!(g.iter().all(|v| v.is_finite()));
        assert_eq!(g[0], 0.0);
        assert_eq!(g[4], 1e30);
    }

    #[test]
    fn 累積角の_sin_cos_は_libm_と一致する() {
        // 1 文で累積する角（1000 rad ほど）を超える範囲まで、細かい刻みで見る。
        let dtheta: Vec<f32> = (0..1024).map(|i| 0.1 + (i % 7) as f32 * 0.37).collect();
        let mut phi = vec![0.0f32; 1024];
        let mut expected = vec![0.0f32; 1024];
        let (mut sin, mut cos) = (vec![0.0f32; 1024], vec![0.0f32; 1024]);
        for step in 0..8 {
            advance_angles(&mut phi, &dtheta, &mut sin, &mut cos);
            for j in 0..1024 {
                expected[j] += dtheta[j];
                assert_eq!(phi[j], expected[j]);
                let (s, c) = expected[j].sin_cos();
                assert!(
                    (sin[j] - s).abs() < 2e-6,
                    "step {step} j {j}: {} vs {s}",
                    sin[j]
                );
                assert!(
                    (cos[j] - c).abs() < 2e-6,
                    "step {step} j {j}: {} vs {c}",
                    cos[j]
                );
            }
        }
        // 上限を超える角は libm と同じ値になる
        let mut phi = vec![9000.0f32, -9000.5, 1.0, 2.0];
        let dtheta = vec![0.0f32; 4];
        let (mut sin, mut cos) = (vec![0.0f32; 4], vec![0.0f32; 4]);
        advance_angles(&mut phi, &dtheta, &mut sin, &mut cos);
        for j in 0..4 {
            assert_eq!((sin[j], cos[j]), phi[j].sin_cos());
        }
        // 負の角
        let mut phi = vec![-1.0f32, -2.0, -3.0, -1000.5, -0.1];
        let dtheta = vec![0.0f32; 5];
        let (mut sin, mut cos) = (vec![0.0f32; 5], vec![0.0f32; 5]);
        advance_angles(&mut phi, &dtheta, &mut sin, &mut cos);
        for j in 0..5 {
            let (s, c) = phi[j].sin_cos();
            assert!(
                (sin[j] - s).abs() < 2e-6 && (cos[j] - c).abs() < 2e-6,
                "{}",
                phi[j]
            );
        }
    }

    #[test]
    fn 対の回転は素朴な計算と一致する() {
        let src: Vec<f32> = (0..22).map(|i| i as f32 * 0.3 - 3.0).collect();
        let bias: Vec<f32> = (0..22).map(|i| (i as f32).sin()).collect();
        let sin: Vec<f32> = (0..11).map(|j| (j as f32 * 0.7).sin()).collect();
        let cos: Vec<f32> = (0..11).map(|j| (j as f32 * 0.7).cos()).collect();
        let mut out = vec![0.0f32; 22];
        rotate_pairs(&src, 0.5, &bias, &sin, &cos, &mut out);
        let mut want = vec![0.0f32; 22];
        for j in 0..11 {
            rotate_pair(&src, 0.5, &bias, sin[j], cos[j], &mut want, j);
        }
        assert_eq!(out, want);
    }

    #[test]
    fn log_sum_exp_は_f64_の計算と一致する() {
        let row = samples();
        let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max) as f64;
        let want = max
            + row
                .iter()
                .map(|v| (f64::from(*v) - max).exp())
                .sum::<f64>()
                .ln();
        assert_rel(log_sum_exp(&row), want as f32, 1e-6);
        // 4 の倍数でない長さも扱う
        assert_rel(
            log_sum_exp(&row[..7]),
            {
                let m = row[..7].iter().copied().fold(f32::NEG_INFINITY, f32::max) as f64;
                (m + row[..7]
                    .iter()
                    .map(|v| (f64::from(*v) - m).exp())
                    .sum::<f64>()
                    .ln()) as f32
            },
            1e-6,
        );
    }
}
