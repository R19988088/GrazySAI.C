//! Узор, снятый с холста пипеткой (как `ColorPattern` в PhotoCraft).
//!
//! Квадрат пикселей straight RGBA; его длинная сторона растягивается на диаметр каждого
//! отпечатка. Отпечаток берёт из узора цвет и альфу: альфа узора умножает покрытие отпечатка,
//! поэтому прозрачные места образца не красятся, а форма мазка повторяет образец.

use std::sync::Arc;

/// Снятый с холста образец пикселей (straight RGBA, 0..=1).
#[derive(Clone, Debug, PartialEq)]
pub struct ColorPattern {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[[f32; 4]]>,
}

impl ColorPattern {
    /// Образец из straight RGBA8 (как отдаёт проба холста).
    pub fn from_rgba8(width: u32, height: u32, rgba: &[[u8; 4]]) -> Self {
        let pixels: Vec<[f32; 4]> = rgba.iter().map(|p| [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0, p[3] as f32 / 255.0]).collect();
        Self { width, height, pixels: pixels.into() }
    }

    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= 2048
            && self.height <= 2048
            && self.pixels.len() == self.width as usize * self.height as usize
            && self.pixels.iter().all(|p| p.iter().all(|v| v.is_finite()) && (0.0..=1.0).contains(&p[3]))
    }

    /// Средний цвет образца (как у PhotoCraft): RGB — среднее, взвешенное по альфе (прозрачные
    /// места не темнят), альфа — среднее покрытие. Полностью прозрачный образец даёт нули.
    pub fn average(&self) -> [f32; 4] {
        let mut sum = [0.0f64; 3];
        let mut alpha = 0.0f64;
        for p in self.pixels.iter() {
            let a = if p[3].is_finite() { p[3].clamp(0.0, 1.0) } else { 0.0 };
            if a <= 0.0 || p[..3].iter().any(|v| !v.is_finite()) {
                continue;
            }
            let a = f64::from(a);
            for i in 0..3 {
                sum[i] += f64::from(p[i]) * a;
            }
            alpha += a;
        }
        if self.pixels.is_empty() || alpha <= 0.0 {
            return [0.0; 4];
        }
        [
            (sum[0] / alpha) as f32,
            (sum[1] / alpha) as f32,
            (sum[2] / alpha) as f32,
            (alpha / self.pixels.len() as f64) as f32,
        ]
    }

    /// Пять выборок с весом по альфе (как в C3 / PhotoCraft): покрытие берёт альфу центра,
    /// цвет — среднее центра и четырёх соседей ±1 px.
    pub fn sample_pigment(&self, x: f32, y: f32) -> [f32; 4] {
        let center = self.sample(x, y);
        if center[3] <= 0.0001 {
            return center;
        }
        let mut sum = [center[0] * center[3] * 4.0, center[1] * center[3] * 4.0, center[2] * center[3] * 4.0];
        let mut weight = center[3] * 4.0;
        let hx = self.width as f32 * 0.5;
        let hy = self.height as f32 * 0.5;
        for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
            let p = self.sample((x + dx).clamp(-hx + 0.5, hx - 0.5), (y + dy).clamp(-hy + 0.5, hy - 0.5));
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        [sum[0] / weight.max(0.0001), sum[1] / weight.max(0.0001), sum[2] / weight.max(0.0001), center[3]]
    }

    /// Билинейная выборка в координатах образца (центр — (0, 0), пиксельные центры — на +0.5).
    pub fn sample(&self, x: f32, y: f32) -> [f32; 4] {
        let (x, y) = (x + self.width as f32 * 0.5 - 0.5, y + self.height as f32 * 0.5 - 0.5);
        if x < -0.5 || y < -0.5 || x >= self.width as f32 - 0.5 || y >= self.height as f32 - 0.5 {
            return [0.0; 4];
        }
        let (x, y) = (x.max(0.0), y.max(0.0));
        let (ix, iy) = (x.floor() as u32, y.floor() as u32);
        let at = |xx: u32, yy: u32| {
            self.pixels.get((yy.min(self.height.saturating_sub(1)) * self.width + xx.min(self.width.saturating_sub(1))) as usize).copied().unwrap_or([0.0; 4])
        };
        let a = at(ix, iy);
        let b = at(ix + 1, iy);
        let c = at(ix, iy + 1);
        let d = at(ix + 1, iy + 1);
        std::array::from_fn(|i| (a[i] + (b[i] - a[i]) * x.fract()) * (1.0 - y.fract()) + (c[i] + (d[i] - c[i]) * x.fract()) * y.fract())
    }
}

