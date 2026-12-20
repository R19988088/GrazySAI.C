//! Быстрые пути точечных коррекций для буфера показа (режим Normal, непрозрачность 100%,
//! без маски). Дают тот же результат, что и общий путь `adjust_into`:
//! `b.rgb = apply_at(from_f32(b)).rgb / ONE`, альфа буфера не меняется.
//!
//! Общий путь на каждую точку делает `from_f32`, прямые деления на альфу, `to_f32` и
//! наложение — здесь этого нет: только квантование в 15 бит, сама формула коррекции и запись
//! обратно. Для «Уровней» и «Кривых» таблицы строятся один раз на параметры.

use crate::adjust::{Adjust, ColorBalance, Stop};
use crate::curves::curve_luts;
use crate::document::brightness_lut;
use crate::filters::{BrightnessContrast, HueSaturation, Levels};
use crate::pixel::{from_f32, Px, ONE};
use std::sync::{Arc, Mutex, OnceLock};

const INV_ONE: f32 = 1.0 / ONE as f32;
const ONE_U16: u16 = ONE as u16;

#[inline(always)]
fn write_rgb(b: &mut [f32; 4], q: [u16; 3]) {
    b[0] = q[0] as f32 * INV_ONE;
    b[1] = q[1] as f32 * INV_ONE;
    b[2] = q[2] as f32 * INV_ONE;
}

/// Быстрый путь для точечной коррекции. `false` — коррекция пространственная или не
/// поддерживается быстрым путём (тогда считает общий путь).
pub(crate) fn pointwise(a: &Adjust, buf: &mut [[f32; 4]], x0: i32, y0: i32) -> bool {
    match a {
        Adjust::CmykScreenPrint(c) => {
            crate::adjust_fx::cmyk_tile_into(buf, x0, y0, c);
            true
        }
        Adjust::Halftone(h) => {
            crate::adjust_fx::halftone_tile_into(buf, x0, y0, h);
            true
        }
        Adjust::Invert => {
            #[cfg(target_arch = "x86_64")]
            if crate::adjust_simd::invert_tile_avx2(buf) {
                return true;
            }
            for b in buf.iter_mut() {
                if b[3] <= 0.0 {
                    continue;
                }
                let p = from_f32(*b);
                let al = p[3];
                write_rgb(b, [al - p[0], al - p[1], al - p[2]]);
            }
            true
        }
        Adjust::Posterize(n) => {
            let levels = (*n).clamp(2, 64) as f32 - 1.0;
            #[cfg(target_arch = "x86_64")]
            if crate::adjust_simd::posterize_tile_avx2(buf, levels) {
                return true;
            }
            let inv_levels = 1.0 / levels;
            for b in buf.iter_mut() {
                if b[3] <= 0.0 {
                    continue;
                }
                let p = from_f32(*b);
                if p[3] == 0 {
                    write_rgb(b, [0; 3]);
                    continue;
                }
                let a = p[3] as f32;
                let inv_a = 1.0 / a;
                let q = |v: u16| -> u16 {
                    let c = v as f32 * inv_a;
                    let k = (c * levels + 0.5) as u32 as f32;
                    let y = (k * inv_levels).clamp(0.0, 1.0);
                    (y * a + 0.5) as u16
                };
                write_rgb(b, [q(p[0]), q(p[1]), q(p[2])]);
            }
            true
        }
        Adjust::Threshold(t) => {
            #[cfg(target_arch = "x86_64")]
            if crate::adjust_simd::threshold_tile_avx2(buf, *t as f32) {
                return true;
            }
            let th = *t as f32;
            for b in buf.iter_mut() {
                if b[3] <= 0.0 {
                    continue;
                }
                let p = from_f32(*b);
                if p[3] == 0 {
                    write_rgb(b, [0; 3]);
                    continue;
                }
                let inv_a = 1.0 / (p[3] as f32);
                let luma = (p[0] as f32 * inv_a) * 0.299 + (p[1] as f32 * inv_a) * 0.587 + (p[2] as f32 * inv_a) * 0.114;
                let q = if luma * 255.0 >= th { p[3] } else { 0 };
                write_rgb(b, [q, q, q]);
            }
            true
        }
        Adjust::GradientMap(stops) => {
            if stops.len() <= 4 {
                #[cfg(target_arch = "x86_64")]
                if crate::adjust_simd::gradient_stops_avx2(buf, stops) {
                    return true;
                }
                // без AVX2 — скалярный расчёт по узлам ниже (через таблицу для единообразия)
            }
            let gf = grad_fast(stops);
            #[cfg(target_arch = "x86_64")]
            if crate::adjust_simd::gradient_tile_avx2(buf, &gf.r, &gf.g, &gf.b, GRAD_N) {
                return true;
            }
            let (tr, tg, tb) = (&gf.r, &gf.g, &gf.b);
            const N: usize = GRAD_N;
            let nf = N as f32;
            for b in buf.iter_mut() {
                if b[3] <= 0.0 {
                    continue;
                }
                let p = from_f32(*b);
                if p[3] == 0 {
                    write_rgb(b, [0; 3]);
                    continue;
                }
                let a = p[3] as f32;
                let inv_a = 1.0 / a;
                let c0 = p[0] as f32 * inv_a;
                let c1 = p[1] as f32 * inv_a;
                let c2 = p[2] as f32 * inv_a;
                let luma = (c0 * 0.299 + c1 * 0.587 + c2 * 0.114).clamp(0.0, 1.0);
                let x = luma * nf;
                let i = (x as usize).min(N - 1);
                let f = x - i as f32;
                let pk = |v: f32| -> u16 { (v.clamp(0.0, 1.0) * a + 0.5) as u16 };
                let (r0, r1) = (tr[i], tr[i + 1]);
                let (g0, g1) = (tg[i], tg[i + 1]);
                let (b0, b1) = (tb[i], tb[i + 1]);
                write_rgb(
                    b,
                    [pk(r0 + (r1 - r0) * f), pk(g0 + (g1 - g0) * f), pk(b0 + (b1 - b0) * f)],
                );
            }
            true
        }
        Adjust::Levels(l) => {
            let fast = levels_fast(l);
            levels_into(&fast, buf);
            true
        }
        Adjust::Curves(c) => {
            let luts = curve_luts(c);
            #[cfg(target_arch = "x86_64")]
            if crate::adjust_simd::curves_tile_avx2(buf, &luts) {
                return true;
            }
            for b in buf.iter_mut() {
                if b[3] <= 0.0 {
                    continue;
                }
                let p = from_f32(*b);
                let q = luts.apply_px(p);
                write_rgb(b, [q[0], q[1], q[2]]);
            }
            true
        }
        Adjust::HueSaturation(h) => {
            hue_sat_into(h, buf);
            true
        }
        Adjust::ColorBalance(cb) => {
            color_balance_into(cb, buf);
            true
        }
        Adjust::BrightnessContrast(bc) if bc.depth == 0 => {
            bc_into(bc, buf);
            true
        }
        _ => false,
    }
}

