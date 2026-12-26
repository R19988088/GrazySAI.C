//! «Кривые» (Photoshop/C3): общая (мастер) кривая по всем каналам и отдельные кривые R, G, B.
//! Кривая — натуральный кубический сплайн по узлам (как в PhotoCraft и C3): монотонность не
//! навязывается, значения зажимаются в 0…1. Для точки сначала применяется кривая канала, затем
//! общая — как в PhotoCraft (`tone_luts`).
//!
//! Таблица на 15-битную прямую составляющую (`ONE + 1` значений) собирается один раз на
//! параметры и кэшируется: на пиксель остаётся один целочисленный индекс и округление.

use crate::pixel::{Px, ONE};
use std::sync::{Arc, Mutex, OnceLock};

/// Значений в таблице прямой составляющей: 0…ONE включительно.
pub const LUT_LEN: usize = ONE as usize + 1;

/// Узел кривой: вход и выход 0…1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurvePoint {
    pub input: f32,
    pub output: f32,
}

impl CurvePoint {
    pub const fn new(input: f32, output: f32) -> Self {
        Self { input, output }
    }
}

/// Общая кривая и кривые отдельных каналов (R, G, B).
#[derive(Clone, Debug, PartialEq)]
pub struct Curves {
    pub master: Vec<CurvePoint>,
    pub per_channel: [Vec<CurvePoint>; 3],
}

impl Default for Curves {
    fn default() -> Self {
        Self {
            master: identity_points(),
            per_channel: [identity_points(), identity_points(), identity_points()],
        }
    }
}

/// Прямая из двух концов — тождественная кривая.
pub fn identity_points() -> Vec<CurvePoint> {
    vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(1.0, 1.0)]
}

/// Тождественная ли кривая: ровно две точки (0,0) и (1,1).
pub fn is_identity_curve(points: &[CurvePoint]) -> bool {
    let Ok([a, b]) = <&[CurvePoint; 2]>::try_from(points) else {
        return false;
    };
    a.input == 0.0 && a.output == 0.0 && b.input == 1.0 && b.output == 1.0
}

/// Привести узлы к допустимому виду: конечные числа, 0…1, по возрастанию входа, без дублей.
pub fn sanitize(points: &[CurvePoint]) -> Vec<CurvePoint> {
    let mut pts: Vec<CurvePoint> = points
        .iter()
        .filter(|p| p.input.is_finite() && p.output.is_finite())
        .map(|p| CurvePoint::new(p.input.clamp(0.0, 1.0), p.output.clamp(0.0, 1.0)))
        .collect();
    pts.sort_by(|a, b| a.input.total_cmp(&b.input));
    pts.dedup_by(|b, a| (a.input - b.input).abs() < 1e-6);
    if pts.len() < 2 {
        identity_points()
    } else {
        pts
    }
}

/// Наклоны и вторые производные натурального сплайна по узлам `xs`, `ys`.
fn spline_second_derivatives(xs: &[f64], ys: &[f64]) -> Vec<f64> {
    let n = xs.len();
    let mut m = vec![0.0; n];
    if n <= 2 {
        return m;
    }
    // Правые части и трёхдиагональная система для внутренних узлов.
    let mut c = vec![0.0; n]; // поддиагональ (модифицированная)
    let mut d = vec![0.0; n];
    for i in 1..n - 1 {
        let h0 = xs[i] - xs[i - 1];
        let h1 = xs[i + 1] - xs[i];
        let rhs = 6.0 * ((ys[i + 1] - ys[i]) / h1 - (ys[i] - ys[i - 1]) / h0);
        let a = h0;
        let b = 2.0 * (h0 + h1);
        let k = h1;
        let denom = b - a * c[i - 1];
        c[i] = k / denom;
        d[i] = (rhs - a * d[i - 1]) / denom;
    }
    for i in (1..n - 1).rev() {
        m[i] = d[i] - c[i] * m[i + 1];
    }
    m
}

/// Значения кривой в `n` равномерных точках 0…1 (включительно), как в PhotoCraft:
/// натуральный сплайн по узлам, за пределами крайних узлов — константа, результат 0…1.
pub fn curve_samples(points: &[CurvePoint], out: &mut [f32]) {
    let n = out.len();
    if n == 0 {
        return;
    }
    let pts = sanitize(points);
    if is_identity_curve(&pts) {
        let k = (n - 1).max(1) as f32;
        for (i, v) in out.iter_mut().enumerate() {
            *v = i as f32 / k;
        }
        return;
    }
    let xs: Vec<f64> = pts.iter().map(|p| p.input as f64).collect();
    let ys: Vec<f64> = pts.iter().map(|p| p.output as f64).collect();
    let m = spline_second_derivatives(&xs, &ys);
    let segs = xs.len() - 1;
    let last = (n - 1).max(1) as f64;
    let mut seg = 0usize;
    for (i, v) in out.iter_mut().enumerate() {
        let x = i as f64 / last;
        let y = if x <= xs[0] {
            ys[0]
        } else if x >= xs[segs] {
            ys[segs]
        } else {
            while seg + 1 < segs && x > xs[seg + 1] {
                seg += 1;
            }
            let h = xs[seg + 1] - xs[seg];
            let a = xs[seg + 1] - x;
            let b = x - xs[seg];
            ys[seg] * a / h
                + ys[seg + 1] * b / h
                + ((a * a * a - h * h * a) * m[seg] + (b * b * b - h * h * b) * m[seg + 1]) / (6.0 * h)
        };
        *v = y.clamp(0.0, 1.0) as f32;
    }
}