/// Ось билинейной выборки образца, посчитанная заранее для столбца/строки отпечатка.
#[derive(Clone, Copy, Default)]
struct PatternAxis {
    valid: bool,
    i0: usize,
    i1: usize,
    f: f32,
}

#[inline]
fn pattern_axis(value: f32, size: u32) -> PatternAxis {
    let s = size as f32;
    let p = value + s * 0.5 - 0.5;
    if p < -0.5 || p >= s - 0.5 {
        return PatternAxis::default();
    }
    let p = p.max(0.0);
    let i = p.floor() as u32;
    let last = size.saturating_sub(1);
    PatternAxis { valid: true, i0: i.min(last) as usize, i1: (i + 1).min(last) as usize, f: p.fract() }
}

/// План выборок на один отпечаток (как `PatternDab` в PhotoCraft): состояния осей для центра и
/// четырёх выборок ±1 px считаются заранее на строку и столбец, в цикле по пикселям — только
/// таблицы. Совпадает с [`ColorPattern::sample_pigment`] бит в бит.
pub(crate) struct PatternDab {
    cols_c: Vec<PatternAxis>,
    cols_k: Vec<PatternAxis>,
    cols_l: Vec<PatternAxis>,
    cols_r: Vec<PatternAxis>,
    rows_c: Vec<PatternAxis>,
    rows_k: Vec<PatternAxis>,
    rows_u: Vec<PatternAxis>,
    rows_d: Vec<PatternAxis>,
    pwidth: usize,
}

/// Четыре состояния строки для одного ряда отпечатка.
#[derive(Clone, Copy)]
pub(crate) struct PatternRow {
    c: PatternAxis,
    k: PatternAxis,
    u: PatternAxis,
    d: PatternAxis,
}

impl PatternDab {
    /// `rect` — прямоугольник (x0, y0, ширина, высота) на холсте; `cx, cy` — центр отпечатка;
    /// `scale` — во сколько пикселей холста превращается пиксель образца.
    pub(crate) fn new(pattern: &ColorPattern, x0: i32, y0: i32, width: usize, height: usize, cx: f32, cy: f32, scale: f32) -> Self {
        let (pw, ph) = (pattern.width, pattern.height);
        let (hx, hy) = (pw as f32 * 0.5, ph as f32 * 0.5);
        let (lo_x, hi_x) = (-hx + 0.5, hx - 0.5);
        let (lo_y, hi_y) = (-hy + 0.5, hy - 0.5);
        let mut cols_c = Vec::with_capacity(width);
        let mut cols_k = Vec::with_capacity(width);
        let mut cols_l = Vec::with_capacity(width);
        let mut cols_r = Vec::with_capacity(width);
        for i in 0..width {
            let x = scale * (x0 as f32 + i as f32 + 0.5 - cx);
            cols_c.push(pattern_axis(x, pw));
            cols_k.push(pattern_axis(x.clamp(lo_x, hi_x), pw));
            cols_l.push(pattern_axis((x - 1.0).clamp(lo_x, hi_x), pw));
            cols_r.push(pattern_axis((x + 1.0).clamp(lo_x, hi_x), pw));
        }
        let mut rows_c = Vec::with_capacity(height);
        let mut rows_k = Vec::with_capacity(height);
        let mut rows_u = Vec::with_capacity(height);
        let mut rows_d = Vec::with_capacity(height);
        for j in 0..height {
            let y = scale * (y0 as f32 + j as f32 + 0.5 - cy);
            rows_c.push(pattern_axis(y, ph));
            rows_k.push(pattern_axis(y.clamp(lo_y, hi_y), ph));
            rows_u.push(pattern_axis((y - 1.0).clamp(lo_y, hi_y), ph));
            rows_d.push(pattern_axis((y + 1.0).clamp(lo_y, hi_y), ph));
        }
        Self { cols_c, cols_k, cols_l, cols_r, rows_c, rows_k, rows_u, rows_d, pwidth: pw as usize }
    }