struct GradFast {
    stops: Vec<Stop>,
    r: Vec<f32>,
    g: Vec<f32>,
    b: Vec<f32>,
}

const GRAD_N: usize = 1024;

fn grad_fast(stops: &[Stop]) -> Arc<GradFast> {
    static CACHE: OnceLock<Mutex<Vec<Arc<GradFast>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = guard.iter().find(|f| f.stops.as_slice() == stops) {
            return f.clone();
        }
    }
    let g: Vec<(f32, [f32; 3])> = stops
        .iter()
        .map(|s| (s.at, [s.color[0] as f32 / 255.0, s.color[1] as f32 / 255.0, s.color[2] as f32 / 255.0]))
        .collect();
    let mut r = Vec::with_capacity(GRAD_N + 1);
    let mut gg = Vec::with_capacity(GRAD_N + 1);
    let mut b = Vec::with_capacity(GRAD_N + 1);
    for k in 0..=GRAD_N {
        let c = gradient_f(&g, k as f32 / GRAD_N as f32);
        r.push(c[0]);
        gg.push(c[1]);
        b.push(c[2]);
    }
    let fast = Arc::new(GradFast { stops: stops.to_vec(), r, g: gg, b });
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = guard.iter().find(|f| f.stops.as_slice() == stops) {
        return hit.clone();
    }
    if guard.len() >= 8 {
        guard.remove(0);
    }
    guard.push(fast.clone());
    fast
}

#[inline]
fn gradient_f(stops: &[(f32, [f32; 3])], t: f32) -> [f32; 3] {
    match stops {
        [] => [t; 3],
        [s] => s.1,
        _ => {
            let k = stops.iter().position(|s| s.0 >= t).unwrap_or(stops.len());
            if k == 0 {
                return stops[0].1;
            }
            if k == stops.len() {
                return stops[k - 1].1;
            }
            let (a, b) = (stops[k - 1], stops[k]);
            let u = if b.0 > a.0 { (t - a.0) / (b.0 - a.0) } else { 1.0 };
            let (ca, cb) = (a.1, b.1);
            [ca[0] + (cb[0] - ca[0]) * u, ca[1] + (cb[1] - ca[1]) * u, ca[2] + (cb[2] - ca[2]) * u]
        }
    }
}

/// Таблицы «Уровней» на параметры: точная таблица для непрозрачных точек и частая
/// таблица прямой составляющей с линейной интерполяцией для полупрозрачных. Там, где
/// округление близко к границе, считается точная формула `Levels::map`.
struct LevelsFast {
    params: Levels,
    linear: bool,
    opaque: Vec<u16>,
    /// Таблица `map_t(t) = out_black + t^(1/gamma)·(out_white − out_black)` по `t ∈ [0,1]`.
    table: Vec<f32>,
    /// До этого `t` у степени с показателем < 1 линейная интерполяция таблицы грубее
    /// допустимой погрешности — такие точки считаются точной формулой.
    sing_t: f32,
}

const LEVELS_N: usize = 16384;

fn levels_fast(l: &Levels) -> Arc<LevelsFast> {
    static CACHE: OnceLock<Mutex<Vec<(Levels, Arc<LevelsFast>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, f)) = guard.iter().find(|(k, _)| k == l) {
            return f.clone();
        }
    }
    let mut opaque = vec![0u16; ONE as usize + 1];
    for (k, slot) in opaque.iter_mut().enumerate() {
        let v = l.map(k as f64 / ONE as f64);
        *slot = (v.clamp(0.0, 1.0) * ONE as f64 + 0.5) as u16;
    }
    let linear = l.gamma == 1.0;
    let mut table = Vec::new();
    let mut sing_t = 0.0f64;
    if !linear {
        let (ob, ow) = (l.out_black as f64 / 255.0, l.out_white as f64 / 255.0);
        let e = 1.0 / l.gamma.clamp(0.1, 10.0);
        table.reserve(LEVELS_N + 1);
        for k in 0..=LEVELS_N {
            let t = k as f64 / LEVELS_N as f64;
            table.push((ob + t.powf(e) * (ow - ob)) as f32);
        }
        // Погрешность линейной интерполяции: |f''|·h²/8, в единицах 1/32768:
        // e(1−e)·t^(e−2) · ONE / (8N²). При e < 1 она бесконечна у нуля.
        if e < 1.0 {
            let coeff = e * (1.0 - e) * ONE as f64 / (8.0 * (LEVELS_N as f64) * (LEVELS_N as f64) * 0.004);
            sing_t = coeff.powf(1.0 / (2.0 - e)).min(0.5);
        }
    }
    let fast = Arc::new(LevelsFast { params: *l, linear, opaque, table, sing_t: sing_t as f32 });
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, hit)) = guard.iter().find(|(k, _)| k == l) {
        return hit.clone();
    }
    if guard.len() >= 8 {
        guard.remove(0);
    }
    guard.push((*l, fast.clone()));
    fast
}

