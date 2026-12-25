//! AVX2-ядра для точечных коррекций: 8 точек за проход, та же арифметика и порядок
//! операций, что в скалярных `adjust_fast` / `adjust_fx` (результат совпадает бит в бит).
//! На платформах без AVX2 модуль пуст, вызывающие остаются на скалярном пути.

#![cfg(target_arch = "x86_64")]

use crate::adjust::{ColorBalance, CmykScreen, Stop};
use crate::adjust_fx::{CmykHot, HalftoneHot};
use crate::curves::{CurveLuts, LUT_LEN};
use crate::filters::HueSaturation;
use crate::pixel::ONE;
use std::arch::x86_64::*;

const INV_ONE: f32 = 1.0 / ONE as f32;

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn load_soa(p: *const f32) -> (__m256, __m256, __m256, __m256) {
    let v0 = _mm256_loadu_ps(p);
    let v1 = _mm256_loadu_ps(p.add(8));
    let v2 = _mm256_loadu_ps(p.add(16));
    let v3 = _mm256_loadu_ps(p.add(24));
    let t0 = _mm256_unpacklo_ps(v0, v1);
    let t1 = _mm256_unpackhi_ps(v0, v1);
    let t2 = _mm256_unpacklo_ps(v2, v3);
    let t3 = _mm256_unpackhi_ps(v2, v3);
    let idx = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
    let r = _mm256_permutevar8x32_ps(_mm256_shuffle_ps(t0, t2, 0x44), idx);
    let g = _mm256_permutevar8x32_ps(_mm256_shuffle_ps(t0, t2, 0xEE), idx);
    let b = _mm256_permutevar8x32_ps(_mm256_shuffle_ps(t1, t3, 0x44), idx);
    let a = _mm256_permutevar8x32_ps(_mm256_shuffle_ps(t1, t3, 0xEE), idx);
    (r, g, b, a)
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn store_soa(p: *mut f32, r: __m256, g: __m256, b: __m256, a: __m256) {
    let t0 = _mm256_unpacklo_ps(r, g);
    let t1 = _mm256_unpackhi_ps(r, g);
    let t2 = _mm256_unpacklo_ps(b, a);
    let t3 = _mm256_unpackhi_ps(b, a);
    let a44 = _mm256_shuffle_ps(t0, t2, 0x44);
    let aee = _mm256_shuffle_ps(t0, t2, 0xEE);
    let b44 = _mm256_shuffle_ps(t1, t3, 0x44);
    let bee = _mm256_shuffle_ps(t1, t3, 0xEE);
    let v0 = _mm256_permute2f128_ps(a44, aee, 0x20);
    let v1 = _mm256_permute2f128_ps(b44, bee, 0x20);
    let v2 = _mm256_permute2f128_ps(a44, aee, 0x31);
    let v3 = _mm256_permute2f128_ps(b44, bee, 0x31);
    _mm256_storeu_ps(p, v0);
    _mm256_storeu_ps(p.add(8), v1);
    _mm256_storeu_ps(p.add(16), v2);
    _mm256_storeu_ps(p.add(24), v3);
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn clamp01(v: __m256) -> __m256 {
    _mm256_min_ps(_mm256_max_ps(v, _mm256_setzero_ps()), _mm256_set1_ps(1.0))
}

/// 8 точек: прямая составляющая (q/a) и исходная альфа; `live` — непрозрачные по 15-бит
/// альфе, `active` — исходная альфа > 0 (иначе точка не трогается).
struct Px8 {
    r: __m256,
    g: __m256,
    b: __m256,
    aq: __m256,
    ar: __m256,
    ag: __m256,
    ab: __m256,
    aa: __m256,
    active: __m256,
    live: __m256,
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn load_px8(p: *const f32, mul_inv: bool) -> Px8 {
    let (r, g, b, a) = load_soa(p);
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let k = _mm256_set1_ps(ONE as f32);
    let half = _mm256_set1_ps(0.5);
    let q = |v: __m256| -> __m256i {
        let c = _mm256_min_ps(_mm256_max_ps(v, zero), one);
        let x = _mm256_add_ps(_mm256_mul_ps(c, k), half);
        _mm256_cvttps_epi32(x)
    };
    let ai = q(a);
    let ar_i = _mm256_min_epi32(q(r), ai);
    let ag_i = _mm256_min_epi32(q(g), ai);
    let ab_i = _mm256_min_epi32(q(b), ai);
    let aq = _mm256_cvtepi32_ps(ai);
    let live_i = _mm256_cmpgt_epi32(ai, _mm256_setzero_si256());
    let live = _mm256_castsi256_ps(live_i);
    let active = _mm256_cmp_ps(a, zero, _CMP_GT_OQ);
    let inv = if mul_inv {
        let safe = _mm256_blendv_ps(aq, one, _mm256_cmp_ps(aq, zero, _CMP_EQ_OQ));
        _mm256_div_ps(one, safe)
    } else {
        zero
    };
    let div = |v: __m256i| -> __m256 {
        let qf = _mm256_cvtepi32_ps(v);
        let d = if mul_inv {
            _mm256_mul_ps(qf, inv)
        } else {
            let safe = _mm256_blendv_ps(aq, one, _mm256_cmp_ps(aq, zero, _CMP_EQ_OQ));
            _mm256_div_ps(qf, safe)
        };
        _mm256_and_ps(d, live)
    };
    Px8 {
        r: div(ar_i),
        g: div(ag_i),
        b: div(ab_i),
        aq,
        ar: r,
        ag: g,
        ab: b,
        aa: a,
        active,
        live,
    }
}

/// Упаковка прямых цветов назад в буфер: `round(clamp(c)*aq) / ONE`, исходная альфа
/// сохраняется; точки с исходной альфой <= 0 остаются как были.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn store_px8(p: *mut f32, px: &Px8, r: __m256, g: __m256, b: __m256) {
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let half = _mm256_set1_ps(0.5);
    let pk = |v: __m256| -> __m256 {
        let c = _mm256_min_ps(_mm256_max_ps(v, zero), one);
        let x = _mm256_add_ps(_mm256_mul_ps(c, px.aq), half);
        let qi = _mm256_cvttps_epi32(x);
        _mm256_mul_ps(_mm256_cvtepi32_ps(qi), _mm256_set1_ps(INV_ONE))
    };
    let ro = _mm256_blendv_ps(px.ar, pk(r), px.active);
    let go = _mm256_blendv_ps(px.ag, pk(g), px.active);
    let bo = _mm256_blendv_ps(px.ab, pk(b), px.active);
    // blendv выбирает второй аргумент по знаку маски; active > 0 => берём обработанное.
    store_soa(p, ro, go, bo, px.aa);
}

/// 8 точек CMYK-сетки; xs/ys — координаты центра точки (`x + 0.5`, `y + 0.5`).
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn cmyk8(px: &Px8, xs: __m256, ys: __m256, h: &CmykHot) -> (__m256, __m256, __m256) {
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let r = px.r;
    let g = px.g;
    let b = px.b;
    let cmy0 = _mm256_sub_ps(one, r);
    let cmy1 = _mm256_sub_ps(one, g);
    let cmy2 = _mm256_sub_ps(one, b);
    let k = _mm256_min_ps(_mm256_min_ps(cmy0, cmy1), cmy2);
    let denom = _mm256_max_ps(_mm256_sub_ps(one, k), _mm256_set1_ps(1e-4));
    let inv_denom = _mm256_div_ps(one, denom);
    let ink_amt_v = |ink: __m256, amount: f32| -> __m256 {
        let base = clamp01(ink);
        if amount >= 0.0 {
            let a = _mm256_set1_ps(amount);
            // base + (1 - base) * (amount * (1 - base * 0.35))
            let inner = _mm256_mul_ps(a, _mm256_sub_ps(one, _mm256_mul_ps(base, _mm256_set1_ps(0.35))));
            _mm256_add_ps(base, _mm256_mul_ps(_mm256_sub_ps(one, base), inner))
        } else {
            let a = _mm256_set1_ps(1.0 + amount);
            _mm256_mul_ps(base, a)
        }
    };
    let cmy_only = [
        ink_amt_v(_mm256_mul_ps(_mm256_sub_ps(cmy0, k), inv_denom), h.amount[0]),
        ink_amt_v(_mm256_mul_ps(_mm256_sub_ps(cmy1, k), inv_denom), h.amount[1]),
        ink_amt_v(_mm256_mul_ps(_mm256_sub_ps(cmy2, k), inv_denom), h.amount[2]),
    ];
    let k = ink_amt_v(k, h.amount[3]);
    let c = cmyk_dot8(
        _mm256_sub_ps(xs, one),
        _mm256_sub_ps(ys, one),
        h.sin[0],
        h.cos[0],
        h.inv_cell,
        cmy_only[0],
    );
    let m = cmyk_dot8(
        _mm256_add_ps(xs, one),
        _mm256_sub_ps(ys, one),
        h.sin[1],
        h.cos[1],
        h.inv_cell,
        cmy_only[1],
    );
    let y_ink = cmyk_dot8(
        _mm256_sub_ps(xs, one),
        _mm256_add_ps(ys, one),
        h.sin[2],
        h.cos[2],
        h.inv_cell,
        cmy_only[2],
    );
    let black = cmyk_dot8(
        _mm256_add_ps(xs, one),
        _mm256_add_ps(ys, one),
        h.sin[3],
        h.cos[3],
        h.inv_cell_b,
        k,
    );
    let bk = _mm256_sub_ps(one, _mm256_mul_ps(black, _mm256_set1_ps(0.94)));
    let p0 = _mm256_mul_ps(_mm256_sub_ps(one, _mm256_mul_ps(c, _mm256_set1_ps(0.92))), bk);
    let p1 = _mm256_mul_ps(_mm256_sub_ps(one, _mm256_mul_ps(m, _mm256_set1_ps(0.90))), bk);
    let p2 = _mm256_mul_ps(_mm256_sub_ps(one, _mm256_mul_ps(y_ink, _mm256_set1_ps(0.86))), bk);
    let c86 = _mm256_set1_ps(0.86);
    let mix = |rgb: __m256, paper: __m256| -> __m256 {
        // paper и результат — выпуклые комбинации значений из [0,1] (зажим не меняет бит).
        _mm256_add_ps(rgb, _mm256_mul_ps(_mm256_sub_ps(paper, rgb), c86))
    };
    (mix(r, p0), mix(g, p1), mix(b, p2))
}


#[inline]
#[target_feature(enable = "avx2")]
unsafe fn cmyk_dot8(x: __m256, y: __m256, sin: f32, cos: f32, cell: f32, ink: __m256) -> __m256 {
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let ink = clamp01(ink);
    let s = _mm256_set1_ps(sin);
    let c = _mm256_set1_ps(cos);
    let rx = _mm256_sub_ps(_mm256_mul_ps(x, c), _mm256_mul_ps(y, s));
    let ry = _mm256_add_ps(_mm256_mul_ps(x, s), _mm256_mul_ps(y, c));
    let cv = _mm256_set1_ps(cell);
    let qx = _mm256_mul_ps(rx, cv);
    let qy = _mm256_mul_ps(ry, cv);
    let cx = _mm256_sub_ps(_mm256_sub_ps(qx, _mm256_floor_ps(qx)), _mm256_set1_ps(0.5));
    let cy = _mm256_sub_ps(_mm256_sub_ps(qy, _mm256_floor_ps(qy)), _mm256_set1_ps(0.5));
    let radius = _mm256_mul_ps(_mm256_sqrt_ps(ink), _mm256_set1_ps(0.62));
    let dist = _mm256_sqrt_ps(_mm256_add_ps(_mm256_mul_ps(cx, cx), _mm256_mul_ps(cy, cy)));
    let edge = _mm256_add_ps(radius, _mm256_set1_ps(0.055));
    let t = _mm256_mul_ps(
        _mm256_sub_ps(dist, radius),
        _mm256_set1_ps(1.0 / 0.055),
    );
    let t2 = _mm256_mul_ps(t, t);
    let smooth = _mm256_sub_ps(
        one,
        _mm256_mul_ps(t2, _mm256_sub_ps(_mm256_set1_ps(3.0), _mm256_mul_ps(_mm256_set1_ps(2.0), t))),
    );
    let ge_edge = _mm256_cmp_ps(dist, edge, _CMP_GE_OQ);
    let le_rad = _mm256_cmp_ps(dist, radius, _CMP_LE_OQ);
    let dead = _mm256_cmp_ps(ink, zero, _CMP_LE_OQ);
    let mut out = _mm256_blendv_ps(smooth, zero, ge_edge);
    out = _mm256_blendv_ps(out, one, le_rad);
    _mm256_blendv_ps(out, zero, dead)
}

/// CMYK-сетка для целой плитки 64×64; `false` — размер не плиточный (вызывает скаляр).
pub(crate) fn cmyk_tile_avx2(buf: &mut [[f32; 4]], x0: i32, y0: i32, p: &CmykScreen) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    let hot = CmykHot::new(p);
    unsafe {
        cmyk_tile_avx2_impl(buf.as_mut_ptr(), x0, y0, &hot);
    }
    true
}

#[target_feature(enable = "avx2")]
unsafe fn cmyk_tile_avx2_impl(buf: *mut [f32; 4], x0: i32, y0: i32, hot: &CmykHot) {
    const TILE: usize = 64;
    // Координаты столбцов постоянны по плитке: готовим один раз, дальше только загрузка.
    let mut xa = [0.0f32; TILE];
    for (k, slot) in xa.iter_mut().enumerate() {
        *slot = (x0 + k as i32) as f32 + 0.5;
    }
    for row in 0..TILE {
        let y = y0 + row as i32;
        let ys = _mm256_set1_ps(y as f32 + 0.5);
        // Две независимые восьмёрки разом: длинные цепочки sqrt/div двух точек перекрываются.
        for col in (0..TILE).step_by(16) {
            let p0 = buf.add(row * TILE + col) as *mut f32;
            let p1 = buf.add(row * TILE + col + 8) as *mut f32;
            let px0 = load_px8(p0, false);
            let px1 = load_px8(p1, false);
            let xs0 = _mm256_loadu_ps(xa.as_ptr().add(col));
            let xs1 = _mm256_loadu_ps(xa.as_ptr().add(col + 8));
            let (r0, g0, b0) = cmyk8(&px0, xs0, ys, hot);
            let (r1, g1, b1) = cmyk8(&px1, xs1, ys, hot);
            store_px8(p0, &px0, r0, g0, b0);
            store_px8(p1, &px1, r1, g1, b1);
        }
    }
}

// ------------------------------- Halftone -------------------------------

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn cell_noise8(x: __m256i, y: __m256i) -> __m256 {
    let mut h = _mm256_xor_si256(
        _mm256_xor_si256(
            _mm256_mullo_epi32(x, _mm256_set1_epi32(0x8da6_b343u32 as i32)),
            _mm256_mullo_epi32(y, _mm256_set1_epi32(0xd816_3841u32 as i32)),
        ),
        _mm256_set1_epi32(0x9e37_79b9u32 as i32),
    );
    h = _mm256_xor_si256(h, _mm256_srli_epi32(h, 15));
    h = _mm256_mullo_epi32(h, _mm256_set1_epi32(0x2c1b_3c6du32 as i32));
    h = _mm256_xor_si256(h, _mm256_srli_epi32(h, 12));
    let m = _mm256_and_si256(h, _mm256_set1_epi32(0xffff));
    _mm256_mul_ps(_mm256_cvtepi32_ps(m), _mm256_set1_ps(1.0 / 65536.0))
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn halftone_dot8(tone: __m256, xs: __m256, ys: __m256, h: &HalftoneHot) -> __m256 {
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let period = _mm256_set1_ps(h.period);
    let sc = _mm256_set1_ps(h.cos);
    let ss = _mm256_set1_ps(h.sin);
    let u = _mm256_add_ps(_mm256_mul_ps(xs, sc), _mm256_mul_ps(ys, ss));
    let v = _mm256_sub_ps(_mm256_mul_ps(ys, sc), _mm256_mul_ps(xs, ss));
    let ip = _mm256_set1_ps(h.inv_period);
    let iu = _mm256_floor_ps(_mm256_mul_ps(u, ip));
    let iv = _mm256_floor_ps(_mm256_mul_ps(v, ip));
    let fu = _mm256_sub_ps(u, _mm256_mul_ps(iu, period));
    let fv = _mm256_sub_ps(v, _mm256_mul_ps(iv, period));
    let (ox, oy) = if h.jitter > 0.0 {
        let cx = _mm256_cvttps_epi32(iu);
        let cy = _mm256_cvttps_epi32(iv);
        let n1 = cell_noise8(cx, cy);
        let n2 = cell_noise8(
            _mm256_add_epi32(cx, _mm256_set1_epi32(7919)),
            _mm256_add_epi32(cy, _mm256_set1_epi32(104_729)),
        );
        let half = _mm256_set1_ps(0.5);
        let jit = _mm256_set1_ps(h.jitter);
        let ox = _mm256_mul_ps(_mm256_mul_ps(_mm256_sub_ps(n1, half), jit), period);
        let oy = _mm256_mul_ps(_mm256_mul_ps(_mm256_sub_ps(n2, half), jit), period);
        (ox, oy)
    } else {
        (zero, zero)
    };
    let hp = _mm256_set1_ps(0.5 * h.period);
    let dx = _mm256_sub_ps(_mm256_sub_ps(fu, hp), ox);
    let dy = _mm256_sub_ps(_mm256_sub_ps(fv, hp), oy);
    let mut t = _mm256_add_ps(
        _mm256_add_ps(
            _mm256_mul_ps(_mm256_sub_ps(tone, _mm256_set1_ps(0.5)), _mm256_set1_ps(1.0 + h.contrast)),
            _mm256_set1_ps(0.5),
        ),
        _mm256_set1_ps(h.brightness),
    );
    t = clamp01(t);
    let ge = _mm256_cmp_ps(t, _mm256_set1_ps(1.0 - h.white), _CMP_GE_OQ);
    let le = _mm256_andnot_ps(ge, _mm256_cmp_ps(t, _mm256_set1_ps(h.black), _CMP_LE_OQ));
    t = _mm256_blendv_ps(t, one, ge);
    t = _mm256_blendv_ps(t, zero, le);
    let area = clamp01(_mm256_mul_ps(_mm256_sub_ps(one, t), _mm256_set1_ps(h.gain)));
    let ax = _mm256_andnot_ps(_mm256_set1_ps(-0.0), dx);
    let ay = _mm256_andnot_ps(_mm256_set1_ps(-0.0), dy);
    let area4 = _mm256_max_ps(area, _mm256_set1_ps(1e-4));
    let pi = _mm256_set1_ps(std::f32::consts::PI);
    use crate::adjust::HalftoneShape;
    let sd = match h.shape {
        HalftoneShape::Round => {
            let a = _mm256_sqrt_ps(_mm256_div_ps(area4, pi));
            _mm256_sub_ps(
                _mm256_sqrt_ps(_mm256_add_ps(_mm256_mul_ps(dx, dx), _mm256_mul_ps(dy, dy))),
                _mm256_mul_ps(period, a),
            )
        }
        HalftoneShape::Diamond => {
            let a = _mm256_sqrt_ps(_mm256_mul_ps(area4, _mm256_set1_ps(0.5)));
            let d = _mm256_sub_ps(
                _mm256_add_ps(ax, ay),
                _mm256_mul_ps(period, a),
            );
            _mm256_mul_ps(d, _mm256_set1_ps(0.707_106_78f32))
        }
        HalftoneShape::Ellipse => {
            let r = _mm256_mul_ps(period, _mm256_sqrt_ps(_mm256_div_ps(area4, pi)));
            let a = _mm256_mul_ps(r, _mm256_set1_ps(1.4));
            let b = _mm256_mul_ps(r, _mm256_set1_ps(0.7));
            let x = _mm256_div_ps(_mm256_mul_ps(dx, dx), _mm256_mul_ps(a, a));
            let y = _mm256_div_ps(_mm256_mul_ps(dy, dy), _mm256_mul_ps(b, b));
            _mm256_mul_ps(_mm256_sub_ps(_mm256_sqrt_ps(_mm256_add_ps(x, y)), one), b)
        }
        HalftoneShape::Square => {
            let a = _mm256_mul_ps(_mm256_mul_ps(period, _mm256_sqrt_ps(area4)), _mm256_set1_ps(0.5));
            _mm256_sub_ps(_mm256_max_ps(ax, ay), a)
        }
        HalftoneShape::Cross => {
            let a = _mm256_sub_ps(one, _mm256_sqrt_ps(_mm256_sub_ps(one, area4)));
            let d = _mm256_mul_ps(_mm256_mul_ps(period, a), _mm256_set1_ps(0.5));
            _mm256_sub_ps(_mm256_min_ps(ax, ay), d)
        }
        HalftoneShape::Line => {
            let d = _mm256_mul_ps(_mm256_mul_ps(period, area4), _mm256_set1_ps(0.5));
            _mm256_sub_ps(ay, d)
        }
    };
    let small = _mm256_min_ps(clamp01(_mm256_sub_ps(_mm256_set1_ps(0.5), sd)), _mm256_mul_ps(area, _mm256_set1_ps(h.cell_area)));
    let paper = _mm256_sub_ps(one, area);
    let r = _mm256_mul_ps(period, _mm256_sqrt_ps(_mm256_div_ps(paper, pi)));
    let cx = _mm256_sub_ps(ax, hp);
    let cy = _mm256_sub_ps(ay, hp);
    let hole = _mm256_min_ps(
        clamp01(_mm256_sub_ps(
            _mm256_set1_ps(0.5),
            _mm256_sub_ps(_mm256_sqrt_ps(_mm256_add_ps(_mm256_mul_ps(cx, cx), _mm256_mul_ps(cy, cy))), r),
        )),
        _mm256_mul_ps(paper, _mm256_set1_ps(h.cell_area)),
    );
    let large = _mm256_sub_ps(one, hole);
    let m = _mm256_cmp_ps(area, _mm256_set1_ps(h.merge), _CMP_LE_OQ);
    _mm256_blendv_ps(large, small, m)
}

pub(crate) fn halftone_tile_avx2(buf: &mut [[f32; 4]], x0: i32, y0: i32, p: &crate::adjust::Halftone) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    let hot = HalftoneHot::new(p);
    unsafe {
        halftone_tile_avx2_impl(buf.as_mut_ptr(), x0, y0, &hot);
    }
    true
}

#[target_feature(enable = "avx2")]
unsafe fn halftone_tile_avx2_impl(buf: *mut [f32; 4], x0: i32, y0: i32, hot: &HalftoneHot) {
    const TILE: usize = 64;
    const WHITE_MIN: f32 = 252.0 / 255.0;
    let mut xr = [0.0f32; TILE];
    let mut xp = [0.0f32; TILE];
    for k in 0..TILE {
        let xf = (x0 + k as i32) as f32;
        xr[k] = xf;
        xp[k] = xf + 0.5;
    }
    for row in 0..TILE {
        let y = y0 + row as i32;
        let ys_raw = _mm256_set1_ps(y as f32);
        let ys_pos = _mm256_set1_ps(y as f32 + 0.5);
        let white = _mm256_set1_ps(WHITE_MIN);
        for col in (0..TILE).step_by(16) {
            let p0 = buf.add(row * TILE + col) as *mut f32;
            let p1 = buf.add(row * TILE + col + 8) as *mut f32;
            let px0 = load_px8(p0, false);
            let px1 = load_px8(p1, false);
            let xs_raw0 = _mm256_loadu_ps(xr.as_ptr().add(col));
            let xs_pos0 = _mm256_loadu_ps(xp.as_ptr().add(col));
            let xs_raw1 = _mm256_loadu_ps(xr.as_ptr().add(col + 8));
            let xs_pos1 = _mm256_loadu_ps(xp.as_ptr().add(col + 8));
            let proc0 = process_hot(hot, &px0, xs_raw0, ys_raw, xs_pos0, ys_pos);
            let proc1 = process_hot(hot, &px1, xs_raw1, ys_raw, xs_pos1, ys_pos);
            let pick = |px: &Px8, proc: (__m256, __m256, __m256)| -> (__m256, __m256, __m256) {
                if hot.preserve_white {
                    let m = _mm256_and_ps(
                        _mm256_and_ps(_mm256_cmp_ps(px.r, white, _CMP_GE_OQ), _mm256_cmp_ps(px.g, white, _CMP_GE_OQ)),
                        _mm256_cmp_ps(px.b, white, _CMP_GE_OQ),
                    );
                    (
                        _mm256_blendv_ps(proc.0, px.r, m),
                        _mm256_blendv_ps(proc.1, px.g, m),
                        _mm256_blendv_ps(proc.2, px.b, m),
                    )
                } else {
                    proc
                }
            };
            let (r0, g0, b0) = pick(&px0, proc0);
            let (r1, g1, b1) = pick(&px1, proc1);
            store_px8(p0, &px0, r0, g0, b0);
            store_px8(p1, &px1, r1, g1, b1);
        }
    }
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn process_hot(
    hot: &HalftoneHot,
    px: &Px8,
    xs_raw: __m256,
    ys_raw: __m256,
    xs_pos: __m256,
    ys_pos: __m256,
) -> (__m256, __m256, __m256) {
    if hot.color {
        let one = _mm256_set1_ps(1.0);
        let s1c = _mm256_set1_ps(1.0 + hot.contrast);
        let half = _mm256_set1_ps(0.5);
        let bright = _mm256_set1_ps(hot.brightness);
        let tone = |v: __m256| -> __m256 {
            let x = _mm256_add_ps(
                _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(clamp01(v), half), s1c), half),
                bright,
            );
            let _ = one;
            clamp01(x)
        };
        let tr = tone(px.r);
        let tg = tone(px.g);
        let tb = tone(px.b);
        let p2 = Px8 { r: tr, g: tg, b: tb, ..*px };
        cmyk8(&p2, xs_pos, ys_pos, &hot.cmyk)
    } else {
        let cl0 = clamp01(px.r);
        let cl1 = clamp01(px.g);
        let cl2 = clamp01(px.b);
        let tone = _mm256_add_ps(
            _mm256_add_ps(_mm256_mul_ps(cl0, _mm256_set1_ps(0.3)), _mm256_mul_ps(cl1, _mm256_set1_ps(0.59))),
            _mm256_mul_ps(cl2, _mm256_set1_ps(0.11)),
        );
        let d = halftone_dot8(tone, xs_raw, ys_raw, hot);
        let v = _mm256_sub_ps(_mm256_set1_ps(1.0), d);
        (v, v, v)
    }
}