/// Быстрое вычисление значения кривой в произвольной точке (для LUT «小p»: сначала мастер,
/// затем кривая канала, как в C3). Сплайн строится один раз.
pub(crate) struct CurveFn {
    xs: Vec<f64>,
    ys: Vec<f64>,
    m: Vec<f64>,
}

impl CurveFn {
    pub(crate) fn new(points: &[CurvePoint]) -> Self {
        let pts = sanitize(points);
        let xs: Vec<f64> = pts.iter().map(|p| p.input as f64).collect();
        let ys: Vec<f64> = pts.iter().map(|p| p.output as f64).collect();
        let m = spline_second_derivatives(&xs, &ys);
        Self { xs, ys, m }
    }

    pub(crate) fn at(&self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0) as f64;
        let n = self.xs.len();
        if n == 0 {
            return 0.0;
        }
        if n == 1 {
            return self.ys[0].clamp(0.0, 1.0) as f32;
        }
        let y = if x <= self.xs[0] {
            self.ys[0]
        } else if x >= self.xs[n - 1] {
            self.ys[n - 1]
        } else {
            let mut lo = 0usize;
            while lo + 2 < n && x > self.xs[lo + 1] {
                lo += 1;
            }
            let h = self.xs[lo + 1] - self.xs[lo];
            let a = self.xs[lo + 1] - x;
            let b = x - self.xs[lo];
            self.ys[lo] * a / h
                + self.ys[lo + 1] * b / h
                + ((a * a * a - h * h * a) * self.m[lo] + (b * b * b - h * h * b) * self.m[lo + 1]) / (6.0 * h)
        };
        y.clamp(0.0, 1.0) as f32
    }
}

/// Готовая таблица кривых: три таблицы по `LUT_LEN` значений 0…ONE (вход → выход).
#[derive(Debug)]
pub struct CurveLuts {
    pub lut: Box<[u16]>,
    /// Та же таблица плюс одна нулевая позиция для безопасного AVX2-gather (читает 32 бита
    /// по 16-битному индексу; в младших 16 битах — значение таблицы).
    pub(crate) gather: Box<[u16]>,
}

impl CurveLuts {
    pub fn at(&self, channel: usize, straight: usize) -> u16 {
        self.lut[channel.min(2) * LUT_LEN + straight.min(LUT_LEN - 1)]
    }

    /// Точка после кривых. Прямая составляющая квантуется в 15 бит (`k = round(p/a * ONE)`),
    /// затем выход умножается на альфу и округляется — то же самое делает шейдер на видеокарте.
    #[inline]
    pub fn apply_px(&self, p: Px) -> Px {
        let a = p[3] as u32;
        if a == 0 {
            return p;
        }
        let one = ONE as u32;
        if a == one {
            return [
                self.at(0, p[0] as usize),
                self.at(1, p[1] as usize),
                self.at(2, p[2] as usize),
                p[3],
            ];
        }
        let half = one / 2;
        // Точный эквивалент деления `(pi·ONE + a/2) / a`: n ≤ 2^30, ошибка f64-умножения
        // на 1/a меньше 1e-11, а расстояние до целого у нецелой дроби не меньше 1/a ≥ 1/32768.
        let inv_a = 1.0 / a as f64;
        let num_k = one as f64;
        let half_a = (a / 2) as f64;
        let q = |ch: usize, v: u16| -> u16 {
            let pi = (v as u32).min(a);
            // Отсечение к нулю у неотрицательного f64 = floor; без libm-вызова floor.
            let k = (((pi as f64) * num_k + half_a) * inv_a + 1e-9) as u32;
            let k = k.min(one) as usize;
            let o = self.at(ch, k) as u32;
            ((o * a + half) >> 15) as u16
        };
        [q(0, p[0]), q(1, p[1]), q(2, p[2]), p[3]]
    }
}

fn sample_master(table: &[f32], x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0) * (LUT_LEN as f32 - 1.0);
    let i = (x.floor() as usize).min(LUT_LEN - 2);
    let f = x - i as f32;
    table[i] + (table[i + 1] - table[i]) * f
}