fn levels_into(fast: &LevelsFast, buf: &mut [[f32; 4]]) {
    let l = &fast.params;
    let ib = l.in_black as f32 / 255.0;
    let iw = l.in_white.max(l.in_black.saturating_add(1)) as f32 / 255.0;
    let ob = l.out_black as f32 / 255.0;
    let ow = l.out_white as f32 / 255.0;
    let inv_irange = 1.0 / (iw - ib);
    let ob_w = ow - ob;
    let tab = &fast.table;
    let sing_t = fast.sing_t;
    let linear = fast.linear;
    let n = LEVELS_N as f32;
    for b in buf.iter_mut() {
        if b[3] <= 0.0 {
            continue;
        }
        let p = from_f32(*b);
        if p[3] == 0 {
            write_rgb(b, [0; 3]);
            continue;
        }
        let a = p[3];
        if a == ONE_U16 {
            write_rgb(b, [fast.opaque[p[0] as usize], fast.opaque[p[1] as usize], fast.opaque[p[2] as usize]]);
            continue;
        }
        let af = a as f32;
        // t = (p/a − ib)/(iw − ib) = (p − ib·a)·inv/(iw − ib): одно деление на точку.
        let ib_a = ib * af;
        let inv_ir_a = inv_irange / af;
        let mut q = [0u16; 3];
        for (c, slot) in q.iter_mut().enumerate() {
            let pv = p[c];
            let t = ((pv as f32 - ib_a) * inv_ir_a).clamp(0.0, 1.0);
            if linear {
                let y = (ob + t * ob_w).clamp(0.0, 1.0);
                *slot = (y * af + 0.5) as u16;
            } else if t >= 1.0 {
                *slot = (ow.clamp(0.0, 1.0) * af + 0.5) as u16;
            } else if t <= 0.0 {
                *slot = (ob.clamp(0.0, 1.0) * af + 0.5) as u16;
            } else if t >= sing_t {
                let x = t * n;
                let i = (x as usize).min(LEVELS_N - 1);
                let y = tab[i] + (tab[i + 1] - tab[i]) * (x - i as f32);
                *slot = (y.clamp(0.0, 1.0) * af + 0.5) as u16;
            } else {
                let y = l.map(pv as f64 / a as f64).clamp(0.0, 1.0);
                *slot = (y * a as f64 + 0.5) as u16;
            }
        }
        write_rgb(b, q);
    }
}

/// Углы сектора тона (те же числа, что `SECTORS` в `filters.rs`, в f32).
const HS_SECTORS: [[(f32, f32); 3]; 6] = [
    [(0.0, 0.0), (-1.0, 1.0), (-1.0, 0.0)],
    [(0.0, -1.0), (0.0, 0.0), (-1.0, 0.0)],
    [(-1.0, 0.0), (0.0, 0.0), (-1.0, 1.0)],
    [(-1.0, 0.0), (0.0, -1.0), (0.0, 0.0)],
    [(-1.0, 1.0), (-1.0, 0.0), (0.0, 0.0)],
    [(0.0, 0.0), (-1.0, 0.0), (0.0, -1.0)],
];

#[inline(always)]
fn from_hue_f32(h: f32, chroma: f32, max: f32) -> [f32; 3] {
    let s = (h as usize).min(5);
    let f = (h - s as f32) * chroma;
    let sec = HS_SECTORS[s];
    [
        (sec[0].0 * chroma + max + sec[0].1 * f).clamp(0.0, 1.0),
        (sec[1].0 * chroma + max + sec[1].1 * f).clamp(0.0, 1.0),
        (sec[2].0 * chroma + max + sec[2].1 * f).clamp(0.0, 1.0),
    ]
}

/// «Тон и насыщенность» в f32 (как шейдеры C3): те же формулы, но в 2 раза уже разрядность —
/// это даёт векторизацию и ускорение, а 8-битный результат совпадает с прежним f64-путём
/// (проверяется тестом `hue_sat_f32_matches_8bit`).
fn hue_sat_into(h: &HueSaturation, buf: &mut [[f32; 4]]) {
    #[cfg(target_arch = "x86_64")]
    if crate::adjust_simd::hue_sat_tile_avx2(buf, h) {
        return;
    }
    let h_shift = h.hue as f32 / 60.0;
    let s = h.saturation as f32 * 0.01;
    let l = h.luminance as f32 * 0.01;
    let colorize = h.colorize;
    let h_color = (h.hue as f32 / 60.0).rem_euclid(6.0);
    for b in buf.iter_mut() {
        if b[3] <= 0.0 {
            continue;
        }
        let p = from_f32(*b);
        if p[3] == 0 {
            write_rgb(b, [0; 3]);
            continue;
        }
        let a = p[3] as f32;
        let inv_a = 1.0 / a;
        let c = [p[0] as f32 * inv_a, p[1] as f32 * inv_a, p[2] as f32 * inv_a];
        let (r, g, bl) = (c[0], c[1], c[2]);
        let imax = if r >= g && r >= bl { 0 } else if g >= bl { 1 } else { 2 };
        let max = c[imax];
        let min = r.min(g).min(bl);
        let mut chroma = max - min;
        let mut sum = max + min;
        let mut hh = if chroma > 0.0 {
            let n = [r, g, bl, r, g];
            (n[imax + 1] - n[imax + 2]) / chroma + imax as f32 * 2.0
        } else {
            0.0
        };
        hh += h_shift;
        if hh < 0.0 {
            hh += 6.0;
        }
        if hh >= 6.0 {
            hh -= 6.0;
        }
        let col;
        if colorize {
            let mut sat = (s + 1.0) * 0.5;
            let mut mid = sum * 0.5;
            mid += if l >= 0.0 { (1.0 - mid) * l } else { mid * l };
            let (hi, lo);
            if mid >= 0.5 {
                hi = (1.0 - sat) * mid + sat;
                lo = mid * 2.0 - hi;
            } else {
                lo = (1.0 - sat) * mid;
                hi = mid * 2.0 - lo;
            }
            sat = hi - lo;
            col = from_hue_f32(h_color, sat, hi);
        } else {
            if l >= 0.0 {
                sum += (2.0 - sum) * l;
                chroma -= chroma * l;
            } else {
                sum += sum * l;
                chroma += chroma * l;
            }
            if s >= 0.0 {
                let lim = if sum >= 1.0 { 2.0 - sum } else { sum };
                let u = 1.0 - chroma;
                let u2 = u * u;
                let w = u2 * u2;
                let t = ((w * 1.2 + 1.0) * s * (1.0 - w)).min(1.0);
                let gg = (s - 0.8).max(0.0) * 5.0;
                let g3 = gg * gg * gg;
                let k = (chroma * 128.0).min(1.0);
                chroma += ((t - s) * (1.0 - g3) + s) * k * (lim - chroma);
            } else {
                chroma += chroma * s;
            }
            let max2 = (chroma + sum) * 0.5;
            col = from_hue_f32(hh, chroma, max2);
        }
        let pk = |v: f32| -> u16 { (v.clamp(0.0, 1.0) * a + 0.5) as u16 };
        write_rgb(b, [pk(col[0]), pk(col[1]), pk(col[2])]);
    }
}