// --------------------------- Hue / Saturation ---------------------------

const HS_SECTORS: [[(f32, f32); 3]; 6] = [
    [(0.0, 0.0), (-1.0, 1.0), (-1.0, 0.0)],
    [(0.0, -1.0), (0.0, 0.0), (-1.0, 0.0)],
    [(-1.0, 0.0), (0.0, 0.0), (-1.0, 1.0)],
    [(-1.0, 0.0), (0.0, -1.0), (0.0, 0.0)],
    [(-1.0, 1.0), (-1.0, 0.0), (0.0, 0.0)],
    [(0.0, 0.0), (-1.0, 0.0), (0.0, -1.0)],
];

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn from_hue8(h: __m256, chroma: __m256, max: __m256) -> (__m256, __m256, __m256) {
    let s = _mm256_min_epi32(_mm256_cvttps_epi32(h), _mm256_set1_epi32(5));
    let sf = _mm256_cvtepi32_ps(s);
    let f = _mm256_mul_ps(_mm256_sub_ps(h, sf), chroma);
    let base = _mm256_sub_ps(max, chroma);
    let bit = |x: __m256i| -> __m256 { _mm256_castsi256_ps(x) };
    let ge = |k: i32| bit(_mm256_cmpgt_epi32(s, _mm256_set1_epi32(k - 1)));
    let eq = |k: i32| bit(_mm256_cmpeq_epi32(s, _mm256_set1_epi32(k)));
    let ge2 = ge(2);
    let ge3 = ge(3);
    let ge4 = ge(4);
    let eq0 = eq(0);
    let eq1 = eq(1);
    let eq2 = eq(2);
    let eq3 = eq(3);
    let eq4 = eq(4);
    let eq5 = eq(5);
    // r: [0..1,max], [2..4,base], [5,max]; сдвиги: s1 −f, s4 +f
    let r_base = _mm256_andnot_ps(eq5, ge2);
    let mut r = _mm256_blendv_ps(max, base, r_base);
    r = _mm256_blendv_ps(r, _mm256_sub_ps(r, f), eq1);
    r = _mm256_blendv_ps(r, _mm256_add_ps(r, f), eq4);
    // g: [0,4,5 → base], [1,2,3 → max]; сдвиги: s0 +f, s3 −f
    let g_base = _mm256_or_ps(eq0, ge4);
    let mut g = _mm256_blendv_ps(max, base, g_base);
    g = _mm256_blendv_ps(g, _mm256_add_ps(g, f), eq0);
    g = _mm256_blendv_ps(g, _mm256_sub_ps(g, f), eq3);
    // b: [0..2 → base], [3..5 → max]; сдвиги: s2 +f, s5 −f
    let mut b = _mm256_blendv_ps(base, max, ge3);
    b = _mm256_blendv_ps(b, _mm256_add_ps(b, f), eq2);
    b = _mm256_blendv_ps(b, _mm256_sub_ps(b, f), eq5);
    // Зажим делает store_px8 — здесь возвращаем сырые значения.
    (r, g, b)
}