    #[inline]
    fn bilinear(pixels: &[[f32; 4]], col: PatternAxis, row: PatternAxis, pw: usize) -> [f32; 4] {
        let r0 = row.i0 * pw;
        let r1 = row.i1 * pw;
        let a = &pixels[r0 + col.i0];
        let b = &pixels[r0 + col.i1];
        let c = &pixels[r1 + col.i0];
        let d = &pixels[r1 + col.i1];
        let (fx, fy) = (col.f, row.f);
        let gy = 1.0 - fy;
        let mut out = [0.0f32; 4];
        for k in 0..4 {
            out[k] = (a[k] + (b[k] - a[k]) * fx) * gy + (c[k] + (d[k] - c[k]) * fx) * fy;
        }
        out
    }

    #[inline]
    pub(crate) fn row(&self, row: usize) -> PatternRow {
        PatternRow { c: self.rows_c[row], k: self.rows_k[row], u: self.rows_u[row], d: self.rows_d[row] }
    }

    #[inline]
    pub(crate) fn sample_row(&self, pixels: &[[f32; 4]], col: usize, r: PatternRow) -> [f32; 4] {
        let cc = self.cols_c[col];
        if !cc.valid || !r.c.valid {
            return [0.0; 4];
        }
        let pw = self.pwidth;
        let center = Self::bilinear(pixels, cc, r.c, pw);
        if center[3] <= 0.0001 {
            return center;
        }
        let mut sum = [center[0] * center[3] * 4.0, center[1] * center[3] * 4.0, center[2] * center[3] * 4.0];
        let mut weight = center[3] * 4.0;
        let ck = self.cols_k[col];
        let cl = self.cols_l[col];
        if cl.valid && r.k.valid {
            let p = Self::bilinear(pixels, cl, r.k, pw);
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        let cr = self.cols_r[col];
        if cr.valid && r.k.valid {
            let p = Self::bilinear(pixels, cr, r.k, pw);
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        if r.u.valid && ck.valid {
            let p = Self::bilinear(pixels, ck, r.u, pw);
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        if r.d.valid && ck.valid {
            let p = Self::bilinear(pixels, ck, r.d, pw);
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        let w = weight.max(0.0001);
        [sum[0] / w, sum[1] / w, sum[2] / w, center[3]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn average_is_alpha_weighted() {
        let p = ColorPattern::from_rgba8(2, 1, &[[255, 0, 0, 255], [0, 255, 0, 0]]);
        let a = p.average();
        assert!((a[0] - 1.0).abs() < 1e-6 && a[1] < 1e-6 && (a[3] - 0.5).abs() < 1e-6, "{a:?}");
    }

    #[test]
    fn transparent_pattern_averages_to_zero() {
        let p = ColorPattern::from_rgba8(1, 1, &[[10, 20, 30, 0]]);
        assert_eq!(p.average(), [0.0; 4]);
    }

    #[test]
    fn fast_sampler_matches_sample_pigment() {
        let pw = 7usize;
        let ph = 5usize;
        let pixels: Vec<[f32; 4]> = (0..pw * ph)
            .map(|i| {
                let x = (i % pw) as u32;
                let y = (i / pw) as u32;
                [(x * 31 % 256) as f32 / 255.0, (y * 47 % 256) as f32 / 255.0, ((x + y) * 19 % 256) as f32 / 255.0, if (x + y) % 3 == 0 { 0.0 } else { 1.0 }]
            })
            .collect();
        let pattern = ColorPattern { width: pw as u32, height: ph as u32, pixels: pixels.into() };
        for &radius in &[3.5f32, 12.0, 14.5] {
            let scale = pw.max(ph) as f32 / (2.0 * radius).max(1.0);
            let (x0, y0, w, h) = (40, 30, 32usize, 24usize);
            let plan = PatternDab::new(&pattern, x0, y0, w, h, 56.3, 42.7, scale);
            for j in 0..h {
                let pr = plan.row(j);
                for i in 0..w {
                    let x = scale * (x0 as f32 + i as f32 + 0.5 - 56.3);
                    let y = scale * (y0 as f32 + j as f32 + 0.5 - 42.7);
                    assert_eq!(plan.sample_row(&pattern.pixels, i, pr), pattern.sample_pigment(x, y), "radius {radius} pixel {i},{j}");
                }
            }
        }
    }
}