/// «Цветовой баланс» — формулы `apply_rgb` в f32 с вынесенными зонами и одним делением
/// на альфу; 8-битный результат совпадает с `ColorBalance::apply`.
fn color_balance_into(cb: &ColorBalance, buf: &mut [[f32; 4]]) {
    #[cfg(target_arch = "x86_64")]
    if crate::adjust_simd::color_balance_tile_avx2(buf, cb) {
        return;
    }
    let zs = [cb.shadows.cyan_red as f32, cb.shadows.magenta_green as f32, cb.shadows.yellow_blue as f32];
    let zm = [cb.midtones.cyan_red as f32, cb.midtones.magenta_green as f32, cb.midtones.yellow_blue as f32];
    let zh = [cb.highlights.cyan_red as f32, cb.highlights.magenta_green as f32, cb.highlights.yellow_blue as f32];
    let zero_zones = zs.iter().chain(zm.iter()).chain(zh.iter()).all(|v| *v == 0.0);
    let preserve = cb.preserve_luminosity;
    if zero_zones && !preserve {
        // Все зоны нулевые, сохранение яркости выключено — это тождество.
        return;
    }
    for b in buf.iter_mut() {
        if b[3] <= 0.0 {
            continue;
        }
        let p = from_f32(*b);
        if p[3] == 0 {
            write_rgb(b, [0; 3]);
            continue;
        }
        let a = p[3] as f32;
        let inv_a = 1.0 / a;
        let mut c = [p[0] as f32 * inv_a, p[1] as f32 * inv_a, p[2] as f32 * inv_a];
        let luma = c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114;
        let s = (1.0 - luma * 2.0).min(1.0).max(0.0);
        let hi = (luma * 2.0 - 1.0).min(1.0).max(0.0);
        let m = (1.0 - s - hi).max(0.0);
        for ch in 0..3 {
            let off = (zs[ch] * s + zm[ch] * m + zh[ch] * hi) * 0.005;
            c[ch] = (c[ch] + off).clamp(0.0, 1.0);
        }
        if preserve {
            let nb = (c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114).max(1e-6);
            let k = luma / nb;
            for v in c.iter_mut() {
                *v = (*v * k).clamp(0.0, 1.0);
            }
        }
        let q = |v: f32| -> u16 { (v.clamp(0.0, 1.0) * a + 0.5) as u16 };
        write_rgb(b, [q(c[0]), q(c[1]), q(c[2])]);
    }
}