/// `from_hue_f32` с постоянным сектором (colorize): все точки идут по одному сектору.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn from_hue8_const(h_const: f32, chroma: __m256, max: __m256) -> (__m256, __m256, __m256) {
    let s = (h_const as usize).min(5);
    let f = _mm256_mul_ps(_mm256_set1_ps(h_const - s as f32), chroma);
    let sec = HS_SECTORS[s];
    let mut out = [_mm256_setzero_ps(); 3];
    for vc in 0..3 {
        let mut term = max;
        if sec[vc].0 != 0.0 {
            term = _mm256_add_ps(term, _mm256_mul_ps(_mm256_set1_ps(sec[vc].0), chroma));
        }
        if sec[vc].1 != 0.0 {
            term = _mm256_add_ps(term, _mm256_mul_ps(_mm256_set1_ps(sec[vc].1), f));
        }
        out[vc] = term;
    }
    (out[0], out[1], out[2])
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn hue_sat8<const COLOR: bool, const LPOS: bool, const SPOS: bool>(
    r: __m256,
    g: __m256,
    b: __m256,
    hue_shift: f32,
    s: f32,
    l: f32,
    one_minus_l: f32,
    two_l: f32,
    h_color: f32,
    one_minus_g3: f32,
) -> (__m256, __m256, __m256) {
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    // imax: 0 если r>=g && r>=b, иначе 1 если g>=b, иначе 2.
    let r_ge_g = _mm256_cmp_ps(r, g, _CMP_GE_OQ);
    let r_ge_b = _mm256_cmp_ps(r, b, _CMP_GE_OQ);
    let g_ge_b = _mm256_cmp_ps(g, b, _CMP_GE_OQ);
    let is0 = _mm256_and_ps(r_ge_g, r_ge_b);
    let is1 = _mm256_andnot_ps(is0, g_ge_b);
    let max = _mm256_max_ps(_mm256_max_ps(r, g), b);
    let min = _mm256_min_ps(_mm256_min_ps(r, g), b);
    let mut chroma = _mm256_sub_ps(max, min);
    let mut sum = _mm256_add_ps(max, min);
    // n[imax+1] - n[imax+2]: imax0 => g-b, imax1 => b-r, imax2 => r-g
    let num = _mm256_blendv_ps(
        _mm256_blendv_ps(_mm256_sub_ps(r, g), _mm256_sub_ps(b, r), is1),
        _mm256_sub_ps(g, b),
        is0,
    );
    let base_add = _mm256_blendv_ps(
        _mm256_blendv_ps(_mm256_set1_ps(4.0), _mm256_set1_ps(2.0), is1),
        zero,
        is0,
    );
    let chroma_pos = _mm256_cmp_ps(chroma, zero, _CMP_GT_OQ);
    let hue_raw = _mm256_add_ps(_mm256_div_ps(num, _mm256_blendv_ps(chroma, one, _mm256_cmp_ps(chroma, zero, _CMP_EQ_OQ))), base_add);
    let mut hh = _mm256_blendv_ps(zero, hue_raw, chroma_pos);
    let h_shift = _mm256_set1_ps(hue_shift);
    hh = _mm256_add_ps(hh, h_shift);
    hh = _mm256_blendv_ps(hh, _mm256_add_ps(hh, _mm256_set1_ps(6.0)), _mm256_cmp_ps(hh, zero, _CMP_LT_OQ));
    hh = _mm256_blendv_ps(hh, _mm256_sub_ps(hh, _mm256_set1_ps(6.0)), _mm256_cmp_ps(hh, _mm256_set1_ps(6.0), _CMP_GE_OQ));
    if COLOR {
        let sat0 = (s + 1.0) * 0.5;
        let mut mid = _mm256_mul_ps(sum, _mm256_set1_ps(0.5));
        if LPOS {
            let lv = _mm256_set1_ps(l);
            mid = _mm256_add_ps(mid, _mm256_mul_ps(_mm256_sub_ps(one, mid), lv));
        } else {
            mid = _mm256_add_ps(mid, _mm256_mul_ps(mid, _mm256_set1_ps(l)));
        }
        let mid_ge = _mm256_cmp_ps(mid, _mm256_set1_ps(0.5), _CMP_GE_OQ);
        let sv = _mm256_set1_ps(sat0);
        let hi_ge = _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(one, sv), mid), sv);
        let lo_ge = _mm256_sub_ps(_mm256_mul_ps(mid, _mm256_set1_ps(2.0)), hi_ge);
        let lo_lt = _mm256_mul_ps(_mm256_sub_ps(one, sv), mid);
        let hi_lt = _mm256_sub_ps(_mm256_mul_ps(mid, _mm256_set1_ps(2.0)), lo_lt);
        let hi = _mm256_blendv_ps(hi_lt, hi_ge, mid_ge);
        let lo = _mm256_blendv_ps(lo_lt, lo_ge, mid_ge);
        let sat = _mm256_sub_ps(hi, lo);
        return from_hue8_const(h_color, sat, hi);
    }
    if LPOS {
        // sum + (2 − sum)·l = sum·(1−l) + 2l; chroma − chroma·l = chroma·(1−l)
        sum = _mm256_add_ps(_mm256_mul_ps(sum, _mm256_set1_ps(one_minus_l)), _mm256_set1_ps(two_l));
        chroma = _mm256_mul_ps(chroma, _mm256_set1_ps(one_minus_l));
    } else {
        let lv = _mm256_set1_ps(l);
        sum = _mm256_add_ps(sum, _mm256_mul_ps(sum, lv));
        chroma = _mm256_add_ps(chroma, _mm256_mul_ps(chroma, lv));
    }
    if SPOS {
        let sv = _mm256_set1_ps(s);
        let lim = _mm256_blendv_ps(sum, _mm256_sub_ps(_mm256_set1_ps(2.0), sum), _mm256_cmp_ps(sum, one, _CMP_GE_OQ));
        let u = _mm256_sub_ps(one, chroma);
        let u2 = _mm256_mul_ps(u, u);
        let w = _mm256_mul_ps(u2, u2);
        let m_ = _mm256_mul_ps(w, _mm256_set1_ps(1.2));
        let mut t = _mm256_mul_ps(
            _mm256_mul_ps(_mm256_add_ps(m_, one), sv),
            _mm256_sub_ps(one, w),
        );
        t = _mm256_min_ps(t, one);
        let kk = _mm256_min_ps(_mm256_mul_ps(chroma, _mm256_set1_ps(128.0)), one);
        let scale = _mm256_add_ps(
            _mm256_mul_ps(_mm256_sub_ps(t, sv), _mm256_set1_ps(one_minus_g3)),
            sv,
        );
        let delta = _mm256_mul_ps(_mm256_mul_ps(scale, kk), _mm256_sub_ps(lim, chroma));
        chroma = _mm256_add_ps(chroma, delta);
    } else {
        chroma = _mm256_add_ps(chroma, _mm256_mul_ps(chroma, _mm256_set1_ps(s)));
    }
    let max2 = _mm256_mul_ps(_mm256_add_ps(chroma, sum), _mm256_set1_ps(0.5));
    from_hue8(hh, chroma, max2)
}