/// Собрать таблицы кривых для параметров.
pub fn build_luts(c: &Curves) -> Arc<CurveLuts> {
    let m_pts = sanitize(&c.master);
    let m_ident = is_identity_curve(&m_pts);
    let mut master = vec![0.0f32; LUT_LEN];
    if m_ident {
        for (i, v) in master.iter_mut().enumerate() {
            *v = i as f32 / ONE as f32;
        }
    } else {
        curve_samples(&m_pts, &mut master);
    }
    let mut lut = vec![0u16; 3 * LUT_LEN];
    let mut base = vec![0.0f32; LUT_LEN];
    for ch in 0..3 {
        let pts = sanitize(&c.per_channel[ch]);
        let dst = &mut lut[ch * LUT_LEN..(ch + 1) * LUT_LEN];
        if is_identity_curve(&pts) {
            if m_ident {
                for (k, v) in dst.iter_mut().enumerate() {
                    *v = k as u16;
                }
            } else {
                for (k, v) in dst.iter_mut().enumerate() {
                    *v = (master[k].clamp(0.0, 1.0) * ONE as f32 + 0.5) as u16;
                }
            }
        } else {
            curve_samples(&pts, &mut base);
            if m_ident {
                for (k, v) in dst.iter_mut().enumerate() {
                    *v = (base[k].clamp(0.0, 1.0) * ONE as f32 + 0.5) as u16;
                }
            } else {
                for (k, v) in dst.iter_mut().enumerate() {
                    let y = sample_master(&master, base[k]);
                    *v = (y.clamp(0.0, 1.0) * ONE as f32 + 0.5) as u16;
                }
            }
        }
    }
    let mut gather = Vec::with_capacity(lut.len() + 1);
    gather.extend_from_slice(&lut);
    gather.push(0);
    Arc::new(CurveLuts { lut: lut.into_boxed_slice(), gather: gather.into_boxed_slice() })
}

/// Кэш последних таблиц: перетаскивание узлов каждый кадр меняет параметры, а несколько
/// слоёв «Кривые» в документе живут одновременно.
pub fn curve_luts(c: &Curves) -> Arc<CurveLuts> {
    static CACHE: OnceLock<Mutex<Vec<(Curves, Arc<CurveLuts>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, luts)) = guard.iter().find(|(k, _)| k == c) {
            return luts.clone();
        }
    }
    let luts = build_luts(c);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    // Перепроверить: пока считали, другой поток мог положить те же параметры.
    if let Some((_, hit)) = guard.iter().find(|(k, _)| k == c) {
        return hit.clone();
    }
    if guard.len() >= 8 {
        guard.remove(0);
    }
    guard.push((c.clone(), luts.clone()));
    luts
}

/// Тождественны ли все четыре кривые.
pub fn is_identity(c: &Curves) -> bool {
    is_identity_curve(&c.master) && c.per_channel.iter().all(|p| is_identity_curve(p))
}

/// Значения выбранной кривой для графика в интерфейсе (256 точек).
pub fn preview_samples(points: &[CurvePoint]) -> [f32; 256] {
    let mut out = [0.0f32; 256];
    curve_samples(points, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_luts_are_exact() {
        let luts = build_luts(&Curves::default());
        for ch in 0..3 {
            for k in [0usize, 1, 1234, 16384, 32767, 32768] {
                assert_eq!(luts.at(ch, k) as usize, k);
            }
        }
        let mut out = [0.0f32; 5];
        curve_samples(&identity_points(), &mut out);
        assert_eq!(out, [0.0, 0.25, 0.5, 0.75, 1.0]);
    }

    #[test]
    fn global_and_channel_curves_compose_channel_first_then_master() {
        let mut c = Curves::default();
        // Канал R: x^2 (через узел 0.5 → 0.25, прямой сплайн даст близко к этому)
        c.per_channel[0] = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.25), CurvePoint::new(1.0, 1.0)];
        // Мастер: инверсия
        c.master = vec![CurvePoint::new(0.0, 1.0), CurvePoint::new(1.0, 0.0)];
        let luts = build_luts(&c);
        let mid = (ONE / 2) as u16;
        let px = luts.apply_px([mid, mid, mid, ONE as u16]);
        // G, B прошли только инверсию: 0.5 → 0.5; R: 0.5 → 0.25 → мастер 0.75.
        assert!((px[0] as i32 - (ONE as i32 * 3 / 4)).abs() <= 2, "R={}", px[0]);
        assert!((px[1] as i32 - ONE as i32 / 2).abs() <= 2);
        assert!((px[2] as i32 - ONE as i32 / 2).abs() <= 2);
        // Непрозрачность сохраняется, нулевая альфа — без изменений.
        assert_eq!(px[3], ONE as u16);
        assert_eq!(luts.apply_px([0, 0, 0, 0]), [0, 0, 0, 0]);
        // Полупрозрачный пиксель: альфа та же, цвет прямой не выше альфы.
        let half = (ONE / 2) as u16;
        let semi = luts.apply_px([half / 2, half, 0, half]);
        assert_eq!(semi[3], half);
        assert!(semi[0] <= half && semi[1] <= half);
    }

    #[test]
    fn sanitize_orders_and_clamps() {
        let pts = vec![CurvePoint::new(1.5, -0.2), CurvePoint::new(0.5, 0.7), CurvePoint::new(0.5, 0.6), CurvePoint::new(0.0, 0.1)];
        let s = sanitize(&pts);
        assert_eq!(s, vec![CurvePoint::new(0.0, 0.1), CurvePoint::new(0.5, 0.7), CurvePoint::new(1.0, 0.0)]);
        assert_eq!(sanitize(&[CurvePoint::new(0.3, 0.3)]), identity_points());
    }
}