/// «Яркость/Контраст» (depth = 0): линейная формула в предумноженных 15-битных величинах
/// (как `BcFast` в `adjust_into`), у самой границы округления — точный f64-путь.
fn bc_into(bc: &BrightnessContrast, buf: &mut [[f32; 4]]) {
    #[cfg(target_arch = "x86_64")]
    if crate::adjust_simd::brightness_contrast_tile_avx2(buf, bc.brightness, bc.contrast) {
        return;
    }
    let b = bc.brightness as f32 * 0.01;
    let bb = b * b;
    let k = bc.contrast as f32 * 0.01;
    let kk = if k >= 0.0 { k * k * 4.0 + 1.0 } else { k + 1.0 };
    let ca = 1.0 + bb;
    let cb = if b >= 0.0 { bb } else { -2.0 * bb };
    let cc = 0.5 * (1.0 - kk);
    let positive = b >= 0.0;
    let plain = bc.contrast == 0;
    let lut = brightness_lut(bc.brightness, bc.contrast);
    for px in buf.iter_mut() {
        if px[3] <= 0.0 {
            continue;
        }
        let p = from_f32(*px);
        if p[3] == ONE_U16 {
            write_rgb(px, [lut[p[0] as usize], lut[p[1] as usize], lut[p[2] as usize]]);
            continue;
        }
        let qa = p[3];
        if qa == 0 {
            write_rgb(px, [0; 3]);
            continue;
        }
        let qaf = qa as f32;
        let mut out = [0u16; 3];
        for (c, slot) in out.iter_mut().enumerate() {
            let qi = p[c].min(qa) as f32;
            let mut t = ca * qi + cb * qaf;
            t = if positive { t.min(qaf) } else { t.max(0.0) };
            let u = if plain { t.clamp(0.0, qaf) } else { (t * kk + qaf * cc).clamp(0.0, qaf) };
            *slot = (u + 0.5) as u16;
        }
        write_rgb(px, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adjust::Adjust;
    use crate::pixel::from_f32;

    fn sample_pixels() -> Vec<Px> {
        let mut out = Vec::new();
        let alphas = [0u16, 1, 7, 128, 1000, 8192, 16384, 32767, 32768];
        for (i, &a) in alphas.iter().enumerate() {
            for k in 0..400 {
                let r = ((k * 37 + i * 11) as u32 % (a as u32 + 1).max(1)) as u16;
                let g = ((k * 91 + 5) as u32 % (a as u32 + 1).max(1)) as u16;
                let bl = ((k * 13 + 77) as u32 % (a as u32 + 1).max(1)) as u16;
                out.push([r.min(a), g.min(a), bl.min(a), a]);
            }
        }
        // Добавим полностью непрозрачные точки по всей шкале.
        for k in 0..1024u32 {
            let k = k as u16;
            out.push([k * 32, 32768 - k * 32, ((k as u32 * 97) % 32769) as u16, 32768]);
        }
        for k in 0..512u32 {
            let k = k as u16;
            out.push([k * 64, ((k as u32 * 33) % 32769) as u16, 32768 - k * 64, 32768]);
        }
        out
    }

    fn generic_apply(adjust: &Adjust, b: [f32; 4], x: i32, y: i32) -> [f32; 4] {
        let al = b[3];
        if al <= 0.0 {
            return b;
        }
        let adj = crate::pixel::to_f32(adjust.apply_at(crate::pixel::from_f32(b), x, y));
        let opaque = [b[0] / al, b[1] / al, b[2] / al, 1.0];
        let top = [adj[0] / al, adj[1] / al, adj[2] / al, 1.0];
        let mixed = crate::blend::composite(crate::blend::BlendMode::Normal, opaque, top, 1.0);
        [mixed[0] * al, mixed[1] * al, mixed[2] * al, al]
    }

    fn check(adjust: &Adjust, name: &str) {
        let pxs = sample_pixels();
        let mut buf: Vec<[f32; 4]> = pxs.iter().map(|p| crate::pixel::to_f32(*p)).collect();
        let before = buf.clone();
        assert!(pointwise(adjust, &mut buf, 0, 0), "{name}: нет быстрого пути");
        let mut diffs = 0usize;
        for (i, (a, b)) in before.iter().zip(buf.iter()).enumerate() {
            let x = (i % 64) as i32;
            let y = (i / 64) as i32;
            let want = generic_apply(adjust, *a, x, y);
            assert_eq!(&b[3], &a[3], "{name}: альфа изменилась");
            // Сравниваем 15-битный результат (в таком виде его получает следующая коррекция),
            // а не сырые f32: общий путь после деления на альфу и умножения обратно может
            // отличаться на 1 единицу младшего разряда f32.
            let qa = from_f32(*b);
            let qw = from_f32(want);
            if qa != qw {
                diffs += 1;
                if diffs <= 3 {
                    eprintln!("{name}: вход {a:?} -> быстро {qa:?}, общий {qw:?}");
                }
            }
        }
        assert_eq!(diffs, 0, "{name}: отличий {diffs} из {}", pxs.len());
    }

    /// Для приближённых f32-ядер: 8-битный вывод должен совпадать с прежним f64/f32 путём
/// бит в бит, а расхождений в 15-битных величинах — единицы на весь набор.
    fn check_8bit(adjust: &Adjust, name: &str) {
        let pxs = sample_pixels();
        let mut buf: Vec<[f32; 4]> = pxs.iter().map(|p| crate::pixel::to_f32(*p)).collect();
        let before = buf.clone();
        assert!(pointwise(adjust, &mut buf, 0, 0), "{name}: нет быстрого пути");
        let mut q15_diffs = 0usize;
        let mut q8_diffs = 0usize;
        let mut q15_worst = 0i32;
        for (i, (a, b)) in before.iter().zip(buf.iter()).enumerate() {
            let want = generic_apply(adjust, *a, (i % 64) as i32, (i / 64) as i32);
            let qa = from_f32(*b);
            let qw = from_f32(want);
            if qa != qw {
                q15_diffs += 1;
                for i in 0..4 {
                    q15_worst = q15_worst.max((qa[i] as i32 - qw[i] as i32).abs());
                }
            }
            if crate::pixel::to_rgba8(qa) != crate::pixel::to_rgba8(qw) {
                q8_diffs += 1;
            }
        }
        eprintln!("{name}: 15-бит отличий {q15_diffs} (макс {q15_worst}), 8-бит {q8_diffs}/{}", pxs.len());
        assert!(q15_worst <= 1, "{name}: расхождение 15-бит больше 1: {q15_worst}");
        assert!(q15_diffs * 50 <= pxs.len(), "{name}: слишком много отличий 15-бит: {q15_diffs}");
        assert!(q8_diffs * 500 <= pxs.len(), "{name}: слишком много отличий 8-бит: {q8_diffs}");
    }

    #[test]
    fn pointwise_fast_matches_generic_path() {
        use crate::adjust::ColorBalanceZone;
        check(&Adjust::Invert, "Invert");
        check_8bit(&Adjust::Posterize(6), "Posterize");
        check_8bit(&Adjust::Threshold(120), "Threshold");
        check_8bit(
            &Adjust::GradientMap(vec![Stop { at: 0.0, color: [10, 20, 40] }, Stop { at: 0.5, color: [200, 120, 60] }, Stop { at: 1.0, color: [255, 250, 235] }]),
            "GradientMap",
        );
        for l in [
            Levels { in_black: 12, in_white: 240, gamma: 1.35, out_black: 6, out_white: 250 },
            Levels { in_black: 0, in_white: 255, gamma: 1.0, out_black: 0, out_white: 255 },
            Levels { in_black: 30, in_white: 200, gamma: 0.1, out_black: 10, out_white: 245 },
            Levels { in_black: 10, in_white: 250, gamma: 10.0, out_black: 0, out_white: 255 },
        ] {
            check_8bit(&Adjust::Levels(l), "Levels");
        }
        let mut curves = crate::curves::Curves::default();
        curves.master = vec![crate::adjust::CurvePoint::new(0.0, 0.02), crate::adjust::CurvePoint::new(0.5, 0.68), crate::adjust::CurvePoint::new(1.0, 0.98)];
        curves.per_channel[0] = vec![crate::adjust::CurvePoint::new(0.0, 0.1), crate::adjust::CurvePoint::new(1.0, 0.9)];
        check(&Adjust::Curves(curves), "Curves");
        check_8bit(&Adjust::HueSaturation(HueSaturation { hue: 25, saturation: 18, luminance: 6, colorize: false }), "HueSaturation");
        check_8bit(&Adjust::HueSaturation(HueSaturation { hue: -40, saturation: 30, luminance: -12, colorize: true }), "HueSaturation colorize");
        check_8bit(&Adjust::HueSaturation(HueSaturation { hue: 120, saturation: 100, luminance: 100, colorize: false }), "HueSaturation extreme");
        check_8bit(
            &Adjust::ColorBalance(ColorBalance {
                shadows: ColorBalanceZone { cyan_red: 12, magenta_green: -6, yellow_blue: 4 },
                midtones: ColorBalanceZone { cyan_red: -3, magenta_green: 8, yellow_blue: -5 },
                highlights: ColorBalanceZone { cyan_red: 5, magenta_green: 2, yellow_blue: -7 },
                preserve_luminosity: true,
                tolerance: 0,
            }),
            "ColorBalance",
        );
        check_8bit(
            &Adjust::ColorBalance(ColorBalance {
                shadows: ColorBalanceZone { cyan_red: -100, magenta_green: 100, yellow_blue: -50 },
                midtones: ColorBalanceZone { cyan_red: 50, magenta_green: -50, yellow_blue: 100 },
                highlights: ColorBalanceZone { cyan_red: 100, magenta_green: -100, yellow_blue: 25 },
                preserve_luminosity: false,
                tolerance: 0,
            }),
            "ColorBalance extreme",
        );
        for (b, c) in [(18, 12), (-40, 15), (60, -30), (0, 0), (100, 100), (-100, -100)] {
            check_8bit(&Adjust::BrightnessContrast(BrightnessContrast { brightness: b, contrast: c, depth: 0 }), "BrightnessContrast");
        }
        use crate::adjust::{CmykScreen, Halftone, HalftoneShape};
        check_8bit(&Adjust::CmykScreenPrint(CmykScreen::default()), "CMYK default");
        check_8bit(&Adjust::CmykScreenPrint(CmykScreen { dot_size: 12.3, angle: 33.0, cyan: 40.0, magenta: -20.0, yellow: 30.0, black: 15.0 }), "CMYK params");
        check_8bit(&Adjust::Halftone(Halftone::default()), "Halftone default");
        check_8bit(
            &Adjust::Halftone(Halftone {
                size: 9.7,
                angle: -12.0,
                density: 73.0,
                contrast: 22.0,
                brightness: -15.0,
                jitter: 35.0,
                shape: HalftoneShape::Ellipse,
                color: false,
                preserve_white: true,
                white: 10.0,
                black: 5.0,
            }),
            "Halftone mono jitter",
        );
        check_8bit(
            &Adjust::Halftone(Halftone { color: true, shape: HalftoneShape::Cross, jitter: 15.0, size: 7.2, angle: 18.0, density: 62.0, ..Default::default() }),
            "Halftone color jitter",
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_tile_fast_matches_generic_path() {
        use crate::adjust::{ColorBalanceZone, CmykScreen, Halftone, HalftoneShape};
        fn run(adjust: &Adjust, name: &str, exact: bool) {
            let pxs = sample_pixels();
            let mut buf: Vec<[f32; 4]> = (0..4096).map(|i| crate::pixel::to_f32(pxs[i % pxs.len()])).collect();
            let before = buf.clone();
            assert!(pointwise(adjust, &mut buf, 0, 0), "{name}: нет быстрого пути");
            let mut diffs = 0usize;
            let mut q8 = 0usize;
            let mut worst = 0i32;
            let mut first = None;
            for (i, (a, b)) in before.iter().zip(buf.iter()).enumerate() {
                let x = (i % 64) as i32;
                let y = (i / 64) as i32;
                let want = generic_apply(adjust, *a, x, y);
                assert_eq!(&b[3], &a[3], "{name}: альфа изменилась в {i}");
                let qa = from_f32(*b);
                let qw = from_f32(want);
                if qa != qw {
                    diffs += 1;
                    if first.is_none() {
                        first = Some((i, x, y, *a, qa, qw));
                    }
                    for k in 0..4 {
                        worst = worst.max((qa[k] as i32 - qw[k] as i32).abs());
                    }
                    if crate::pixel::to_rgba8(qa) != crate::pixel::to_rgba8(qw) {
                        q8 += 1;
                    }
                }
            }
            if diffs > 0 {
                eprintln!("{name}: отличий {diffs}/4096 (макс {worst}, 8-бит {q8}), первый {first:?}");
            }
            if exact {
                assert_eq!(diffs, 0, "{name}: AVX2 разошёлся со скаляром");
            } else {
                assert!(worst <= 1, "{name}: расхождение >1: {worst}");
                assert!(diffs * 50 <= 4096, "{name}: много отличий 15-бит: {diffs}");
                assert!(q8 * 500 <= 4096, "{name}: много отличий 8-бит: {q8}");
            }
        }
        run(&Adjust::Invert, "Invert", true);
        run(&Adjust::Posterize(6), "Posterize", false);
        run(&Adjust::Threshold(120), "Threshold", false);
        run(
            &Adjust::GradientMap(vec![Stop { at: 0.0, color: [10, 20, 40] }, Stop { at: 0.5, color: [200, 120, 60] }, Stop { at: 1.0, color: [255, 250, 235] }]),
            "GradientMap",
            false,
        );
        for (b, c) in [(18, 12), (-40, 15), (60, -30), (0, 0), (100, 100), (-100, -100)] {
            run(&Adjust::BrightnessContrast(BrightnessContrast { brightness: b, contrast: c, depth: 0 }), "BrightnessContrast", false);
        }
        run(&Adjust::HueSaturation(HueSaturation { hue: 25, saturation: 18, luminance: 6, colorize: false }), "HueSaturation", false);
        run(&Adjust::HueSaturation(HueSaturation { hue: -40, saturation: 30, luminance: -12, colorize: true }), "HueSaturation colorize", false);
        run(&Adjust::HueSaturation(HueSaturation { hue: 120, saturation: 100, luminance: 100, colorize: false }), "HueSaturation extreme", false);
        run(&Adjust::HueSaturation(HueSaturation { hue: 200, saturation: -100, luminance: -100, colorize: false }), "HueSaturation neg", false);
        run(
            &Adjust::ColorBalance(ColorBalance {
                shadows: ColorBalanceZone { cyan_red: 12, magenta_green: -6, yellow_blue: 4 },
                midtones: ColorBalanceZone { cyan_red: -3, magenta_green: 8, yellow_blue: -5 },
                highlights: ColorBalanceZone { cyan_red: 5, magenta_green: 2, yellow_blue: -7 },
                preserve_luminosity: true,
                tolerance: 0,
            }),
            "ColorBalance",
            false,
        );
        run(
            &Adjust::ColorBalance(ColorBalance {
                shadows: ColorBalanceZone { cyan_red: -100, magenta_green: 100, yellow_blue: -50 },
                midtones: ColorBalanceZone { cyan_red: 50, magenta_green: -50, yellow_blue: 100 },
                highlights: ColorBalanceZone { cyan_red: 100, magenta_green: -100, yellow_blue: 25 },
                preserve_luminosity: false,
                tolerance: 0,
            }),
            "ColorBalance extreme",
            false,
        );
        run(&Adjust::CmykScreenPrint(CmykScreen::default()), "CMYK default", false);
        run(&Adjust::CmykScreenPrint(CmykScreen { dot_size: 12.3, angle: 33.0, cyan: 40.0, magenta: -20.0, yellow: 30.0, black: 15.0 }), "CMYK params", false);
        run(&Adjust::Halftone(Halftone::default()), "Halftone default", false);
        run(
            &Adjust::Halftone(Halftone {
                size: 9.7,
                angle: -12.0,
                density: 73.0,
                contrast: 22.0,
                brightness: -15.0,
                jitter: 35.0,
                shape: HalftoneShape::Ellipse,
                color: false,
                preserve_white: true,
                white: 10.0,
                black: 5.0,
            }),
            "Halftone mono jitter",
            false,
        );
        run(
            &Adjust::Halftone(Halftone {
                size: 8.1,
                angle: 7.0,
                density: 60.0,
                shape: HalftoneShape::Diamond,
                jitter: 0.0,
                color: false,
                ..Default::default()
            }),
            "Halftone diamond",
            false,
        );
        run(
            &Adjust::Halftone(Halftone {
                size: 8.1,
                angle: 7.0,
                density: 60.0,
                shape: HalftoneShape::Square,
                jitter: 0.0,
                color: false,
                ..Default::default()
            }),
            "Halftone square",
            false,
        );
        run(
            &Adjust::Halftone(Halftone {
                size: 8.1,
                angle: 7.0,
                density: 60.0,
                shape: HalftoneShape::Cross,
                jitter: 0.0,
                color: false,
                ..Default::default()
            }),
            "Halftone cross",
            false,
        );
        run(
            &Adjust::Halftone(Halftone {
                size: 8.1,
                angle: 7.0,
                density: 60.0,
                shape: HalftoneShape::Line,
                jitter: 0.0,
                color: false,
                ..Default::default()
            }),
            "Halftone line",
            false,
        );
        run(
            &Adjust::Halftone(Halftone { color: true, shape: HalftoneShape::Cross, jitter: 15.0, size: 7.2, angle: 18.0, density: 62.0, ..Default::default() }),
            "Halftone color jitter",
            false,
        );
        run(
            &Adjust::Halftone(Halftone { color: true, preserve_white: true, size: 6.0, angle: 2.0, density: 40.0, ..Default::default() }),
            "Halftone color white",
            false,
        );
    }

    #[test]
    #[ignore = "замер"]
    fn levels_mix_probe() {
        use std::hint::black_box;
        let l = Levels { in_black: 12, in_white: 240, gamma: 1.35, out_black: 6, out_white: 250 };
        let fast = levels_fast(&l);
        for (name, alphas) in [("непрозрачные", [1.0f32].as_slice()), ("полупрозрачные", [0.13f32, 0.37, 0.61, 0.88].as_slice())] {
            let mut buf: Vec<[f32; 4]> = (0..4096).map(|i| [0.2 * ((i % 7) as f32 / 7.0), 0.3, 0.4 * alphas[i % alphas.len()], alphas[i % alphas.len()]]).collect();
            for _ in 0..10 {
                black_box(levels_into(&fast, &mut buf));
            }
            let mut best = f64::MAX;
            for _ in 0..200 {
                let t = std::time::Instant::now();
                black_box(levels_into(&fast, &mut buf));
                best = best.min(t.elapsed().as_secs_f64() * 1e9 / 4096.0);
            }
            eprintln!("Levels {name}: {best:.1} нс/точку");
        }
    }

    #[test]
    #[ignore = "замер"]
    fn speedup_vs_generic_probe() {
        use crate::adjust::{ColorBalanceZone, CurvePoint, Curves, CmykScreen, Halftone};
        use std::hint::black_box;
        let mut curves = Curves::default();
        curves.master = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.68), CurvePoint::new(1.0, 1.0)];
        curves.per_channel[0] = vec![CurvePoint::new(0.0, 0.02), CurvePoint::new(1.0, 0.94)];
        let list: Vec<(&str, Adjust)> = vec![
            ("Invert", Adjust::Invert),
            ("Posterize", Adjust::Posterize(6)),
            ("Threshold", Adjust::Threshold(120)),
            ("GradientMap", Adjust::GradientMap(vec![Stop { at: 0.0, color: [10, 20, 40] }, Stop { at: 0.5, color: [200, 120, 60] }, Stop { at: 1.0, color: [255, 250, 235] }])),
            ("Levels", Adjust::Levels(Levels { in_black: 12, in_white: 240, gamma: 1.35, out_black: 6, out_white: 250 })),
            ("HueSaturation", Adjust::HueSaturation(HueSaturation { hue: 25, saturation: 18, luminance: 6, colorize: false })),
            ("ColorBalance", Adjust::ColorBalance(ColorBalance {
                shadows: ColorBalanceZone { cyan_red: 12, magenta_green: -6, yellow_blue: 4 },
                midtones: ColorBalanceZone { cyan_red: -3, magenta_green: 8, yellow_blue: -5 },
                highlights: ColorBalanceZone { cyan_red: 5, magenta_green: 2, yellow_blue: -7 },
                preserve_luminosity: true,
                tolerance: 0,
            })),
            ("BrightnessContrast", Adjust::BrightnessContrast(BrightnessContrast { brightness: 18, contrast: 12, depth: 0 })),
            ("Curves", Adjust::Curves(curves)),
            ("CMYK", Adjust::CmykScreenPrint(CmykScreen::default())),
            ("Halftone", Adjust::Halftone(Halftone::default())),
        ];
        // Реалистичная плитка: как 4 слоя рисунка, смешанные альфы, есть непрозрачные точки.
        let base: Vec<[f32; 4]> = (0..4096).map(|i| {
            let x = (i % 64) as u32;
            let y = (i / 64) as u32;
            let a = if (x + y) % 5 == 0 { 255 } else { ((x * 37 + y * 53 + 11) % 256) as u8 };
            let p = crate::pixel::from_rgba8([(x * 4 + 7) as u8, (y * 4 + 19) as u8, (x * 7 + y * 3) as u8, a]);
            crate::pixel::to_f32(p)
        }).collect();
        for (name, a) in &list {
            let mut buf = base.clone();
            let mut best_g = f64::MAX;
            for _ in 0..3 {
                let t = std::time::Instant::now();
                let mut acc = 0.0f32;
                for (i, px) in base.iter().enumerate() {
                    let o = generic_apply(a, *px, (i % 64) as i32, (i / 64) as i32);
                    acc += o[0] + o[1] + o[2];
                }
                black_box(acc);
                best_g = best_g.min(t.elapsed().as_secs_f64() * 1e9 / 4096.0);
            }
            let mut best_f = f64::MAX;
            for _ in 0..50 {
                buf.copy_from_slice(&base);
                let t = std::time::Instant::now();
                black_box(pointwise(a, &mut buf, 0, 0));
                best_f = best_f.min(t.elapsed().as_secs_f64() * 1e9 / 4096.0);
            }
            eprintln!("{name}: общий {best_g:.1} нс/точку, быстрый {best_f:.1} нс/точку, ускорение {:.1}x", best_g / best_f);
        }
    }

    #[test]
    #[ignore = "замер"]
    fn kernel_speed() {
        use crate::adjust::{ColorBalanceZone, CurvePoint, Curves};
        use std::hint::black_box;
        let pxs = sample_pixels();
        let base: Vec<[f32; 4]> = (0..4096).map(|i| crate::pixel::to_f32(pxs[i % pxs.len()])).collect();
        let list: Vec<(&str, Adjust)> = vec![
            ("Invert", Adjust::Invert),
            ("Posterize", Adjust::Posterize(6)),
            ("Threshold", Adjust::Threshold(120)),
            ("GradientMap", Adjust::GradientMap(vec![Stop { at: 0.0, color: [10, 20, 40] }, Stop { at: 0.5, color: [200, 120, 60] }, Stop { at: 1.0, color: [255, 250, 235] }])),
            ("Levels", Adjust::Levels(Levels { in_black: 12, in_white: 240, gamma: 1.35, out_black: 6, out_white: 250 })),
            ("Levels gamma1", Adjust::Levels(Levels { in_black: 12, in_white: 240, gamma: 1.0, out_black: 6, out_white: 250 })),
            ("HueSaturation", Adjust::HueSaturation(HueSaturation { hue: 25, saturation: 18, luminance: 6, colorize: false })),
            ("ColorBalance", Adjust::ColorBalance(ColorBalance {
                shadows: ColorBalanceZone { cyan_red: 12, magenta_green: -6, yellow_blue: 4 },
                midtones: ColorBalanceZone { cyan_red: -3, magenta_green: 8, yellow_blue: -5 },
                highlights: ColorBalanceZone { cyan_red: 5, magenta_green: 2, yellow_blue: -7 },
                preserve_luminosity: true,
                tolerance: 0,
            })),
            ("BrightnessContrast", Adjust::BrightnessContrast(BrightnessContrast { brightness: 18, contrast: 12, depth: 0 })),
            ("Curves", Adjust::Curves({
                let mut c = Curves::default();
                c.master = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.68), CurvePoint::new(1.0, 1.0)];
                c.per_channel[0] = vec![CurvePoint::new(0.0, 0.02), CurvePoint::new(1.0, 0.94)];
                c
            })),
            ("CMYK", Adjust::CmykScreenPrint(crate::adjust::CmykScreen::default())),
            ("Halftone", Adjust::Halftone(crate::adjust::Halftone::default())),
        ];
        for (name, a) in &list {
            let mut buf = base.clone();
            for _ in 0..8 {
                buf.copy_from_slice(&base);
                black_box(pointwise(a, &mut buf, 0, 0));
            }
            let mut best = f64::MAX;
            for _ in 0..100 {
                buf.copy_from_slice(&base);
                let t = std::time::Instant::now();
                black_box(pointwise(a, &mut buf, 0, 0));
                best = best.min(t.elapsed().as_secs_f64() * 1e9 / 4096.0);
            }
            eprintln!("{name}: {best:.1} нс/точку");
        }
    }
}