pub(crate) fn hue_sat_tile_avx2(buf: &mut [[f32; 4]], h: &HueSaturation) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    unsafe {
        hue_sat_tile_avx2_impl(buf.as_mut_ptr(), h);
    }
    true
}

#[target_feature(enable = "avx2")]
unsafe fn hue_sat_tile_avx2_loop<const COLOR: bool, const LPOS: bool, const SPOS: bool>(
    buf: *mut [f32; 4],
    hue_shift: f32,
    s: f32,
    l: f32,
    h_color: f32,
    one_minus_g3: f32,
) {
    const TILE: usize = 64;
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let k_one = _mm256_set1_ps(ONE as f32);
    let half = _mm256_set1_ps(0.5);
    let inv_one = _mm256_set1_ps(INV_ONE);
    let one_minus_l = 1.0 - l;
    let two_l = 2.0 * l;
    for i in (0..TILE * TILE).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (rr, gg, bb, a) = load_soa(p);
        let active = _mm256_cmp_ps(a, zero, _CMP_GT_OQ);
        let safe_a = _mm256_blendv_ps(one, a, active);
        let inv_a = _mm256_div_ps(one, safe_a);
        let r = _mm256_mul_ps(rr, inv_a);
        let g = _mm256_mul_ps(gg, inv_a);
        let b = _mm256_mul_ps(bb, inv_a);
        let (ro, go, bo) = hue_sat8::<COLOR, LPOS, SPOS>(
            r,
            g,
            b,
            hue_shift,
            s,
            l,
            one_minus_l,
            two_l,
            h_color,
            one_minus_g3,
        );
        let aq = _mm256_mul_ps(a, k_one);
        let pack = |v: __m256| -> __m256 {
            let c = _mm256_min_ps(_mm256_max_ps(v, zero), one);
            let p = _mm256_mul_ps(c, aq);
            let qf = _mm256_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(p);
            _mm256_mul_ps(qf, inv_one)
        };
        let or = _mm256_blendv_ps(rr, pack(ro), active);
        let og = _mm256_blendv_ps(gg, pack(go), active);
        let ob = _mm256_blendv_ps(bb, pack(bo), active);
        store_soa(p, or, og, ob, a);
    }
}

#[target_feature(enable = "avx2")]
unsafe fn hue_sat_tile_avx2_impl(buf: *mut [f32; 4], h: &HueSaturation) {
    let hue_shift = h.hue as f32 / 60.0;
    let s = h.saturation as f32 * 0.01;
    let l = h.luminance as f32 * 0.01;
    let h_color = if h.colorize { (h.hue as f32 / 60.0).rem_euclid(6.0) } else { 0.0 };
    let gg = ((s - 0.8).max(0.0) * 5.0) as f32;
    let g3 = gg * gg * gg;
    let omg3 = 1.0 - g3;
    if h.colorize {
        if l >= 0.0 {
            if s >= 0.0 {
                hue_sat_tile_avx2_loop::<true, true, true>(buf, hue_shift, s, l, h_color, omg3);
            } else {
                hue_sat_tile_avx2_loop::<true, true, false>(buf, hue_shift, s, l, h_color, omg3);
            }
        } else if s >= 0.0 {
            hue_sat_tile_avx2_loop::<true, false, true>(buf, hue_shift, s, l, h_color, omg3);
        } else {
            hue_sat_tile_avx2_loop::<true, false, false>(buf, hue_shift, s, l, h_color, omg3);
        }
    } else if l >= 0.0 {
        if s >= 0.0 {
            hue_sat_tile_avx2_loop::<false, true, true>(buf, hue_shift, s, l, h_color, omg3);
        } else {
            hue_sat_tile_avx2_loop::<false, true, false>(buf, hue_shift, s, l, h_color, omg3);
        }
    } else if s >= 0.0 {
        hue_sat_tile_avx2_loop::<false, false, true>(buf, hue_shift, s, l, h_color, omg3);
    } else {
        hue_sat_tile_avx2_loop::<false, false, false>(buf, hue_shift, s, l, h_color, omg3);
    }
}

pub(crate) fn color_balance_tile_avx2(buf: &mut [[f32; 4]], cb: &ColorBalance) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    let zs = [cb.shadows.cyan_red as f32, cb.shadows.magenta_green as f32, cb.shadows.yellow_blue as f32];
    let zm = [cb.midtones.cyan_red as f32, cb.midtones.magenta_green as f32, cb.midtones.yellow_blue as f32];
    let zh = [cb.highlights.cyan_red as f32, cb.highlights.magenta_green as f32, cb.highlights.yellow_blue as f32];
    if zs.iter().chain(zm.iter()).chain(zh.iter()).all(|v| *v == 0.0) && !cb.preserve_luminosity {
        return true;
    }
    unsafe {
        if cb.preserve_luminosity {
            color_balance_tile_avx2_impl::<true>(buf.as_mut_ptr(), zs, zm, zh);
        } else {
            color_balance_tile_avx2_impl::<false>(buf.as_mut_ptr(), zs, zm, zh);
        }
    }
    true
}

#[target_feature(enable = "avx2")]
unsafe fn color_balance_tile_avx2_impl<const PRESERVE: bool>(buf: *mut [f32; 4], zs: [f32; 3], zm: [f32; 3], zh: [f32; 3]) {
    const TILE: usize = 64;
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let k005 = _mm256_set1_ps(0.005);
    let two = _mm256_set1_ps(2.0);
    let wr = _mm256_set1_ps(0.299);
    let wg = _mm256_set1_ps(0.587);
    let wb = _mm256_set1_ps(0.114);
    let eps = _mm256_set1_ps(1e-6);
    let k_one = _mm256_set1_ps(ONE as f32);
    let half = _mm256_set1_ps(0.5);
    let inv_one = _mm256_set1_ps(INV_ONE);
    let zsv = [0, 1, 2].map(|i| _mm256_set1_ps(zs[i]));
    let zmv = [0, 1, 2].map(|i| _mm256_set1_ps(zm[i]));
    let zhv = [0, 1, 2].map(|i| _mm256_set1_ps(zh[i]));
    for i in (0..TILE * TILE).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (rr, gg, bb, alpha) = load_soa(p);
        let active = _mm256_cmp_ps(alpha, zero, _CMP_GT_OQ);
        let safe_a = _mm256_blendv_ps(one, alpha, active);
        let inv_a = _mm256_div_ps(one, safe_a);
        let r = _mm256_mul_ps(rr, inv_a);
        let g = _mm256_mul_ps(gg, inv_a);
        let b = _mm256_mul_ps(bb, inv_a);
        let luma = _mm256_add_ps(_mm256_add_ps(_mm256_mul_ps(r, wr), _mm256_mul_ps(g, wg)), _mm256_mul_ps(b, wb));
        let l2x = _mm256_mul_ps(luma, two);
        let s = _mm256_max_ps(_mm256_sub_ps(one, l2x), zero);
        let hi = _mm256_max_ps(_mm256_sub_ps(l2x, one), zero);
        let m = _mm256_max_ps(_mm256_sub_ps(_mm256_sub_ps(one, s), hi), zero);
        let mut c = [r, g, b];
        for ch in 0..3 {
            let off = _mm256_mul_ps(
                _mm256_add_ps(
                    _mm256_add_ps(_mm256_mul_ps(zsv[ch], s), _mm256_mul_ps(zmv[ch], m)),
                    _mm256_mul_ps(zhv[ch], hi),
                ),
                k005,
            );
            c[ch] = clamp01(_mm256_add_ps(c[ch], off));
        }
        if PRESERVE {
            let l2 = _mm256_add_ps(_mm256_add_ps(_mm256_mul_ps(c[0], wr), _mm256_mul_ps(c[1], wg)), _mm256_mul_ps(c[2], wb));
            let nb = _mm256_max_ps(l2, eps);
            let k = _mm256_div_ps(luma, nb);
            for v in c.iter_mut() {
                *v = clamp01(_mm256_mul_ps(*v, k));
            }
        }
        let aq = _mm256_mul_ps(alpha, k_one);
        let orig = [rr, gg, bb];
        let mut out = [zero; 3];
        for ch in 0..3 {
            let qi = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(c[ch], aq), half));
            let qf = _mm256_mul_ps(_mm256_cvtepi32_ps(qi), inv_one);
            out[ch] = _mm256_blendv_ps(orig[ch], qf, active);
        }
        store_soa(p, out[0], out[1], out[2], alpha);
    }
}

// ---------------------- Простые точечные ядра ----------------------

pub(crate) fn invert_tile_avx2(buf: &mut [[f32; 4]]) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    unsafe { invert_tile_avx2_impl(buf.as_mut_ptr()) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn invert_tile_avx2_impl(buf: *mut [f32; 4]) {
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let k = _mm256_set1_ps(ONE as f32);
    let half = _mm256_set1_ps(0.5);
    let inv_one = _mm256_set1_ps(INV_ONE);
    for i in (0..4096).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (r, g, b, a) = load_soa(p);
        let q = |v: __m256| -> __m256i {
            let c = _mm256_min_ps(_mm256_max_ps(v, zero), one);
            _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(c, k), half))
        };
        let ai = q(a);
        let mr = _mm256_min_epi32(q(r), ai);
        let mg = _mm256_min_epi32(q(g), ai);
        let mb = _mm256_min_epi32(q(b), ai);
        let fr = _mm256_cvtepi32_ps(_mm256_sub_epi32(ai, mr));
        let fg = _mm256_cvtepi32_ps(_mm256_sub_epi32(ai, mg));
        let fb = _mm256_cvtepi32_ps(_mm256_sub_epi32(ai, mb));
        let ro = _mm256_mul_ps(fr, inv_one);
        let go = _mm256_mul_ps(fg, inv_one);
        let bo = _mm256_mul_ps(fb, inv_one);
        let active = _mm256_cmp_ps(a, zero, _CMP_GT_OQ);
        let out_r = _mm256_blendv_ps(r, ro, active);
        let out_g = _mm256_blendv_ps(g, go, active);
        let out_b = _mm256_blendv_ps(b, bo, active);
        store_soa(p, out_r, out_g, out_b, a);
    }
}

pub(crate) fn threshold_tile_avx2(buf: &mut [[f32; 4]], th: f32) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    unsafe { threshold_tile_avx2_impl(buf.as_mut_ptr(), th) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn threshold_tile_avx2_impl(buf: *mut [f32; 4], th: f32) {
    let zero = _mm256_setzero_ps();
    let zero_i = _mm256_setzero_si256();
    let one = _mm256_set1_ps(1.0);
    let t = _mm256_set1_ps(th);
    let k_one = _mm256_set1_ps(ONE as f32);
    let half = _mm256_set1_ps(0.5);
    let inv_one = _mm256_set1_ps(INV_ONE);
    let w255 = _mm256_set1_ps(255.0);
    let wr = _mm256_set1_ps(0.299);
    let wg = _mm256_set1_ps(0.587);
    let wb = _mm256_set1_ps(0.114);
    for i in (0..4096).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (r, g, b, a) = load_soa(p);
        let active = _mm256_cmp_ps(a, zero, _CMP_GT_OQ);
        let safe_a = _mm256_blendv_ps(one, a, active);
        let pre = _mm256_add_ps(
            _mm256_add_ps(_mm256_mul_ps(r, wr), _mm256_mul_ps(g, wg)),
            _mm256_mul_ps(b, wb),
        );
        let luma = _mm256_div_ps(pre, safe_a);
        let m = _mm256_cmp_ps(_mm256_mul_ps(luma, w255), t, _CMP_GE_OQ);
        let ai = _mm256_cvttps_epi32(_mm256_add_ps(
            _mm256_mul_ps(_mm256_min_ps(_mm256_max_ps(a, zero), one), k_one),
            half,
        ));
        let live = _mm256_cmpgt_epi32(ai, zero_i);
        let qi = _mm256_and_si256(_mm256_castps_si256(m), _mm256_and_si256(ai, live));
        let qf = _mm256_mul_ps(_mm256_cvtepi32_ps(qi), inv_one);
        let or = _mm256_blendv_ps(r, qf, active);
        let og = _mm256_blendv_ps(g, qf, active);
        let ob = _mm256_blendv_ps(b, qf, active);
        store_soa(p, or, og, ob, a);
    }
}

pub(crate) fn posterize_tile_avx2(buf: &mut [[f32; 4]], levels: f32) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    unsafe { posterize_tile_avx2_impl(buf.as_mut_ptr(), levels) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn posterize_tile_avx2_impl(buf: *mut [f32; 4], levels: f32) {
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let half = _mm256_set1_ps(0.5);
    let lv = _mm256_set1_ps(levels);
    let inv_lv = _mm256_set1_ps(1.0 / levels);
    let f = |c: __m256| -> __m256 {
        let k = _mm256_floor_ps(_mm256_add_ps(_mm256_mul_ps(c, lv), half));
        clamp01(_mm256_mul_ps(k, inv_lv))
    };
    for i in (0..4096).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let px = load_px8(p, true);
        let (r, g, b) = (f(px.r), f(px.g), f(px.b));
        let _ = (zero, one);
        store_px8(p, &px, r, g, b);
    }
}

pub(crate) fn brightness_contrast_tile_avx2(buf: &mut [[f32; 4]], brightness: i32, contrast: i32) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    let b = brightness as f32 * 0.01;
    let bb = b * b;
    let k = contrast as f32 * 0.01;
    let kk = if k >= 0.0 { k * k * 4.0 + 1.0 } else { k + 1.0 };
    let ca = 1.0 + bb;
    let cb = if b >= 0.0 { bb } else { -2.0 * bb };
    let cc = 0.5 * (1.0 - kk);
    let positive = b >= 0.0;
    unsafe { brightness_contrast_tile_avx2_impl(buf.as_mut_ptr(), ca, cb, kk, cc, positive) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn brightness_contrast_tile_avx2_impl(buf: *mut [f32; 4], ca: f32, cb: f32, kk: f32, cc: f32, positive: bool) {
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let half = _mm256_set1_ps(0.5);
    let k_one = _mm256_set1_ps(ONE as f32);
    let inv_one = _mm256_set1_ps(INV_ONE);
    let ca_v = _mm256_set1_ps(ca);
    let cb_v = _mm256_set1_ps(cb);
    let kk_v = _mm256_set1_ps(kk);
    let cc_v = _mm256_set1_ps(cc);
    let q = |v: __m256| -> __m256i {
        let c = _mm256_min_ps(_mm256_max_ps(v, zero), one);
        _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(c, k_one), half))
    };
    for i in (0..4096).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (r, g, b, a) = load_soa(p);
        let ai = q(a);
        let qaf = _mm256_cvtepi32_ps(ai);
        let ar_i = _mm256_min_epi32(q(r), ai);
        let ag_i = _mm256_min_epi32(q(g), ai);
        let ab_i = _mm256_min_epi32(q(b), ai);
        // Формула скалярного `bc_into`: считаем в предумноженных 15-битных величинах.
        let ch = |qi: __m256i| -> __m256 {
            let t = _mm256_add_ps(
                _mm256_mul_ps(ca_v, _mm256_cvtepi32_ps(qi)),
                _mm256_mul_ps(cb_v, qaf),
            );
            let t = if positive { _mm256_min_ps(t, qaf) } else { _mm256_max_ps(t, zero) };
            let u = _mm256_add_ps(_mm256_mul_ps(t, kk_v), _mm256_mul_ps(qaf, cc_v));
            let u = _mm256_min_ps(_mm256_max_ps(u, zero), qaf);
            let oi = _mm256_cvttps_epi32(_mm256_add_ps(u, half));
            _mm256_mul_ps(_mm256_cvtepi32_ps(oi), inv_one)
        };
        let ro = ch(ar_i);
        let go = ch(ag_i);
        let bo = ch(ab_i);
        let active = _mm256_cmp_ps(a, zero, _CMP_GT_OQ);
        let (ro, go, bo) = (
            _mm256_blendv_ps(r, ro, active),
            _mm256_blendv_ps(g, go, active),
            _mm256_blendv_ps(b, bo, active),
        );
        store_soa(p, ro, go, bo, a);
    }
}

/// «Кривые» на 8 точек: та же целочисленная формула, что в `CurveLuts::apply_px` / шейдере
/// (15-битный вход, LUT, `(o·a + 1/2) >> 15`), gather по 16-битной таблице (scale=2,
/// читаем 32 бита, берём младшие 16).
pub(crate) fn curves_tile_avx2(buf: &mut [[f32; 4]], luts: &CurveLuts) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") {
        return false;
    }
    unsafe { curves_tile_avx2_impl(buf.as_mut_ptr(), luts) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn curves_tile_avx2_impl(buf: *mut [f32; 4], luts: &CurveLuts) {
    let gbase = luts.gather.as_ptr() as *const i32;
    let zero_i = _mm256_setzero_si256();
    let one_i = _mm256_set1_epi32(ONE as i32);
    let half_i = _mm256_set1_epi32(ONE as i32 / 2);
    let mask16 = _mm256_set1_epi32(0xFFFF);
    let k_one = _mm256_set1_ps(ONE as f32);
    let half_ps = _mm256_set1_ps(0.5);
    let one_ps = _mm256_set1_ps(1.0);
    let inv_one = _mm256_set1_ps(INV_ONE);
    let one_pd = _mm256_set1_pd(1.0);
    let eps_pd = _mm256_set1_pd(1e-7);
    for i in (0..4096).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (r, g, b, a) = load_soa(p);
        let q = |v: __m256| -> __m256i {
            let c = _mm256_min_ps(_mm256_max_ps(v, _mm256_setzero_ps()), one_ps);
            _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(c, k_one), half_ps))
        };
        let ai = q(a);
        let ri = _mm256_min_epi32(q(r), ai);
        let gi = _mm256_min_epi32(q(g), ai);
        let bi = _mm256_min_epi32(q(b), ai);
        let active = _mm256_cmp_ps(a, _mm256_setzero_ps(), _CMP_GT_OQ);
        let asafe = _mm256_max_epi32(ai, _mm256_set1_epi32(1));
        let a_lo = _mm256_cvtepi32_pd(_mm256_castsi256_si128(asafe));
        let a_hi = _mm256_cvtepi32_pd(_mm256_extracti128_si256::<1>(asafe));
        // 1/a один раз на точку (2 divpd вместо 6); q = trunc(n/a + 1e-7):
        // дробная часть нецелого n/a ≥ 1/a ≥ 3e-5, а ошибка умножения на 1/a < 1e-11.
        let inv_lo = _mm256_div_pd(one_pd, a_lo);
        let inv_hi = _mm256_div_pd(one_pd, a_hi);
        let half_a = _mm256_srli_epi32::<1>(ai);
        let mut out = [r, g, b];
        for ch in 0..3 {
            let v = match ch {
                0 => ri,
                1 => gi,
                _ => bi,
            };
            let n = _mm256_add_epi32(_mm256_slli_epi32::<15>(v), half_a);
            let qlo = _mm256_cvttpd_epi32(_mm256_add_pd(
                _mm256_mul_pd(_mm256_cvtepi32_pd(_mm256_castsi256_si128(n)), inv_lo),
                eps_pd,
            ));
            let qhi = _mm256_cvttpd_epi32(_mm256_add_pd(
                _mm256_mul_pd(_mm256_cvtepi32_pd(_mm256_extracti128_si256::<1>(n)), inv_hi),
                eps_pd,
            ));
            let k = _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(qlo), qhi);
            let idx = _mm256_add_epi32(k, _mm256_set1_epi32((ch * LUT_LEN) as i32));
            let g32 = _mm256_i32gather_epi32::<2>(gbase, idx);
            let o = _mm256_and_si256(g32, mask16);
            let oq = _mm256_srli_epi32::<15>(_mm256_add_epi32(_mm256_mullo_epi32(o, ai), half_i));
            // Уже предумноженный 15-битный результат: сразу в float, без store_px8.
            let qf = _mm256_mul_ps(_mm256_cvtepi32_ps(oq), inv_one);
            out[ch] = _mm256_blendv_ps(out[ch], qf, active);
        }
        store_soa(p, out[0], out[1], out[2], a);
    }
}

/// Карта градиента по узлам (до 4 узлов) без таблиц и gather: та же кусочно-линейная
/// формула `gradient_f`, вектором на 8 точек.
pub(crate) fn gradient_stops_avx2(buf: &mut [[f32; 4]], stops: &[Stop]) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || stops.len() > 4 || !is_x86_feature_detected!("avx2") {
        return false;
    }
    // Узлы обязаны строго возрастать: для равных `at` — таблица/общий путь.
    if stops.windows(2).any(|w| w[1].at <= w[0].at) {
        return false;
    }
    match stops.len() {
        0 | 1 => unsafe { gradient_stops_plain_avx2_impl(buf.as_mut_ptr(), stops) },
        2 => unsafe { gradient_stops_n_avx2_impl::<2>(buf.as_mut_ptr(), stops) },
        3 => unsafe { gradient_stops_n_avx2_impl::<3>(buf.as_mut_ptr(), stops) },
        _ => unsafe { gradient_stops_n_avx2_impl::<4>(buf.as_mut_ptr(), stops) },
    }
    true
}

#[target_feature(enable = "avx2")]
unsafe fn gradient_stops_plain_avx2_impl(buf: *mut [f32; 4], stops: &[Stop]) {
    let c = if stops.len() == 1 {
        let s = &stops[0];
        Some([
            _mm256_set1_ps(s.color[0] as f32 / 255.0),
            _mm256_set1_ps(s.color[1] as f32 / 255.0),
            _mm256_set1_ps(s.color[2] as f32 / 255.0),
        ])
    } else {
        None
    };
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let k_one = _mm256_set1_ps(ONE as f32);
    let half = _mm256_set1_ps(0.5);
    let inv_one = _mm256_set1_ps(INV_ONE);
    let lr = _mm256_set1_ps(0.299);
    let lg = _mm256_set1_ps(0.587);
    let lb = _mm256_set1_ps(0.114);
    for i in (0..4096).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (r, g, b, a) = load_soa(p);
        let active = _mm256_cmp_ps(a, zero, _CMP_GT_OQ);
        let ai = _mm256_cvttps_epi32(_mm256_add_ps(
            _mm256_mul_ps(_mm256_min_ps(_mm256_max_ps(a, zero), one), k_one),
            half,
        ));
        let ai_f = _mm256_cvtepi32_ps(ai);
        let mut out = [zero; 3];
        if let Some(cv) = c {
            out = cv;
        } else {
            let safe_a = _mm256_blendv_ps(one, a, active);
            let pre = _mm256_add_ps(
                _mm256_add_ps(_mm256_mul_ps(r, lr), _mm256_mul_ps(g, lg)),
                _mm256_mul_ps(b, lb),
            );
            let t = clamp01(_mm256_div_ps(pre, safe_a));
            out = [t, t, t];
        }
        for ch in 0..3 {
            let qi = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(clamp01(out[ch]), ai_f), half));
            out[ch] = _mm256_mul_ps(_mm256_cvtepi32_ps(qi), inv_one);
        }
        let or = _mm256_blendv_ps(r, out[0], active);
        let og = _mm256_blendv_ps(g, out[1], active);
        let ob = _mm256_blendv_ps(b, out[2], active);
        store_soa(p, or, og, ob, a);
    }
}

#[target_feature(enable = "avx2")]
unsafe fn gradient_stops_n_avx2_impl<const N: usize>(buf: *mut [f32; 4], stops: &[Stop]) {
    let mut at = [0f32; N];
    let mut cv = [[0f32; 3]; N];
    for j in 0..N {
        at[j] = stops[j].at;
        cv[j] = [
            stops[j].color[0] as f32 / 255.0,
            stops[j].color[1] as f32 / 255.0,
            stops[j].color[2] as f32 / 255.0,
        ];
    }
    // Кусочно-линейная карта как сумма «петель» (hinge): c0 + Σ d[j]·max(t − at[j], 0).
    // Без blend-ов на канал: только sub/max/mul/add, всё раскладывается на вектора заранее.
    let mut slope = [[0f32; 3]; N];
    for k in 0..N - 1 {
        let da = at[k + 1] - at[k];
        for ch in 0..3 {
            slope[k][ch] = (cv[k + 1][ch] - cv[k][ch]) / da;
        }
    }
    let mut coeff = [[0f32; 3]; N];
    for ch in 0..3 {
        coeff[0][ch] = slope[0][ch];
        for j in 1..N - 1 {
            coeff[j][ch] = slope[j][ch] - slope[j - 1][ch];
        }
        coeff[N - 1][ch] = -slope[N - 2][ch];
    }
    let at_v = std::array::from_fn::<_, N, _>(|j| _mm256_set1_ps(at[j]));
    let dv = std::array::from_fn::<_, N, _>(|j| {
        [
            _mm256_set1_ps(coeff[j][0]),
            _mm256_set1_ps(coeff[j][1]),
            _mm256_set1_ps(coeff[j][2]),
        ]
    });
    let c0 = [
        _mm256_set1_ps(cv[0][0]),
        _mm256_set1_ps(cv[0][1]),
        _mm256_set1_ps(cv[0][2]),
    ];
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let k_one = _mm256_set1_ps(ONE as f32);
    let half = _mm256_set1_ps(0.5);
    let inv_one = _mm256_set1_ps(INV_ONE);
    let lr = _mm256_set1_ps(0.299);
    let lg = _mm256_set1_ps(0.587);
    let lb = _mm256_set1_ps(0.114);
    for i in (0..4096).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (r, g, b, a) = load_soa(p);
        let active = _mm256_cmp_ps(a, zero, _CMP_GT_OQ);
        let ai = _mm256_cvttps_epi32(_mm256_add_ps(
            _mm256_mul_ps(_mm256_min_ps(_mm256_max_ps(a, zero), one), k_one),
            half,
        ));
        let ai_f = _mm256_cvtepi32_ps(ai);
        let safe_a = _mm256_blendv_ps(one, a, active);
        let pre = _mm256_add_ps(
            _mm256_add_ps(_mm256_mul_ps(r, lr), _mm256_mul_ps(g, lg)),
            _mm256_mul_ps(b, lb),
        );
        let t = clamp01(_mm256_div_ps(pre, safe_a));
        let mut out = c0;
        for j in 0..N {
            let h = _mm256_max_ps(_mm256_sub_ps(t, at_v[j]), zero);
            for ch in 0..3 {
                out[ch] = _mm256_add_ps(out[ch], _mm256_mul_ps(dv[j][ch], h));
            }
        }
        for ch in 0..3 {
            let qi = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(clamp01(out[ch]), ai_f), half));
            out[ch] = _mm256_mul_ps(_mm256_cvtepi32_ps(qi), inv_one);
        }
        let or = _mm256_blendv_ps(r, out[0], active);
        let og = _mm256_blendv_ps(g, out[1], active);
        let ob = _mm256_blendv_ps(b, out[2], active);
        store_soa(p, or, og, ob, a);
    }
}

pub(crate) fn gradient_tile_avx2(buf: &mut [[f32; 4]], tr: &[f32], tg: &[f32], tb: &[f32], n: usize) -> bool {
    const TILE: usize = 64;
    if buf.len() != TILE * TILE || !is_x86_feature_detected!("avx2") || tr.len() != n + 1 || tg.len() != n + 1 || tb.len() != n + 1 {
        return false;
    }
    unsafe { gradient_tile_avx2_impl(buf.as_mut_ptr(), tr, tg, tb, n) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn gradient_tile_avx2_impl(buf: *mut [f32; 4], tr: &[f32], tg: &[f32], tb: &[f32], n: usize) {
    let nf = _mm256_set1_ps(n as f32);
    let nrep = _mm256_set1_epi32((n - 1) as i32);
    let one_i = _mm256_set1_epi32(1);
    for i in (0..4096).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let px = load_px8(p, true);
        let luma = _mm256_add_ps(
            _mm256_add_ps(
                _mm256_mul_ps(px.r, _mm256_set1_ps(0.299)),
                _mm256_mul_ps(px.g, _mm256_set1_ps(0.587)),
            ),
            _mm256_mul_ps(px.b, _mm256_set1_ps(0.114)),
        );
        let luma = clamp01(luma);
        let x = _mm256_mul_ps(luma, nf);
        let ii = _mm256_min_epi32(_mm256_cvttps_epi32(x), nrep);
        let f = _mm256_sub_ps(x, _mm256_cvtepi32_ps(ii));
        let jj = _mm256_add_epi32(ii, one_i);
        let interp = |tab: &[f32]| -> __m256 {
            let t0 = _mm256_i32gather_ps::<4>(tab.as_ptr(), ii);
            let t1 = _mm256_i32gather_ps::<4>(tab.as_ptr(), jj);
            clamp01(_mm256_add_ps(t0, _mm256_mul_ps(_mm256_sub_ps(t1, t0), f)))
        };
        let r = interp(tr);
        let g = interp(tg);
        let b = interp(tb);
        store_px8(p, &px, r, g, b);
    }
}

/// «Линии» (наложение поля на плитку): 8 точек за шаг, тот же порядок операций, что в
/// скалярном `adjust_fx::line_art_apply` (результат совпадает бит в бит).
pub(crate) fn line_art_apply_avx2(buf: &mut [[f32; 4]], field: &[f32], p: &crate::adjust::LineArt) -> bool {
    if buf.len() % 8 != 0 || field.len() < buf.len() || !is_x86_feature_detected!("avx2") {
        return false;
    }
    let intensity = p.intensity.clamp(0.0, 300.0) / 100.0;
    if intensity <= 1e-6 {
        return true;
    }
    let sharpness = p.sharpness.clamp(0.0, 100.0) / 100.0;
    let zone = [
        (p.shadows / 100.0).clamp(0.0, 1.0),
        (p.midtones / 100.0).clamp(0.0, 1.0),
        (p.highlights / 100.0).clamp(0.0, 1.0),
    ];
    let lc = [p.color[0] as f32 / 255.0, p.color[1] as f32 / 255.0, p.color[2] as f32 / 255.0];
    let edge_soft = (0.085 - sharpness.powf(1.35) * 0.082).max(1e-5);
    unsafe {
        line_art_apply_avx2_impl(buf.as_mut_ptr(), buf.len(), field.as_ptr(), p.blend, intensity, zone, lc, 0.06f32, 0.06f32 + edge_soft);
    }
    true
}

#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn line_art_apply_avx2_impl(
    buf: *mut [f32; 4],
    len: usize,
    field: *const f32,
    blend: crate::adjust::LineArtBlend,
    intensity: f32,
    zone: [f32; 3],
    lc: [f32; 3],
    e0: f32,
    e1: f32,
) {
    use crate::adjust::LineArtBlend;
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let half = _mm256_set1_ps(0.5);
    let two = _mm256_set1_ps(2.0);
    let three = _mm256_set1_ps(3.0);
    let tiny = _mm256_set1_ps(1e-6);
    let k0 = _mm256_set1_ps(0.2126);
    let k1 = _mm256_set1_ps(0.7152);
    let k2 = _mm256_set1_ps(0.0722);
    let zv = [_mm256_set1_ps(zone[0]), _mm256_set1_ps(zone[1]), _mm256_set1_ps(zone[2])];
    let lcv = [_mm256_set1_ps(lc[0]), _mm256_set1_ps(lc[1]), _mm256_set1_ps(lc[2])];
    let inten = _mm256_set1_ps(intensity);
    let e0v = _mm256_set1_ps(e0);
    // как в скалярном smoothstep: (edge1 - edge0) в f32
    let de = _mm256_set1_ps(e1 - e0);
    let c12 = _mm256_set1_ps(1.2);
    for i in (0..len).step_by(8) {
        let p = buf.add(i) as *mut f32;
        let (r, g, b, a) = load_soa(p);
        let c = [_mm256_div_ps(r, a), _mm256_div_ps(g, a), _mm256_div_ps(b, a)];
        let lum = _mm256_add_ps(
            _mm256_add_ps(_mm256_mul_ps(k0, c[0]), _mm256_mul_ps(k1, c[1])),
            _mm256_mul_ps(k2, c[2]),
        );
        let t = clamp01(lum);
        let w0 = clamp01(_mm256_mul_ps(_mm256_sub_ps(half, t), two));
        let d = _mm256_sub_ps(t, half);
        let abs_d = _mm256_andnot_ps(_mm256_set1_ps(-0.0), d);
        let w1 = clamp01(_mm256_sub_ps(one, _mm256_mul_ps(abs_d, two)));
        let w2 = clamp01(_mm256_mul_ps(d, two));
        let opacity = clamp01(_mm256_add_ps(
            _mm256_add_ps(_mm256_mul_ps(w0, zv[0]), _mm256_mul_ps(w1, zv[1])),
            _mm256_mul_ps(w2, zv[2]),
        ));
        let md = _mm256_loadu_ps(field.add(i));
        let tt = clamp01(_mm256_div_ps(_mm256_sub_ps(md, e0v), de));
        let edge_mask = _mm256_mul_ps(_mm256_mul_ps(tt, tt), _mm256_sub_ps(three, _mm256_mul_ps(two, tt)));
        let clamped_md = clamp01(_mm256_mul_ps(md, c12));
        let alpha = clamp01(_mm256_mul_ps(_mm256_mul_ps(_mm256_mul_ps(edge_mask, clamped_md), inten), opacity));
        let live = _mm256_and_ps(
            _mm256_cmp_ps(a, zero, _CMP_GT_OQ),
            _mm256_and_ps(_mm256_cmp_ps(opacity, tiny, _CMP_GT_OQ), _mm256_cmp_ps(alpha, zero, _CMP_GT_OQ)),
        );
        let orig = [r, g, b];
        let mut out = [zero; 3];
        for ch in 0..3 {
            let cv = c[ch];
            let lch = lcv[ch];
            let bl = match blend {
                LineArtBlend::Normal => lch,
                LineArtBlend::Multiply => _mm256_mul_ps(cv, lch),
                LineArtBlend::Screen => _mm256_sub_ps(one, _mm256_mul_ps(_mm256_sub_ps(one, cv), _mm256_sub_ps(one, lch))),
                LineArtBlend::Overlay => {
                    let hi = _mm256_sub_ps(one, _mm256_mul_ps(_mm256_mul_ps(two, _mm256_sub_ps(one, cv)), _mm256_sub_ps(one, lch)));
                    let lo = _mm256_mul_ps(_mm256_mul_ps(two, cv), lch);
                    _mm256_blendv_ps(lo, hi, _mm256_cmp_ps(cv, half, _CMP_GE_OQ))
                }
            };
            let blended = clamp01(_mm256_add_ps(cv, _mm256_mul_ps(_mm256_sub_ps(bl, cv), alpha)));
            let nv = _mm256_mul_ps(blended, a);
            out[ch] = _mm256_blendv_ps(orig[ch], nv, live);
        }
        store_soa(p, out[0], out[1], out[2], a);
    }
}

/// Перевод сведённой плитки `[f32; 4]` в RGBA8 для показа — тот же результат, что
/// `to_rgba8(from_f32(px))` поточечно, но пачками по 8 точек на AVX2. Непрозрачные точки
/// (обычный случай: фон, бумага, слои без дыр) считаются вектором; блок, где встретилась
/// полупрозрачная или пустая точка, добирается скалярно (там деление на альфу).
/// `false` — AVX2 нет, вызывающий считает всё сам.
pub(crate) fn rgba8_from_f32_tile(buf: &[[f32; 4]], out: &mut [u8]) -> bool {
    if out.len() != buf.len() * 4 || !is_x86_feature_detected!("avx2") {
        return false;
    }
    // SAFETY: avx2 проверен, длины buf и out согласованы, буферы не пересекаются.
    unsafe { rgba8_from_f32_tile_avx2(buf, out) };
    true
}

#[inline]
fn rgba8_scalar_range(buf: &[[f32; 4]], out: &mut [u8], from: usize, to: usize) {
    for i in from..to {
        let c = crate::pixel::to_rgba8(crate::pixel::from_f32(buf[i]));
        out[i * 4..i * 4 + 4].copy_from_slice(&c);
    }
}

#[target_feature(enable = "avx2")]
unsafe fn rgba8_from_f32_tile_avx2(buf: &[[f32; 4]], out: &mut [u8]) {
    let n = buf.len();
    let zero = _mm256_setzero_ps();
    let one = _mm256_set1_ps(1.0);
    let k32 = _mm256_set1_ps(32768.0);
    let half = _mm256_set1_ps(0.5);
    let m255 = _mm256_set1_epi32(255);
    let bias = _mm256_set1_epi32(16384);
    let cap = _mm256_set1_epi32(32768);
    let order = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
    let base = buf.as_ptr();
    let dst = out.as_mut_ptr();
    let mut i = 0usize;
    while i + 8 <= n {
        let mut v = [_mm256_setzero_si256(); 4];
        let mut alpha_partial = false;
        for (j, slot) in v.iter_mut().enumerate() {
            let x = _mm256_loadu_ps(base.add(i + j * 2) as *const f32);
            let c = _mm256_min_ps(_mm256_max_ps(x, zero), one);
            // alpha стоит в долях 3 и 7 каждой восьмёрки; всё, что < 1.0 (и NaN → 0), — скалярно
            let lt = _mm256_cmp_ps(c, one, _CMP_LT_OQ);
            if _mm256_movemask_ps(lt) & 0x88 != 0 {
                alpha_partial = true;
                break;
            }
            let q = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(c, k32), half));
            let q = _mm256_min_epi32(q, cap);
            *slot = _mm256_srli_epi32(_mm256_add_epi32(_mm256_mullo_epi32(q, m255), bias), 15);
        }
        if alpha_partial {
            rgba8_scalar_range(buf, out, i, i + 8);
            i += 8;
            continue;
        }
        let p01 = _mm256_packus_epi32(v[0], v[1]);
        let p23 = _mm256_packus_epi32(v[2], v[3]);
        let packed = _mm256_permutevar8x32_epi32(_mm256_packus_epi16(p01, p23), order);
        _mm256_storeu_si256(dst.add(i * 4) as *mut __m256i, packed);
        i += 8;
    }
    if i < n {
        rgba8_scalar_range(buf, out, i, n);
    }
}

/// Обычный слой поверх подложки: `s = to_f32(p); sa = s[3]*op; inv = 1-sa; dst = s*op + dst*inv`
/// для непрозрачных отпечатков, точки с нулевой альфой не трогаются. AVX2, по 4 точки;
/// арифметика в том же порядке и с теми же округлениями, что в скалярном цикле (бит в бит).
/// `false` — AVX2 нет или размеры не подходят (вызывающий считает скалярно).
pub(crate) fn blend_normal_tile_avx2(dst: &mut [[f32; 4]], src: &[crate::pixel::Px], op: f32) -> bool {
    if dst.len() != src.len() || dst.len() % 4 != 0 || !is_x86_feature_detected!("avx2") {
        return false;
    }
    // SAFETY: avx2 проверен; длины совпадают и кратны 4; буферы не пересекаются.
    unsafe { blend_normal_tile_avx2_impl(dst.as_mut_ptr(), src.as_ptr(), dst.len(), op) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn blend_normal_tile_avx2_impl(dst: *mut [f32; 4], src: *const crate::pixel::Px, n: usize, op: f32) {
    let kop = _mm_set1_ps(op);
    let one = _mm_set1_ps(1.0);
    let k = _mm_set1_ps(1.0 / 32768.0);
    let zero = _mm_setzero_ps();
    // pshufb-маски (256 бит): 4 точки Px = 32 байта грузятся одним _mm256_loadu_si256;
    // в каждом 128-битном половинке маска берёт пары байт канала c у двух точек подряд
    // в младшие 8 байт, остальное обнуляется.
    let mk = |c: i8| {
        _mm256_setr_epi8(
            c, c + 1, c + 8, c + 9, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, c, c + 1, c + 8, c + 9, -128, -128, -128, -128, -128, -128, -128, -128,
            -128, -128, -128, -128,
        )
    };
    let masks = [mk(0), mk(2), mk(4), mk(6)];
    let mut i = 0usize;
    while i < n {
        let t = _mm256_loadu_si256(src.add(i) as *const __m256i);
        let mut ch = [zero; 4];
        for (c, slot) in ch.iter_mut().enumerate() {
            let sh = _mm256_shuffle_epi8(t, masks[c]);
            // младшие 4 байта каждой половинки — два значения u16 (точки 0,1 и 2,3);
            // складываем их подряд: [p0c, p1c, p2c, p3c] как 4 × u16
            let packed = _mm_unpacklo_epi32(_mm256_castsi256_si128(sh), _mm256_extracti128_si256(sh, 1));
            *slot = _mm_mul_ps(_mm_cvtepi32_ps(_mm_cvtepu16_epi32(packed)), k);
        }
        let p0 = dst.add(i) as *const f32;
        let d0 = _mm_loadu_ps(p0);
        let d1 = _mm_loadu_ps(p0.add(4));
        let d2 = _mm_loadu_ps(p0.add(8));
        let d3 = _mm_loadu_ps(p0.add(12));
        let t0 = _mm_unpacklo_ps(d0, d1); // r0,r1,g0,g1
        let t1 = _mm_unpackhi_ps(d0, d1); // b0,b1,a0,a1
        let t2 = _mm_unpacklo_ps(d2, d3); // r2,r3,g2,g3
        let t3 = _mm_unpackhi_ps(d2, d3); // b2,b3,a2,a3
        let dr = _mm_movelh_ps(t0, t2);
        let dg = _mm_movehl_ps(t2, t0);
        let db = _mm_movelh_ps(t1, t3);
        let da = _mm_movehl_ps(t3, t1);
        let sa = _mm_mul_ps(ch[3], kop);
        let inv = _mm_sub_ps(one, sa);
        let nz = _mm_cmpgt_ps(sa, zero);
        let rr = _mm_blendv_ps(dr, _mm_add_ps(_mm_mul_ps(ch[0], kop), _mm_mul_ps(dr, inv)), nz);
        let rg = _mm_blendv_ps(dg, _mm_add_ps(_mm_mul_ps(ch[1], kop), _mm_mul_ps(dg, inv)), nz);
        let rb = _mm_blendv_ps(db, _mm_add_ps(_mm_mul_ps(ch[2], kop), _mm_mul_ps(db, inv)), nz);
        let ra = _mm_blendv_ps(da, _mm_add_ps(sa, _mm_mul_ps(da, inv)), nz);
        let u0 = _mm_unpacklo_ps(rr, rg);
        let u1 = _mm_unpackhi_ps(rr, rg);
        let u2 = _mm_unpacklo_ps(rb, ra);
        let u3 = _mm_unpackhi_ps(rb, ra);
        let w = dst.add(i) as *mut f32;
        _mm_storeu_ps(w, _mm_movelh_ps(u0, u2));
        _mm_storeu_ps(w.add(4), _mm_movehl_ps(u2, u0));
        _mm_storeu_ps(w.add(8), _mm_movelh_ps(u1, u3));
        _mm_storeu_ps(w.add(12), _mm_movehl_ps(u3, u1));
        i += 4;
    }
}

/// Пачка обычных слоёв поверх подложки за один проход: подложка читается и пишется
/// один раз, арифметика по каждому слою — ровно та же, что в `blend_normal_tile_avx2`
/// (те же операции в том же порядке), поэтому результат совпадает бит в бит с
/// последовательным наложением.
pub(crate) fn blend_normal_stack_avx2(dst: &mut [[f32; 4]], tiles: &[(&[crate::pixel::Px], f32)]) -> bool {
    if dst.len() % 4 != 0 || !is_x86_feature_detected!("avx2") {
        return false;
    }
    if tiles.iter().any(|(s, _)| s.len() != dst.len()) {
        return false;
    }
    if tiles.is_empty() {
        return true;
    }
    // SAFETY: avx2 проверен; длины всех плиток равны длине dst и кратны 4; буферы не пересекаются.
    unsafe { blend_normal_stack_avx2_impl(dst.as_mut_ptr(), tiles.as_ptr(), tiles.len(), dst.len()) };
    true
}

#[target_feature(enable = "avx2")]
unsafe fn blend_normal_stack_avx2_impl(dst: *mut [f32; 4], tiles: *const (&[crate::pixel::Px], f32), nt: usize, n: usize) {
    let one = _mm_set1_ps(1.0);
    let k = _mm_set1_ps(1.0 / 32768.0);
    let zero = _mm_setzero_ps();
    let mk = |c: i8| {
        _mm256_setr_epi8(
            c, c + 1, c + 8, c + 9, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, -128, c, c + 1, c + 8, c + 9, -128, -128, -128, -128, -128, -128, -128, -128,
            -128, -128, -128, -128,
        )
    };
    let masks = [mk(0), mk(2), mk(4), mk(6)];
    let mut i = 0usize;
    while i < n {
        let p0 = dst.add(i) as *const f32;
        let d0 = _mm_loadu_ps(p0);
        let d1 = _mm_loadu_ps(p0.add(4));
        let d2 = _mm_loadu_ps(p0.add(8));
        let d3 = _mm_loadu_ps(p0.add(12));
        let t0 = _mm_unpacklo_ps(d0, d1);
        let t1 = _mm_unpackhi_ps(d0, d1);
        let t2 = _mm_unpacklo_ps(d2, d3);
        let t3 = _mm_unpackhi_ps(d2, d3);
        let mut dr = _mm_movelh_ps(t0, t2);
        let mut dg = _mm_movehl_ps(t2, t0);
        let mut db = _mm_movelh_ps(t1, t3);
        let mut da = _mm_movehl_ps(t3, t1);
        for ti in 0..nt {
            let (src, op) = *tiles.add(ti);
            let kop = _mm_set1_ps(op);
            let t = _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i);
            let mut ch = [zero; 4];
            for (c, slot) in ch.iter_mut().enumerate() {
                let sh = _mm256_shuffle_epi8(t, masks[c]);
                let packed = _mm_unpacklo_epi32(_mm256_castsi256_si128(sh), _mm256_extracti128_si256(sh, 1));
                *slot = _mm_mul_ps(_mm_cvtepi32_ps(_mm_cvtepu16_epi32(packed)), k);
            }
            let sa = _mm_mul_ps(ch[3], kop);
            let inv = _mm_sub_ps(one, sa);
            let nz = _mm_cmpgt_ps(sa, zero);
            dr = _mm_blendv_ps(dr, _mm_add_ps(_mm_mul_ps(ch[0], kop), _mm_mul_ps(dr, inv)), nz);
            dg = _mm_blendv_ps(dg, _mm_add_ps(_mm_mul_ps(ch[1], kop), _mm_mul_ps(dg, inv)), nz);
            db = _mm_blendv_ps(db, _mm_add_ps(_mm_mul_ps(ch[2], kop), _mm_mul_ps(db, inv)), nz);
            da = _mm_blendv_ps(da, _mm_add_ps(sa, _mm_mul_ps(da, inv)), nz);
        }
        let u0 = _mm_unpacklo_ps(dr, dg);
        let u1 = _mm_unpackhi_ps(dr, dg);
        let u2 = _mm_unpacklo_ps(db, da);
        let u3 = _mm_unpackhi_ps(db, da);
        let w = dst.add(i) as *mut f32;
        _mm_storeu_ps(w, _mm_movelh_ps(u0, u2));
        _mm_storeu_ps(w.add(4), _mm_movehl_ps(u2, u0));
        _mm_storeu_ps(w.add(8), _mm_movelh_ps(u1, u3));
        _mm_storeu_ps(w.add(12), _mm_movehl_ps(u3, u1));
        i += 4;
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba8_tile_matches_scalar_pixel_order() {
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        // До фикса AVX2-вывод переставлял точки блоками p0,p1,p4,p5,p2,p3,p6,p7.
        for n in [64usize, 4096, 9] {
            let mut buf = vec![[0.0f32; 4]; n];
            for (i, p) in buf.iter_mut().enumerate() {
                let t = i as f32 / (n.max(2) - 1) as f32;
                *p = [t, 1.0 - 0.7 * t, 0.25 + 0.5 * t, 1.0];
            }
            let mut out = vec![0u8; n * 4];
            assert!(rgba8_from_f32_tile(&buf, &mut out));
            for (i, p) in buf.iter().enumerate() {
                let want = crate::pixel::to_rgba8(crate::pixel::from_f32(*p));
                assert_eq!(&out[i * 4..i * 4 + 4], &want, "pixel {i} of {n}");
            }
        }
    }
}
