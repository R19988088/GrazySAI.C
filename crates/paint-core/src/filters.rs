//! Фильтры, как в SAI 2 (`docs/20-filters.md`): тон и насыщенность, яркость и контраст,
//! размытие по Гауссу. Цветовые фильтры работают с прямым (не предумноженным) цветом каждой
//! точки, альфа не меняется. Правила прочитаны в коде образца и сверены с живой SAI 2017.

use crate::pixel::{Px, CLEAR, ONE};
use crate::tile::{ColorMap, Tile, TILE, TILE_LEN};

/// Яркость, контраст и глубина цвета, каждый −100…100.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BrightnessContrast {
    pub brightness: i32,
    pub contrast: i32,
    pub depth: i32,
}

/// Тон −180…180°, насыщенность и яркость −100…100, «Colorize» — окрасить в один тон.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HueSaturation {
    pub hue: i32,
    pub saturation: i32,
    pub luminance: i32,
    pub colorize: bool,
}

/// Прямой цвет 0..1 точки или `None`, если точка прозрачна.
fn straight(p: Px) -> Option<([f64; 3], f64)> {
    if p[3] == 0 {
        return None;
    }
    let a = p[3] as f64;
    Some(([p[0] as f64 / a, p[1] as f64 / a, p[2] as f64 / a], a))
}

fn pack(c: [f64; 3], a: f64) -> Px {
    let q = |v: f64| (v.clamp(0.0, 1.0) * a + 0.5) as u16;
    [q(c[0]), q(c[1]), q(c[2]), a as u16]
}

impl BrightnessContrast {
    pub fn apply(&self, p: Px) -> Px {
        let Some((mut c, a)) = straight(p) else { return p };
        let b = self.brightness as f64 * 0.01;
        let k = self.contrast as f64 * 0.01;
        let d = self.depth as f64 * 0.01;
        let bb = b * b;
        // яркость: к белому или к чёрному на долю b²
        for v in c.iter_mut() {
            *v = if b >= 0.0 { (*v + *v * bb + bb).min(1.0) } else { (*v - (1.0 - *v) * bb - bb).max(0.0) };
        }
        // глубина: вверх — к квадрату цвета относительно максимума (ярче краски), вниз — к серому
        if d >= 0.0 {
            let m = c[0].max(c[1]).max(c[2]);
            if m > 0.0 {
                let w = d * d * 4.0;
                for v in c.iter_mut() {
                    *v += (*v * *v / m - *v) * w;
                }
            }
        } else {
            let luma = c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114;
            for v in c.iter_mut() {
                *v += (luma - *v) * -d;
            }
        }
        // контраст вокруг середины: вверх — в 1 + 4k² раз, вниз — в 1 + k
        let kk = if k >= 0.0 { k * k * 4.0 + 1.0 } else { k + 1.0 };
        for v in c.iter_mut() {
            *v = (*v - 0.5) * kk + 0.5;
        }
        pack(c, a)
    }
}

/// «Уровни»: входные точки чёрного и белого (0–255), гамма середины (0,1–10; 1 — без изменений),
/// выходные точки чёрного и белого. Каналы RGB одинаково, альфа не меняется.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    pub in_black: u8,
    pub in_white: u8,
    pub gamma: f64,
    pub out_black: u8,
    pub out_white: u8,
}

impl Default for Levels {
    fn default() -> Self {
        Self { in_black: 0, in_white: 255, gamma: 1.0, out_black: 0, out_white: 255 }
    }
}

impl Levels {
    pub fn map(&self, v: f64) -> f64 {
        let (ib, iw) = (self.in_black as f64 / 255.0, (self.in_white.max(self.in_black.saturating_add(1))) as f64 / 255.0);
        let t = ((v - ib) / (iw - ib)).clamp(0.0, 1.0).powf(1.0 / self.gamma.clamp(0.1, 10.0));
        let (ob, ow) = (self.out_black as f64 / 255.0, self.out_white as f64 / 255.0);
        ob + t * (ow - ob)
    }

    pub fn apply(&self, p: Px) -> Px {
        let Some((c, a)) = straight(p) else { return p };
        pack(c.map(|v| self.map(v)), a)
    }
}

/// «Кривые»: тон всех каналов RGB через кривую (две точки, монотонная, как кривая нажима).
pub fn curves(c: &crate::curve::PressureCurve, p: Px) -> Px {
    let Some((col, a)) = straight(p) else { return p };
    pack(col.map(|v| c.apply(v as f32) as f64), a)
}

/// Углы сектора тона: (множитель размаха, множитель доли) для R, G, B в секторах 0…5.
const SECTORS: [[(f64, f64); 3]; 6] = [
    [(0.0, 0.0), (-1.0, 1.0), (-1.0, 0.0)],
    [(0.0, -1.0), (0.0, 0.0), (-1.0, 0.0)],
    [(-1.0, 0.0), (0.0, 0.0), (-1.0, 1.0)],
    [(-1.0, 0.0), (0.0, -1.0), (0.0, 0.0)],
    [(-1.0, 1.0), (-1.0, 0.0), (0.0, 0.0)],
    [(0.0, 0.0), (-1.0, 0.0), (0.0, -1.0)],
];

/// Цвет по тону `h` (0..6, секторы по 60°), размаху `chroma` и наибольшему каналу `max`.
fn from_hue(h: f64, chroma: f64, max: f64) -> [f64; 3] {
    let s = (h as usize).min(5);
    let f = (h - s as f64) * chroma;
    SECTORS[s].map(|(k, j)| (k * chroma + max + j * f).clamp(0.0, 1.0))
}

impl HueSaturation {
    pub fn apply(&self, p: Px) -> Px {
        if p[3] == 0 {
            return p;
        }
        hue_sat_px(self, p)
    }
}

/// Непрозрачная (p[3] > 0) точка через «Тон и насыщенность»; вынесено для быстрого пути
/// точечных коррекций — выражения те же, что были в `HueSaturation::apply`.
#[inline(always)]
pub fn hue_sat_px(hs: &HueSaturation, p: Px) -> Px {
    let Some((c, a)) = straight(p) else { return p };
    let h_shift = hs.hue as f64 / 60.0;
    let s = hs.saturation as f64 * 0.01;
    let l = hs.luminance as f64 * 0.01;
    let (r, g, b) = (c[0], c[1], c[2]);
    // наибольший канал; при равенстве — R, затем G, затем B
    let imax = if r >= g && r >= b { 0 } else if g >= b { 1 } else { 2 };
    let max = c[imax];
    let min = r.min(g).min(b);
    let mut chroma = max - min;
    let mut sum = max + min;
    let mut h = if chroma > 0.0 {
        let n = [r, g, b, r, g];
        (n[imax + 1] - n[imax + 2]) / chroma + imax as f64 * 2.0
    } else {
        0.0
    };
    h += h_shift;
    if h < 0.0 {
        h += 6.0;
    }
    if h >= 6.0 {
        h -= 6.0;
    }
    if hs.colorize {
        // окрасить: тон задан, насыщенность (s+1)/2, яркость двигает середину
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
        let h = (hs.hue as f64 / 60.0).rem_euclid(6.0);
        return pack(from_hue(h, sat, hi), a);
    }
    // яркость: к белому (сумма → 2, размах → 0) или к чёрному
    if l >= 0.0 {
        sum += (2.0 - sum) * l;
        chroma -= chroma * l;
    } else {
        sum += sum * l;
        chroma += chroma * l;
    }
    // насыщенность: вверх — к наибольшему размаху при этой яркости, бережнее к уже ярким
    if s >= 0.0 {
        let lim = if sum >= 1.0 { 2.0 - sum } else { sum };
        let w = ((1.0 - chroma) * (1.0 - chroma)).powi(2);
        let t = ((w * 1.2 + 1.0) * s * (1.0 - w)).min(1.0);
        let g = ((s - 0.8).max(0.0) * 5.0).powi(3);
        let k = (chroma * 128.0).min(1.0);
        chroma += ((t - s) * (1.0 - g) + s) * k * (lim - chroma);
    } else {
        chroma += chroma * s;
    }
    let max = (chroma + sum) * 0.5;
    pack(from_hue(h, chroma, max), a)
}

/// «Заменить цвет» (C3 `replaceColor`): точки рядом с исходным цветом тянутся к цвету,
/// полученному сдвигом HSB исходного. Допуск 0–100 — доля хорды куба RGB (как в шейдере C3):
/// вес точки `1 - расстояние / (допуск · √3)`; за пределом допуска цвет не меняется.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplaceColor {
    /// Исходный цвет (sRGB 8 бит).
    pub source: [u8; 3],
    /// Допуск 0–100 (в C3 — `tolerance`).
    pub tolerance: u8,
    /// Сдвиг тона −180…180°.
    pub hue: i32,
    /// Сдвиг насыщенности −100…100.
    pub saturation: i32,
    /// Сдвиг яркости −100…100.
    pub lightness: i32,
}

impl Default for ReplaceColor {
    fn default() -> Self {
        Self { source: [255, 0, 0], tolerance: 30, hue: 0, saturation: 0, lightness: 0 }
    }
}

/// Сдвинуть цвет в HSB (HSV), как `HSBColor` в C3: тон 0…1, насыщенность и яркость 0…1.
pub fn shift_hsb(rgb: [u8; 3], hue: f64, saturation: f64, brightness: f64) -> [u8; 3] {
    let r = rgb[0] as f64 / 255.0;
    let g = rgb[1] as f64 / 255.0;
    let b = rgb[2] as f64 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let chroma = max - min;
    let mut h = if chroma <= 0.0 {
        0.0
    } else if max == r {
        ((g - b) / chroma).rem_euclid(6.0)
    } else if max == g {
        (b - r) / chroma + 2.0
    } else {
        (r - g) / chroma + 4.0
    };
    let s = if max <= 0.0 { 0.0 } else { chroma / max };
    h = (h / 6.0 + hue).rem_euclid(1.0) * 6.0;
    let s = (s + saturation).clamp(0.0, 1.0);
    let v = (max + brightness).clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h.rem_euclid(2.0) - 1.0)).abs());
    let m = v - c;
    let sect = h as usize % 6;
    let rgb1 = match sect {
        0 => [c, x, 0.0],
        1 => [x, c, 0.0],
        2 => [0.0, c, x],
        3 => [0.0, x, c],
        4 => [x, 0.0, c],
        _ => [c, 0.0, x],
    };
    rgb1.map(|q| ((q + m).clamp(0.0, 1.0) * 255.0) as u8)
}

impl ReplaceColor {
    pub fn target(&self) -> [u8; 3] {
        shift_hsb(self.source, self.hue as f64 / 360.0, self.saturation as f64 / 100.0, self.lightness as f64 / 100.0)
    }

    /// Точка после замены. `strength` 0…1 — доля эффекта (у фильтра 1).
    pub fn apply(&self, p: Px, strength: f64) -> Px {
        let Some((c, a)) = straight(p) else { return p };
        let src = self.source.map(|v| v as f64 / 255.0);
        let dst = self.target().map(|v| v as f64 / 255.0);
        let tol = (self.tolerance as f64 / 100.0 * 1.732_050_8).max(0.001);
        let d = ((c[0] - src[0]).powi(2) + (c[1] - src[1]).powi(2) + (c[2] - src[2]).powi(2)).sqrt();
        if d >= tol {
            return p;
        }
        let w = (1.0 - d / tol) * strength.clamp(0.0, 1.0);
        pack([c[0] + (dst[0] - c[0]) * w, c[1] + (dst[1] - c[1]) * w, c[2] + (dst[2] - c[2]) * w], a)
    }
}

/// «Заменить цвет» по всему слою в пределах выделения.
pub fn replace_color(src: &ColorMap, sel: &(dyn Fn(i32, i32) -> u32 + Sync), rc: &ReplaceColor) -> ColorMap {
    // Постоянные части расчёта (целевой цвет, допуск) — один раз на слой, а не на каждую точку.
    let sc = rc.source.map(|v| v as f64 / 255.0);
    let dst = rc.target().map(|v| v as f64 / 255.0);
    let tol = (rc.tolerance as f64 / 100.0 * 1.732_050_8).max(0.001);
    map_pixels(src, sel, &|p| {
        let Some((c, a)) = straight(p) else { return p };
        let d = ((c[0] - sc[0]).powi(2) + (c[1] - sc[1]).powi(2) + (c[2] - sc[2]).powi(2)).sqrt();
        if d >= tol {
            return p;
        }
        let w = 1.0 - d / tol;
        pack([c[0] + (dst[0] - c[0]) * w, c[1] + (dst[1] - c[1]) * w, c[2] + (dst[2] - c[2]) * w], a)
    })
}

/// Применить к каждой точке слоя (в пределах выделения: доля `sel(x, y)` 0..=ONE).
pub fn map_pixels(src: &ColorMap, sel: &(dyn Fn(i32, i32) -> u32 + Sync), f: &(dyn Fn(Px) -> Px + Sync)) -> ColorMap {
    // Плитки независимы: обрабатываем их по потокам (порядок точек внутри плитки прежний,
    // поэтому значения совпадают до бита).
    let entries: Vec<((i32, i32), &Tile<Px>)> = src.tiles.iter().map(|(&k, t)| (k, t)).collect();
    let threads = crate::threads().min(entries.len()).max(1);
    let chunk = entries.len().div_ceil(threads).max(1);
    let done: Vec<((i32, i32), Tile<Px>)> = std::thread::scope(|scope| {
        let jobs: Vec<_> = entries
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    let mut v = Vec::with_capacity(part.len());
                    for &((tx, ty), t) in part {
                        let mut nt = Tile(t.0.clone());
                        for (i, p) in nt.0.iter_mut().enumerate() {
                            let x = tx * TILE + i as i32 % TILE;
                            let y = ty * TILE + i as i32 / TILE;
                            let s = sel(x, y);
                            if s == 0 || p[3] == 0 {
                                continue;
                            }
                            let n = f(*p);
                            *p = if s >= ONE { n } else { mix(*p, n, s) };
                        }
                        v.push(((tx, ty), nt));
                    }
                    v
                })
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap()).collect()
    });
    ColorMap { tiles: done.into_iter().collect() }
}

fn map_opaque_lut(src: &ColorMap, sel: &(dyn Fn(i32, i32) -> u32 + Sync), lut: &[u16], f: &(dyn Fn(Px) -> Px + Sync)) -> ColorMap {
    let entries: Vec<((i32, i32), &Tile<Px>)> = src.tiles.iter().map(|(&k, t)| (k, t)).collect();
    let threads = crate::threads().min(entries.len()).max(1);
    let chunk = entries.len().div_ceil(threads).max(1);
    let done: Vec<((i32, i32), Tile<Px>)> = std::thread::scope(|scope| {
        let jobs: Vec<_> = entries
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    let mut v = Vec::with_capacity(part.len());
                    for &((tx, ty), t) in part {
                        let mut nt = Tile(t.0.clone());
                        for (i, p) in nt.0.iter_mut().enumerate() {
                            let x = tx * TILE + i as i32 % TILE;
                            let y = ty * TILE + i as i32 / TILE;
                            let s = sel(x, y);
                            if s == 0 || p[3] == 0 {
                                continue;
                            }
                            let n = if p[3] == ONE as u16 && p[0] as u32 <= ONE && p[1] as u32 <= ONE && p[2] as u32 <= ONE {
                                [lut[p[0] as usize], lut[p[1] as usize], lut[p[2] as usize], p[3]]
                            } else {
                                f(*p)
                            };
                            *p = if s >= ONE { n } else { mix(*p, n, s) };
                        }
                        v.push(((tx, ty), nt));
                    }
                    v
                })
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap()).collect()
    });
    ColorMap { tiles: done.into_iter().collect() }
}

fn opaque_channel_lut(f: &dyn Fn(Px) -> Px) -> Vec<u16> {
    (0..=ONE as usize).map(|v| f([v as u16, 0, 0, ONE as u16])[0]).collect()
}

/// «Уровни» по слою: для непрозрачных точек — таблица на канал (одна и та же формула до бита).
pub fn levels_map(src: &ColorMap, sel: &(dyn Fn(i32, i32) -> u32 + Sync), l: &Levels) -> ColorMap {
    let f = |p: Px| l.apply(p);
    let lut = opaque_channel_lut(&f);
    map_opaque_lut(src, sel, &lut, &f)
}

/// «Кривые» по слою: для непрозрачных точек — таблица на канал.
pub fn curves_map(src: &ColorMap, sel: &(dyn Fn(i32, i32) -> u32 + Sync), c: &crate::curve::PressureCurve) -> ColorMap {
    let f = |p: Px| curves(c, p);
    let lut = opaque_channel_lut(&f);
    map_opaque_lut(src, sel, &lut, &f)
}

/// «Яркость и контраст» по слою: при нулевой глубине каналы независимы — таблица на канал.
pub fn brightness_contrast_map(src: &ColorMap, sel: &(dyn Fn(i32, i32) -> u32 + Sync), bc: &BrightnessContrast) -> ColorMap {
    let f = |p: Px| bc.apply(p);
    if bc.depth == 0 {
        let lut = opaque_channel_lut(&f);
        map_opaque_lut(src, sel, &lut, &f)
    } else {
        map_pixels(src, sel, &f)
    }
}

fn mix(a: Px, b: Px, s: u32) -> Px {
    let inv = ONE - s;
    [0, 1, 2, 3].map(|c| ((a[c] as u32 * inv + b[c] as u32 * s + ONE / 2) / ONE) as u16)
}

/// Перевернуть буфер `w`×`h` (строки — в столбцы) блоками, параллельно.
fn transpose<T: Copy + Default + Send + Sync>(src: &[T], w: usize, h: usize) -> Vec<T> {
    let mut out = vec![T::default(); src.len()];
    let threads = crate::threads();
    // каждый поток пишет свои строки результата (столбцы исходника)
    let rows = w.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (n, chunk) in out.chunks_mut(rows * h).enumerate() {
            scope.spawn(move || {
                let x0 = n * rows;
                let nx = chunk.len() / h;
                for yb in (0..h).step_by(64) {
                    for xb in (0..nx).step_by(64) {
                        for x in xb..(xb + 64).min(nx) {
                            for y in yb..(yb + 64).min(h) {
                                chunk[x * h + y] = src[y * w + x0 + x];
                            }
                        }
                    }
                }
            });
        }
    });
    out
}

/// Размытие по Гауссу с σ = `radius` (как в SAI; сверено по сечению линии при радиусах 1, 3 и
/// 9,9). Считается по предумноженным значениям, за краем — прозрачность; результат смешивается
/// с исходным по доле выделения. `w`, `h` — размер холста.
/// Ядро размытия по Гауссу (сумма 1) и его радиус в точках.
pub fn gaussian_kernel(radius: f64) -> (Vec<f64>, i32) {
    let sigma = radius.max(0.1);
    let r = (sigma * 3.0).ceil() as i32;
    let k: Vec<f64> = (-r..=r).map(|x| (-(x * x) as f64 / (2.0 * sigma * sigma)).exp()).collect();
    let s: f64 = k.iter().sum();
    (k.into_iter().map(|v| v / s).collect(), r)
}

/// Что считать при размытии с радиусом ядра `r`: рамка содержимого с запасом (за ней результат
/// пуст) — x, y, ширина, высота; `None` — считать нечего.
pub fn gaussian_area(src: &ColorMap, w: u32, h: u32, r: i32) -> Option<(i32, i32, usize, usize)> {
    let (cx0, cy0, cx1, cy1) = crate::selection::content_bounds(src)?;
    let (x0, y0) = ((cx0 - r).max(0), (cy0 - r).max(0));
    let (x1, y1) = ((cx1 + r).min(w as i32), (cy1 + r).min(h as i32));
    (x1 > x0 && y1 > y0).then_some((x0, y0, (x1 - x0) as usize, (y1 - y0) as usize))
}

pub fn gaussian_blur(src: &ColorMap, w: u32, h: u32, radius: f64, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Some((x0, y0, bw, bh, px)) = gaussian_from_map(src, w, h, radius) else { return src.clone() };
    write_px_back(src, x0, y0, bw, &px, sel)
}

/// Полное размытие из `ColorMap`: горизонтальный проход читает исходник построчно,
/// вертикальный сразу квантует в `Px` (без полного промежуточного буфера `f64`).
fn gaussian_from_map(src: &ColorMap, w: u32, h: u32, radius: f64) -> Option<(i32, i32, usize, usize, Vec<Px>)> {
    let (kernel, r) = gaussian_kernel(radius);
    let (x0, y0, bw, bh) = gaussian_area(src, w, h, r)?;
    let r = r as usize;
    let hz = gaussian_horizontal_map(src, x0, y0, bw, bh, r, &kernel);
    let px = gaussian_vertical_px(&hz, bw, bh, r, &kernel);
    Some((x0, y0, bw, bh, px))
}

/// Горизонтальная свёртка одной строки (скалярный вариант): порядок отводов ядра и
/// сложения — прежний, поэтому результат совпадает до бита.
#[inline(always)]
fn gauss_run(sp: &[[f64; 4]], kp: &[f64], out: &mut [f64; 4]) {
    let (mut a0, mut a1, mut a2, mut a3) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let mut j = 0;
    while j < sp.len() {
        let kv = kp[j];
        let p = sp[j];
        a0 += p[0] * kv;
        a1 += p[1] * kv;
        a2 += p[2] * kv;
        a3 += p[3] * kv;
        j += 1;
    }
    *out = [a0, a1, a2, a3];
}

fn gauss_row_scalar(row: &[[f64; 4]], out: &mut [[f64; 4]], r: usize, kernel: &[f64]) {
    let bw = row.len();
    let full_start = r.min(bw);
    let full_end = bw.saturating_sub(r).max(full_start);
    for x in 0..full_start {
        let lo = r - x;
        let hi = (bw - 1 - x + r).min(2 * r);
        let n = hi - lo + 1;
        let base = x + lo - r;
        gauss_run(&row[base..base + n], &kernel[lo..=hi], &mut out[x]);
    }
    for x in full_start..full_end {
        gauss_run(&row[x - r..=x + r], kernel, &mut out[x]);
    }
    for x in full_end..bw {
        let lo = 0usize;
        let hi = (bw - 1 - x + r).min(2 * r);
        let n = hi + 1;
        let base = x - r;
        gauss_run(&row[base..base + n], &kernel[0..=hi], &mut out[x]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn gauss_row_avx2(row: &[[f64; 4]], out: &mut [[f64; 4]], r: usize, kernel: &[f64]) {
    use std::arch::x86_64::*;
    let bw = row.len();
    let full_start = r.min(bw);
    let full_end = bw.saturating_sub(r).max(full_start);
    let zero = _mm256_setzero_pd();
    let optr = out.as_mut_ptr() as *mut f64;
    let one = |x: usize, sp: &[[f64; 4]], kp: &[f64]| {
        let mut acc = zero;
        for (p, &kv) in sp.iter().zip(kp) {
            let pv = _mm256_loadu_pd(p.as_ptr() as *const f64);
            acc = _mm256_add_pd(acc, _mm256_mul_pd(pv, _mm256_set1_pd(kv)));
        }
        _mm256_storeu_pd(optr.add(x * 4), acc);
    };
    for x in 0..full_start {
        let lo = r - x;
        let hi = (bw - 1 - x + r).min(2 * r);
        let n = hi - lo + 1;
        let base = x + lo - r;
        one(x, &row[base..base + n], &kernel[lo..=hi]);
    }
    // По 4 соседних пикселя за раз: четыре независимых накопителя скрывают задержку
    // сложения, а отводы ядра идут в том же порядке (результат до бита прежний).
    let mut x = full_start;
    while x + 4 <= full_end {
        let (mut a0, mut a1, mut a2, mut a3) = (zero, zero, zero, zero);
        let src = row.as_ptr().add(x - r) as *const f64;
        for (j, &kv) in kernel.iter().enumerate() {
            let kvv = _mm256_set1_pd(kv);
            let q = src.add(j * 4);
            a0 = _mm256_add_pd(a0, _mm256_mul_pd(_mm256_loadu_pd(q), kvv));
            a1 = _mm256_add_pd(a1, _mm256_mul_pd(_mm256_loadu_pd(q.add(4)), kvv));
            a2 = _mm256_add_pd(a2, _mm256_mul_pd(_mm256_loadu_pd(q.add(8)), kvv));
            a3 = _mm256_add_pd(a3, _mm256_mul_pd(_mm256_loadu_pd(q.add(12)), kvv));
        }
        let o = optr.add(x * 4);
        _mm256_storeu_pd(o, a0);
        _mm256_storeu_pd(o.add(4), a1);
        _mm256_storeu_pd(o.add(8), a2);
        _mm256_storeu_pd(o.add(12), a3);
        x += 4;
    }
    for x in x..full_end {
        one(x, &row[x - r..=x + r], kernel);
    }
    for x in full_end..bw {
        let hi = (bw - 1 - x + r).min(2 * r);
        let n = hi + 1;
        let base = x - r;
        one(x, &row[base..base + n], &kernel[0..=hi]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn gauss_vertical_stripe_avx2(buf: &[[f64; 4]], bw: usize, bh: usize, r: usize, kernel: &[f64], addr: usize, s0: usize, s1: usize) {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_pd();
    let two_r = 2 * r;
    for st in s0..s1 {
        let xc = st * 4;
        if xc + 4 <= bw {
            let dst = addr as *mut Px;
            let row_one = |y: usize| {
                let lo = r.saturating_sub(y);
                let hi = (bh - 1 - y + r).min(two_r);
                let (mut a0, mut a1, mut a2, mut a3) = (zero, zero, zero, zero);
                let mut row = (y + lo - r) * bw + xc;
                for ky in lo..=hi {
                    let kv = _mm256_set1_pd(kernel[ky]);
                    let p = buf.as_ptr().add(row) as *const f64;
                    a0 = _mm256_add_pd(a0, _mm256_mul_pd(_mm256_loadu_pd(p), kv));
                    a1 = _mm256_add_pd(a1, _mm256_mul_pd(_mm256_loadu_pd(p.add(4)), kv));
                    a2 = _mm256_add_pd(a2, _mm256_mul_pd(_mm256_loadu_pd(p.add(8)), kv));
                    a3 = _mm256_add_pd(a3, _mm256_mul_pd(_mm256_loadu_pd(p.add(12)), kv));
                    row += bw;
                }
                let (mut v0, mut v1, mut v2, mut v3) = ([0f64; 4], [0f64; 4], [0f64; 4], [0f64; 4]);
                _mm256_storeu_pd(v0.as_mut_ptr(), a0);
                _mm256_storeu_pd(v1.as_mut_ptr(), a1);
                _mm256_storeu_pd(v2.as_mut_ptr(), a2);
                _mm256_storeu_pd(v3.as_mut_ptr(), a3);
                let o = y * bw + xc;
                *dst.add(o) = quant(v0);
                *dst.add(o + 1) = quant(v1);
                *dst.add(o + 2) = quant(v2);
                *dst.add(o + 3) = quant(v3);
            };
            let top = r.min(bh);
            for y in 0..top {
                row_one(y);
            }
            let end = bh.saturating_sub(r).max(top);
            let mut y = top;
            // По две соседние строки за раз: восемь независимых накопителей, отводы ядра
            // по-прежнему в возрастающем порядке.
            while y + 1 < end {
                let (mut a00, mut a01, mut a02, mut a03) = (zero, zero, zero, zero);
                let (mut a10, mut a11, mut a12, mut a13) = (zero, zero, zero, zero);
                let mut row = (y - r) * bw + xc;
                for ky in 0..=two_r {
                    let kv = _mm256_set1_pd(kernel[ky]);
                    let p = buf.as_ptr().add(row) as *const f64;
                    a00 = _mm256_add_pd(a00, _mm256_mul_pd(_mm256_loadu_pd(p), kv));
                    a01 = _mm256_add_pd(a01, _mm256_mul_pd(_mm256_loadu_pd(p.add(4)), kv));
                    a02 = _mm256_add_pd(a02, _mm256_mul_pd(_mm256_loadu_pd(p.add(8)), kv));
                    a03 = _mm256_add_pd(a03, _mm256_mul_pd(_mm256_loadu_pd(p.add(12)), kv));
                    let p1 = buf.as_ptr().add(row + bw) as *const f64;
                    a10 = _mm256_add_pd(a10, _mm256_mul_pd(_mm256_loadu_pd(p1), kv));
                    a11 = _mm256_add_pd(a11, _mm256_mul_pd(_mm256_loadu_pd(p1.add(4)), kv));
                    a12 = _mm256_add_pd(a12, _mm256_mul_pd(_mm256_loadu_pd(p1.add(8)), kv));
                    a13 = _mm256_add_pd(a13, _mm256_mul_pd(_mm256_loadu_pd(p1.add(12)), kv));
                    row += bw;
                }
                let mut v = [[0f64; 4]; 8];
                _mm256_storeu_pd(v[0].as_mut_ptr(), a00);
                _mm256_storeu_pd(v[1].as_mut_ptr(), a01);
                _mm256_storeu_pd(v[2].as_mut_ptr(), a02);
                _mm256_storeu_pd(v[3].as_mut_ptr(), a03);
                _mm256_storeu_pd(v[4].as_mut_ptr(), a10);
                _mm256_storeu_pd(v[5].as_mut_ptr(), a11);
                _mm256_storeu_pd(v[6].as_mut_ptr(), a12);
                _mm256_storeu_pd(v[7].as_mut_ptr(), a13);
                let o = y * bw + xc;
                for k in 0..4 {
                    *dst.add(o + k) = quant(v[k]);
                    *dst.add(o + bw + k) = quant(v[4 + k]);
                }
                y += 2;
            }
            if y < end {
                row_one(y);
                y += 1;
            }
            for y in y.max(end)..bh {
                row_one(y);
            }
        } else {
            for c in xc..bw {
                for y in 0..bh {
                    let lo = r.saturating_sub(y);
                    let hi = (bh - 1 - y + r).min(two_r);
                    let mut a = [0f64; 4];
                    let mut row = (y + lo - r) * bw + c;
                    for ky in lo..=hi {
                        let p = buf[row];
                        let kv = kernel[ky];
                        for ch in 0..4 {
                            a[ch] += p[ch] * kv;
                        }
                        row += bw;
                    }
                    *((addr as *mut Px).add(y * bw + c)) = quant(a);
                }
            }
        }
    }
}

/// Горизонтальный проход сразу из `ColorMap`: строка читается в маленький буфер потока,
/// поэтому полный плотный `[f64; 4]` на весь холст (16 МБ) не нужен.
fn gaussian_horizontal_map(src: &ColorMap, x0: i32, y0: i32, bw: usize, bh: usize, r: usize, kernel: &[f64]) -> Vec<[f64; 4]> {
    let (kx0, kx1) = (x0.div_euclid(TILE), (x0 + bw as i32 - 1).div_euclid(TILE));
    let k = 1.0 / ONE as f64;
    let avx = {
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!("avx2")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    };
    // Без последовательной заливки нулями 16 МБ: строки пишет каждый поток сам.
    par_rows_init(bw, bh, move |r0, dst| {
        let mut row = vec![[0f64; 4]; bw];
        let nrows = dst.len() / bw;
        for ry in 0..nrows {
            let gy = y0 + (r0 + ry) as i32;
            let ky = gy.div_euclid(TILE);
            let trow = (gy - ky * TILE) * TILE;
            row.fill([0.0; 4]);
            for kx in kx0..=kx1 {
                let Some(t) = src.tiles.get(&(kx, ky)) else { continue };
                let (xs, xe) = (x0.max(kx * TILE), (x0 + bw as i32).min((kx + 1) * TILE));
                if xs >= xe {
                    continue;
                }
                let a = (trow + (xs - kx * TILE)) as usize;
                let d = (xs - x0) as usize;
                for (p, o) in t.0[a..a + (xe - xs) as usize].iter().zip(&mut row[d..d + (xe - xs) as usize]) {
                    *o = p.map(|c| c as f64 * k);
                }
            }
            let orow = &mut dst[ry * bw..(ry + 1) * bw];
            #[cfg(target_arch = "x86_64")]
            if avx {
                unsafe { gauss_row_avx2(&row[..], orow, r, kernel) };
                continue;
            }
            let _ = avx;
            gauss_row_scalar(&row[..], orow, r, kernel);
        }
    })
}

fn gaussian_horizontal(buf: &[[f64; 4]], bw: usize, bh: usize, r: usize, kernel: &[f64]) -> Vec<[f64; 4]> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        let mut out = vec![[0f64; 4]; bw * bh];
        let threads = crate::threads();
        let rows = bh.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (n, chunk) in out.chunks_mut(rows * bw).enumerate() {
                scope.spawn(move || {
                    for (ry, orow) in chunk.chunks_mut(bw).enumerate() {
                        let srow = &buf[(n * rows + ry) * bw..][..bw];
                        unsafe { gauss_row_avx2(srow, orow, r, kernel) };
                    }
                });
            }
        });
        return out;
    }
    let mut out = vec![[0f64; 4]; bw * bh];
    let threads = crate::threads();
    let rows = bh.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (n, chunk) in out.chunks_mut(rows * bw).enumerate() {
            scope.spawn(move || {
                for (ry, orow) in chunk.chunks_mut(bw).enumerate() {
                    let srow = &buf[(n * rows + ry) * bw..][..bw];
                    gauss_row_scalar(srow, orow, r, kernel);
                }
            });
        }
    });
    out
}

fn gaussian_vertical_px(buf: &[[f64; 4]], bw: usize, bh: usize, r: usize, kernel: &[f64]) -> Vec<Px> {
    // Без предварительной заливки 4 МБ CLEAR: полосы перекрывают все точки.
    let mut out: Vec<Px> = Vec::with_capacity(bw * bh);
    let addr = out.as_mut_ptr() as usize;
    let threads = crate::threads();
    // Полосы по 4 столбца: строки ядра для полосы (2r+1)*4 точек помещаются в L1 и
    // переиспользуются соседними строками результата.
    let stripes = bw.div_ceil(4);
    let per = stripes.div_ceil(threads).max(1);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        std::thread::scope(|scope| {
            for n in 0..stripes.div_ceil(per) {
                let s0 = n * per;
                let s1 = (s0 + per).min(stripes);
                scope.spawn(move || unsafe { gauss_vertical_stripe_avx2(buf, bw, bh, r, kernel, addr, s0, s1) });
            }
        });
        unsafe { out.set_len(bw * bh) };
        return out;
    }
    std::thread::scope(|scope| {
        for n in 0..stripes.div_ceil(per) {
            let s0 = n * per;
            let s1 = (s0 + per).min(stripes);
            scope.spawn(move || {
                for st in s0..s1 {
                    let xc = st * 4;
                    let nc = (bw - xc).min(4);
                    for y in 0..bh {
                        let lo = r.saturating_sub(y);
                        let hi = (bh - 1 - y + r).min(2 * r);
                        for c in 0..nc {
                            let (mut a0, mut a1, mut a2, mut a3) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
                            let mut row = (y + lo - r) * bw + xc + c;
                            for ky in lo..=hi {
                                let p = buf[row];
                                let kv = kernel[ky];
                                a0 += p[0] * kv;
                                a1 += p[1] * kv;
                                a2 += p[2] * kv;
                                a3 += p[3] * kv;
                                row += bw;
                            }
                            // Полосы не пересекаются, поэтому запись в общий буфер безопасна.
                            unsafe { *(addr as *mut Px).add(y * bw + xc + c) = quant([a0, a1, a2, a3]) };
                        }
                    }
                }
            });
        }
    });
    unsafe { out.set_len(bw * bh) };
    out
}

/// Полное размытие плотного буфера: горизонтальный проход, затем вертикальный прямо в `Px`.
fn gaussian_on_dense(buf: &[[f64; 4]], bw: usize, bh: usize, radius: f64) -> Vec<Px> {
    let dbg = std::env::var("GAUSS_TIMING").is_ok();
    let t0 = std::time::Instant::now();
    let (kernel, r) = gaussian_kernel(radius);
    let r = r as usize;
    let hz = gaussian_horizontal(buf, bw, bh, r, &kernel);
    let t1 = t0.elapsed().as_secs_f64() * 1000.0;
    let px = gaussian_vertical_px(&hz, bw, bh, r, &kernel);
    if dbg {
        eprintln!("gauss h={t1:.1} v={:.1} ms", t0.elapsed().as_secs_f64() * 1000.0 - t1);
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::{from_rgba8, to_rgba8};

    #[test]
    fn hue_shift_turns_red_into_green_and_blue() {
        let red = from_rgba8([255, 0, 0, 255]);
        let f = |h| HueSaturation { hue: h, ..Default::default() }.apply(red);
        assert_eq!(to_rgba8(f(120)), [0, 255, 0, 255]);
        assert_eq!(to_rgba8(f(-120)), [0, 0, 255, 255]);
        assert_eq!(to_rgba8(f(0)), [255, 0, 0, 255]);
    }

    #[test]
    fn saturation_down_makes_grey_and_luminance_up_makes_white() {
        let c = from_rgba8([200, 100, 50, 255]);
        let g = to_rgba8(HueSaturation { saturation: -100, ..Default::default() }.apply(c));
        assert!(g[0] == g[1] && g[1] == g[2], "{g:?}");
        let w = to_rgba8(HueSaturation { luminance: 100, ..Default::default() }.apply(c));
        assert_eq!(w, [255, 255, 255, 255]);
    }

    #[test]
    fn brightness_51_matches_the_reference_on_black() {
        // в SAI: чёрная линия с альфой 0,565 поверх белого 111 → 149 при яркости +51
        let p = from_rgba8([0, 0, 0, 144]);
        let q = to_rgba8(BrightnessContrast { brightness: 51, ..Default::default() }.apply(p));
        let shown = 255.0 * (1.0 - q[3] as f64 / 255.0 * (1.0 - q[0] as f64 / 255.0));
        assert!((shown - 149.0).abs() < 1.0, "{shown}");
    }

    #[test]
    fn contrast_and_depth_keep_alpha() {
        let p = from_rgba8([120, 80, 40, 200]);
        let q = BrightnessContrast { contrast: 60, depth: -40, ..Default::default() }.apply(p);
        assert_eq!(q[3], p[3]);
    }
}

#[cfg(test)]
mod hue_tests {
    use super::*;
    use crate::pixel::{from_rgba8, to_rgba8};

    #[test]
    fn hue_shift_is_exact_for_every_primary_and_secondary() {
        let cases = [([255, 0, 0], [255, 255, 0]), ([255, 255, 0], [0, 255, 0]), ([0, 255, 0], [0, 255, 255]), ([0, 255, 255], [0, 0, 255]), ([0, 0, 255], [255, 0, 255]), ([255, 0, 255], [255, 0, 0])];
        for (from, to) in cases {
            let p = from_rgba8([from[0], from[1], from[2], 255]);
            let q = to_rgba8(HueSaturation { hue: 60, ..Default::default() }.apply(p));
            assert_eq!(&q[..3], &to, "{from:?}");
        }
    }
}

/// Градиент, как инструмент «Градиент» SAI 2017 (сверено с живой SAI, docs/31-gradient-selection.md):
/// доля `t` растёт линейно от начальной точки к конечной (по проекции на отрезок или, для круга,
/// по расстоянию от начальной), за концами — 0 и 1; «S-кривая» — `3t² − 2t³`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gradient {
    pub from: [f64; 2],
    pub to: [f64; 2],
    pub circle: bool,
    pub fg: [u8; 3],
    /// Конечный цвет; `None` — к прозрачности.
    pub bg: Option<[u8; 3]>,
    pub reverse: bool,
    pub s_curve: bool,
}

impl Gradient {
    /// Доля конечного цвета в центре пикселя (x, y).
    pub fn t(&self, x: i32, y: i32) -> f64 {
        let (px, py) = (x as f64 + 0.5 - self.from[0], y as f64 + 0.5 - self.from[1]);
        let (dx, dy) = (self.to[0] - self.from[0], self.to[1] - self.from[1]);
        let len2 = dx * dx + dy * dy;
        let mut t = if len2 < 1e-9 {
            1.0
        } else if self.circle {
            ((px * px + py * py) / len2).sqrt()
        } else {
            (px * dx + py * dy) / len2
        }
        .clamp(0.0, 1.0);
        if self.reverse {
            t = 1.0 - t;
        }
        if self.s_curve {
            t = t * t * (3.0 - 2.0 * t);
        }
        t
    }

    /// Цвет и непрозрачность (0..=ONE) в точке.
    fn paint(&self, x: i32, y: i32) -> ([u8; 3], u32) {
        let t = self.t(x, y);
        match self.bg {
            Some(bg) => {
                let c = [0, 1, 2].map(|i| (self.fg[i] as f64 + (bg[i] as f64 - self.fg[i] as f64) * t).round() as u8);
                (c, ONE)
            }
            None => (self.fg, ((1.0 - t) * ONE as f64).round() as u32),
        }
    }
}

/// Слой `src` с градиентом поверх (по всему холсту `w`×`h`, с долей выделения `sel`);
/// `preserve` — сохранять непрозрачность слоя.
pub fn gradient(src: &ColorMap, w: u32, h: u32, g: &Gradient, sel: &(dyn Fn(i32, i32) -> u32 + Sync), preserve: bool) -> ColorMap {
    use crate::tile::Tile;
    let keys: Vec<(i32, i32)> = (0..h.div_ceil(TILE as u32) as i32).flat_map(|ty| (0..w.div_ceil(TILE as u32) as i32).map(move |tx| (tx, ty))).collect();
    let threads = crate::threads();
    let per = keys.len().div_ceil(threads).max(1);
    let tiles: Vec<((i32, i32), Tile<Px>)> = std::thread::scope(|scope| {
        let jobs: Vec<_> = keys
            .chunks(per)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut out = Vec::new();
                    for &(tx, ty) in chunk {
                        let mut t = src.tiles.get(&(tx, ty)).cloned().unwrap_or_else(|| Tile::filled([0; 4]));
                        let mut any = false;
                        for (i, px) in t.0.iter_mut().enumerate() {
                            let (x, y) = (tx * TILE + i as i32 % TILE, ty * TILE + i as i32 / TILE);
                            if x >= w as i32 || y >= h as i32 {
                                continue;
                            }
                            let s = sel(x, y);
                            if s == 0 {
                                continue;
                            }
                            let (c, a) = g.paint(x, y);
                            let m = (a * s.min(ONE) + ONE / 2) / ONE;
                            if m > 0 {
                                *px = crate::document::blend_paint(*px, c, m, preserve);
                                any = true;
                            }
                        }
                        if any {
                            out.push(((tx, ty), t));
                        }
                    }
                    out
                })
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap()).collect()
    });
    let mut out = src.clone();
    out.tiles.extend(tiles);
    out
}

#[cfg(test)]
mod gradient_tests {
    use super::*;

    fn g() -> Gradient {
        Gradient { from: [0.0, 0.0], to: [800.0, 0.0], circle: false, fg: [180, 25, 177], bg: Some([255, 255, 255]), reverse: false, s_curve: false }
    }

    #[test]
    fn linear_and_s_curve_match_sai() {
        // живая SAI 2017, протяжка 800 px, основной 25 → фоновый 255 по зелёному каналу
        let green = |g: &Gradient, x: i32| g.paint(x, 0).0[1];
        assert_eq!(green(&g(), 400), 140);
        assert_eq!(green(&g(), 10), 28);
        let s = Gradient { s_curve: true, ..g() };
        assert_eq!((green(&s, 120), green(&s, 200), green(&s, 400)), (39, 61, 140));
        let c = Gradient { circle: true, ..g() };
        assert_eq!(green(&c, 60), 42);
        assert!((Gradient { bg: None, ..g() }.paint(400, 0).1 as i32 - ONE as i32 / 2).abs() < 30);
    }
}

/// Слой в плотный буфер (предумноженные 0..=1) по прямоугольнику содержимого, расширенному на
/// `pad` и обрезанному холстом `w`×`h`.
/// Плотный буфер: левый верх, ширина, высота, точки.
type Dense = (i32, i32, usize, usize, Vec<[f64; 4]>);

/// Прочитать прямоугольник в плотный массив по строкам, параллельно (страницы памяти
/// распределяются между потоками, а не обрабатываются одним).
fn read_px_rows<T: Copy + Default + Send>(bw: usize, bh: usize, row: impl Fn(usize, &mut [T]) + Sync) -> Vec<T> {
    if bw == 0 || bh == 0 {
        return Vec::new();
    }
    // Буфер не заливаем нулями последовательно: каждая строка инициализируется своим потоком
    // (на Windows последовательная запись 16 МБ = десятки тысяч страничных отказов ~3–4 мс).
    let mut out: Vec<T> = Vec::with_capacity(bw * bh);
    let addr = out.as_mut_ptr() as usize;
    let rows = bh.div_ceil(crate::threads()).max(1);
    std::thread::scope(|scope| {
        for n in 0..bh.div_ceil(rows) {
            let (r0, r1) = (n * rows, ((n + 1) * rows).min(bh));
            let row = &row;
            scope.spawn(move || {
                for ry in r0..r1 {
                    // Каждая строка пишется ровно одним потоком и до конца до заполнения среза.
                    let dst = unsafe { std::slice::from_raw_parts_mut((addr as *mut T).add(ry * bw), bw) };
                    dst.fill(T::default());
                    row(ry, dst);
                }
            });
        }
    });
    unsafe { out.set_len(bw * bh) };
    out
}

/// То же, но строки целиком заполняет замыкание (без предварительной заливки нулями);
/// использовать только когда замыкание пишет каждый элемент строки.
fn fill_rows<T: Send>(bw: usize, bh: usize, row: impl Fn(usize, &mut [T]) + Sync) -> Vec<T> {
    if bw == 0 || bh == 0 {
        return Vec::new();
    }
    let mut out: Vec<T> = Vec::with_capacity(bw * bh);
    let addr = out.as_mut_ptr() as usize;
    let rows = bh.div_ceil(crate::threads()).max(1);
    std::thread::scope(|scope| {
        for n in 0..bh.div_ceil(rows) {
            let (r0, r1) = (n * rows, ((n + 1) * rows).min(bh));
            let row = &row;
            scope.spawn(move || {
                for ry in r0..r1 {
                    let dst = unsafe { std::slice::from_raw_parts_mut((addr as *mut T).add(ry * bw), bw) };
                    row(ry, dst);
                }
            });
        }
    });
    unsafe { out.set_len(bw * bh) };
    out
}

/// Параллельно заполнить буфер `bw`×`bh`: замыкание получает первую строку диапазона и
/// срез диапазона целиком (можно держать состояние на поток между строками).
fn par_rows_init<T: Send>(bw: usize, bh: usize, f: impl Fn(usize, &mut [T]) + Sync) -> Vec<T> {
    if bw == 0 || bh == 0 {
        return Vec::new();
    }
    let mut out: Vec<T> = Vec::with_capacity(bw * bh);
    let addr = out.as_mut_ptr() as usize;
    let threads = crate::threads().min(bh).max(1);
    let rows = bh.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for n in 0..bh.div_ceil(rows) {
            let (r0, r1) = (n * rows, ((n + 1) * rows).min(bh));
            let f = &f;
            scope.spawn(move || {
                let dst = unsafe { std::slice::from_raw_parts_mut((addr as *mut T).add(r0 * bw), (r1 - r0) * bw) };
                f(r0, dst);
            });
        }
    });
    unsafe { out.set_len(bw * bh) };
    out
}

/// `ColorMap::read_rect`, но строки копируются параллельно и только из существующих плиток
/// (отсутствующие остаются нулевыми).
fn read_rect_par<T: Copy + Default + Send + Sync>(src: &crate::tile::TileMap<T>, x0: i32, y0: i32, bw: usize, bh: usize) -> Vec<T> {
    use crate::tile::TILE;
    let (kx0, kx1) = (x0.div_euclid(TILE), (x0 + bw as i32 - 1).div_euclid(TILE));
    read_px_rows::<T>(bw, bh, |ry, dst| {
        let gy = y0 + ry as i32;
        let ky = gy.div_euclid(TILE);
        let row = (gy - ky * TILE) * TILE;
        for kx in kx0..=kx1 {
            let Some(t) = src.tiles.get(&(kx, ky)) else { continue };
            let (xs, xe) = (x0.max(kx * TILE), (x0 + bw as i32).min((kx + 1) * TILE));
            if xs >= xe {
                continue;
            }
            let a = (row + (xs - kx * TILE)) as usize;
            let n = (xe - xs) as usize;
            dst[(xs - x0) as usize..(xs - x0) as usize + n].copy_from_slice(&t.0[a..a + n]);
        }
    })
}

/// Прочитать прямоугольник сразу как предумноженные `f64` 0..=1 (та же формула, что
/// `px * (1 / ONE)`, но без промежуточного буфера `Px`).
fn read_dense_rect(src: &ColorMap, x0: i32, y0: i32, bw: usize, bh: usize) -> Vec<[f64; 4]> {
    use crate::tile::TILE;
    let k = 1.0 / ONE as f64;
    let (kx0, kx1) = (x0.div_euclid(TILE), (x0 + bw as i32 - 1).div_euclid(TILE));
    read_px_rows::<[f64; 4]>(bw, bh, |ry, dst| {
        let gy = y0 + ry as i32;
        let ky = gy.div_euclid(TILE);
        let row = (gy - ky * TILE) * TILE;
        for kx in kx0..=kx1 {
            let Some(t) = src.tiles.get(&(kx, ky)) else { continue };
            let (xs, xe) = (x0.max(kx * TILE), (x0 + bw as i32).min((kx + 1) * TILE));
            if xs >= xe {
                continue;
            }
            let a = (row + (xs - kx * TILE)) as usize;
            let d = (xs - x0) as usize;
            for (p, o) in t.0[a..a + (xe - xs) as usize].iter().zip(&mut dst[d..d + (xe - xs) as usize]) {
                *o = p.map(|c| c as f64 * k);
            }
        }
    })
}

fn dense(src: &ColorMap, w: u32, h: u32, pad: i32) -> Option<Dense> {
    let (x0, y0, x1, y1) = crate::selection::content_bounds(src)?;
    let (x0, y0) = ((x0 - pad).max(0), (y0 - pad).max(0));
    let (x1, y1) = ((x1 + pad).min(w as i32), (y1 + pad).min(h as i32));
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let buf = read_dense_rect(src, x0, y0, bw, bh);
    Some((x0, y0, bw, bh, buf))
}

/// Плотный результат `w`×`h`: точка `i` (строками) — `f(i)`, строки по потокам.
fn par_rows<T: Send>(w: usize, h: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    // Без предварительной последовательной заливки нулями: строки пишет каждый поток сам.
    fill_rows(w, h, |y, out| {
        for (x, o) in out.iter_mut().enumerate() {
            *o = f(y * w + x);
        }
    })
}

#[inline]
fn quant(v: [f64; 4]) -> Px {
    let a = (v[3].clamp(0.0, 1.0) * ONE as f64 + 0.5) as u16;
    let q = |c: f64| ((c.clamp(0.0, 1.0) * ONE as f64 + 0.5) as u16).min(a);
    [q(v[0]), q(v[1]), q(v[2]), a]
}

/// Записать результат вычисления `f(x, y) -> Px` прямо в плитки (без промежуточного
/// плотного буфера `[f64; 4]` и отдельного прохода `write_back`).
fn write_computed<F: Fn(i32, i32) -> Px + Sync>(src: &ColorMap, x0: i32, y0: i32, bw: usize, bh: usize, sel: &(dyn Fn(i32, i32) -> u32 + Sync), f: F) -> ColorMap {
    write_computed_px(src, x0, y0, bw, bh, sel, move |x, y, _| f(x, y))
}

/// То же, но `f` получает и старый пиксель слоя (`Px`) — не нужно отдельно читать исходник.
fn write_computed_px<F: Fn(i32, i32, Px) -> Px + Sync>(src: &ColorMap, x0: i32, y0: i32, bw: usize, bh: usize, sel: &(dyn Fn(i32, i32) -> u32 + Sync), f: F) -> ColorMap {
    if bw == 0 || bh == 0 {
        return src.clone();
    }
    let (x1, y1) = (x0 + bw as i32, y0 + bh as i32);
    let (k0, k1) = (crate::tile::key_of(x0, y0), crate::tile::key_of(x1 - 1, y1 - 1));
    let keys: Vec<(i32, i32)> = (k0.1..=k1.1).flat_map(|ky| (k0.0..=k1.0).map(move |kx| (kx, ky))).collect();
    let threads = crate::threads();
    let done: Vec<((i32, i32), Tile<Px>)> = std::thread::scope(|scope| {
        let f = &f;
        let parts: Vec<_> = keys
            .chunks(keys.len().div_ceil(threads).max(1))
            .map(|part| {
                scope.spawn(move || {
                    let mut v = Vec::with_capacity(part.len());
                    for &(kx, ky) in part {
                        // Не клонируем старую плитку целиком: при полном выделении все её точки
                        // всё равно перезаписываются, а копия 32 КБ на плитку — заметный налог.
                        // Старые пиксели читаем из исходной плитки только там, где они нужны.
                        let old_tile = src.tiles.get(&(kx, ky));
                        let (tx, ty) = (kx * TILE, ky * TILE);
                        let (ix0, ix1) = (x0.max(tx), x1.min(tx + TILE));
                        let (iy0, iy1) = (y0.max(ty), y1.min(ty + TILE));
                        let full_tile = ix0 == tx && ix1 == tx + TILE && iy0 == ty && iy1 == ty + TILE;
                        if full_tile {
                            let mut buf: Vec<Px> = Vec::with_capacity(TILE_LEN);
                            let mut nonzero = false;
                            let mut i = 0usize;
                            for gy in ty..ty + TILE {
                                for gx in tx..tx + TILE {
                                    let old = old_tile.map_or(CLEAR, |t| t.0[i]);
                                    let s = sel(gx, gy);
                                    let val = if s == 0 {
                                        old
                                    } else {
                                        let n = f(gx, gy, old);
                                        if s >= ONE { n } else { mix(old, n, s) }
                                    };
                                    if val[3] != 0 {
                                        nonzero = true;
                                    }
                                    buf.push(val);
                                    i += 1;
                                }
                            }
                            if nonzero {
                                v.push(((kx, ky), Tile(buf.into_boxed_slice())));
                            }
                        } else {
                            let mut buf: Vec<Px> = Vec::with_capacity(TILE_LEN);
                            let mut nonzero = false;
                            let mut i = 0usize;
                            for gy in ty..ty + TILE {
                                for gx in tx..tx + TILE {
                                    let old = old_tile.map_or(CLEAR, |t| t.0[i]);
                                    let val = if gx >= ix0 && gx < ix1 && gy >= iy0 && gy < iy1 {
                                        let s = sel(gx, gy);
                                        if s == 0 {
                                            old
                                        } else {
                                            let n = f(gx, gy, old);
                                            if s >= ONE { n } else { mix(old, n, s) }
                                        }
                                    } else {
                                        old
                                    };
                                    if val[3] != 0 {
                                        nonzero = true;
                                    }
                                    buf.push(val);
                                    i += 1;
                                }
                            }
                            if nonzero {
                                v.push(((kx, ky), Tile(buf.into_boxed_slice())));
                            }
                        }
                    }
                    v
                })
            })
            .collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    let mut out = ColorMap::new();
    out.tiles.reserve(src.tiles.len() + done.len());
    for (&k, t) in &src.tiles {
        if k.0 < k0.0 || k.0 > k1.0 || k.1 < k0.1 || k.1 > k1.1 {
            if t.0.iter().any(|p| p[3] != 0) {
                out.tiles.insert(k, t.clone());
            }
        }
    }
    out.tiles.extend(done);
    out
}

/// Записать плотный результат обратно с долей выделения — по плиткам, параллельно.
pub fn write_back(src: &ColorMap, x0: i32, y0: i32, bw: usize, res: &[[f64; 4]], sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    if bw == 0 || res.is_empty() {
        return src.clone();
    }
    let (x1, y1) = (x0 + bw as i32, y0 + (res.len() / bw) as i32);
    let (k0, k1) = (crate::tile::key_of(x0, y0), crate::tile::key_of(x1 - 1, y1 - 1));
    let keys: Vec<(i32, i32)> = (k0.1..=k1.1).flat_map(|ky| (k0.0..=k1.0).map(move |kx| (kx, ky))).collect();
    let threads = crate::threads();
    let done: Vec<((i32, i32), Tile<Px>)> = std::thread::scope(|scope| {
        let parts: Vec<_> = keys
            .chunks(keys.len().div_ceil(threads).max(1))
            .map(|part| {
                scope.spawn(move || {
                    let mut v = Vec::with_capacity(part.len());
                    for &(kx, ky) in part {
                        let old_tile = src.tiles.get(&(kx, ky));
                        let (tx, ty) = (kx * TILE, ky * TILE);
                        let (ix0, ix1) = (x0.max(tx), x1.min(tx + TILE));
                        let (iy0, iy1) = (y0.max(ty), y1.min(ty + TILE));
                        let full_tile = ix0 == tx && ix1 == tx + TILE && iy0 == ty && iy1 == ty + TILE;
                        let mut buf: Vec<Px> = Vec::with_capacity(TILE_LEN);
                        let mut i = 0usize;
                        if full_tile {
                            for gy in ty..ty + TILE {
                                let row = (gy - y0) as usize * bw;
                                for gx in tx..tx + TILE {
                                    let old = old_tile.map_or(CLEAR, |t| t.0[i]);
                                    let s = sel(gx, gy);
                                    let val = if s == 0 {
                                        old
                                    } else {
                                        let v = res[row + (gx - x0) as usize];
                                        let a = (v[3].clamp(0.0, 1.0) * ONE as f64 + 0.5) as u16;
                                        let q = |c: f64| ((c.clamp(0.0, 1.0) * ONE as f64 + 0.5) as u16).min(a);
                                        let n = [q(v[0]), q(v[1]), q(v[2]), a];
                                        if s >= ONE { n } else { mix(old, n, s) }
                                    };
                                    buf.push(val);
                                    i += 1;
                                }
                            }
                        } else {
                            for gy in ty..ty + TILE {
                                for gx in tx..tx + TILE {
                                    let old = old_tile.map_or(CLEAR, |t| t.0[i]);
                                    let val = if gx >= ix0 && gx < ix1 && gy >= iy0 && gy < iy1 {
                                        let s = sel(gx, gy);
                                        if s == 0 {
                                            old
                                        } else {
                                            let v = res[(gy - y0) as usize * bw + (gx - x0) as usize];
                                            let a = (v[3].clamp(0.0, 1.0) * ONE as f64 + 0.5) as u16;
                                            let q = |c: f64| ((c.clamp(0.0, 1.0) * ONE as f64 + 0.5) as u16).min(a);
                                            let n = [q(v[0]), q(v[1]), q(v[2]), a];
                                            if s >= ONE { n } else { mix(old, n, s) }
                                        }
                                    } else {
                                        old
                                    };
                                    buf.push(val);
                                    i += 1;
                                }
                            }
                        }
                        v.push(((kx, ky), Tile(buf.into_boxed_slice())));
                    }
                    v
                })
            })
            .collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    // Копируем только плитки вне изменённой области: плитки внутри полностью заменяются
    // результатом (раньше src.clone() копировал весь слой, а затем эти копии выбрасывались).
    let mut out = ColorMap::new();
    out.tiles.reserve(src.tiles.len() + keys.len());
    for (&k, t) in &src.tiles {
        if k.0 < k0.0 || k.0 > k1.0 || k.1 < k0.1 || k.1 > k1.1 {
            out.tiles.insert(k, t.clone());
        }
    }
    out.tiles.extend(done);
    out.tiles.retain(|_, t| t.0.iter().any(|p| p[3] != 0));
    out
}

/// Записать плотный результат из готовых пикселей `Px` (без перевода во float) по плиткам.
fn write_px_back(src: &ColorMap, x0: i32, y0: i32, bw: usize, res: &[Px], sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    if bw == 0 || res.is_empty() {
        return src.clone();
    }
    let (x1, y1) = (x0 + bw as i32, y0 + (res.len() / bw) as i32);
    let (k0, k1) = (crate::tile::key_of(x0, y0), crate::tile::key_of(x1 - 1, y1 - 1));
    let keys: Vec<(i32, i32)> = (k0.1..=k1.1).flat_map(|ky| (k0.0..=k1.0).map(move |kx| (kx, ky))).collect();
    let threads = crate::threads();
    let done: Vec<((i32, i32), Tile<Px>)> = std::thread::scope(|scope| {
        let parts: Vec<_> = keys
            .chunks(keys.len().div_ceil(threads).max(1))
            .map(|part| {
                scope.spawn(move || {
                    let mut v = Vec::with_capacity(part.len());
                    for &(kx, ky) in part {
                        let old_tile = src.tiles.get(&(kx, ky));
                        let (tx, ty) = (kx * TILE, ky * TILE);
                        let (ix0, ix1) = (x0.max(tx), x1.min(tx + TILE));
                        let (iy0, iy1) = (y0.max(ty), y1.min(ty + TILE));
                        let mut buf: Vec<Px> = Vec::with_capacity(TILE_LEN);
                        let mut i = 0usize;
                        for gy in ty..ty + TILE {
                            for gx in tx..tx + TILE {
                                let old = old_tile.map_or(CLEAR, |t| t.0[i]);
                                let val = if gx >= ix0 && gx < ix1 && gy >= iy0 && gy < iy1 {
                                    let s = sel(gx, gy);
                                    if s == 0 {
                                        old
                                    } else {
                                        let n = res[(gy - y0) as usize * bw + (gx - x0) as usize];
                                        if s >= ONE { n } else { mix(old, n, s) }
                                    }
                                } else {
                                    old
                                };
                                buf.push(val);
                                i += 1;
                            }
                        }
                        v.push(((kx, ky), Tile(buf.into_boxed_slice())));
                    }
                    v
                })
            })
            .collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    let mut out = ColorMap::new();
    out.tiles.reserve(src.tiles.len() + keys.len());
    for (&k, t) in &src.tiles {
        if k.0 < k0.0 || k.0 > k1.0 || k.1 < k0.1 || k.1 > k1.1 {
            out.tiles.insert(k, t.clone());
        }
    }
    out.tiles.extend(done);
    out.tiles.retain(|_, t| t.0.iter().any(|p| p[3] != 0));
    out
}

/// «Резкость» (как Sharpen / Sharpen More в Clip Studio Paint): свёртка крестом 3×3 — центр
/// `1 + 4s`, соседи `−s` (s = 0,5 обычная, 1 — сильная), по предумноженным каналам.
pub fn sharpen(src: &ColorMap, w: u32, h: u32, s: f64, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Some((x0, y0, x1, y1)) = canvas_bounds(src, w, h, 1) else { return src.clone() };
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let (rx0, ry0) = ((x0 - 1).max(0), (y0 - 1).max(0));
    let (rx1, ry1) = ((x1 + 1).min(w as i32), (y1 + 1).min(h as i32));
    let (rw, rh) = ((rx1 - rx0) as usize, (ry1 - ry0) as usize);
    let px = read_rect_par(src, rx0, ry0, rw, rh);
    let k = 1.0 / ONE as f64;
    write_computed(src, x0, y0, bw, bh, sel, |gx, gy| {
        let (x, y) = ((gx - rx0) as isize, (gy - ry0) as isize);
        let at = |x: isize, y: isize| px[y.clamp(0, rh as isize - 1) as usize * rw + x.clamp(0, rw as isize - 1) as usize];
        let cv = |p: Px| p.map(|v| v as f64 * k);
        let (c, l, r, u, d) = (cv(at(x, y)), cv(at(x - 1, y)), cv(at(x + 1, y)), cv(at(x, y - 1)), cv(at(x, y + 1)));
        quant([0, 1, 2, 3].map(|k| c[k] * (1.0 + 4.0 * s) - s * (l[k] + r[k] + u[k] + d[k])))
    })
}

/// «Нерезкая маска» (Unsharp mask): к точке прибавляется `сила·(точка − размытая)` там, где
/// разница больше порога (0–255); размытие — Гаусс с σ = радиус.
pub fn unsharp_mask(src: &ColorMap, w: u32, h: u32, radius: f64, amount: f64, threshold: u8, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Some((x0, y0, bw, bh, blurred)) = gaussian_from_map(src, w, h, radius) else { return src.clone() };
    let t = threshold as f64 / 255.0;
    let k = 1.0 / ONE as f64;
    write_computed_px(src, x0, y0, bw, bh, sel, |gx, gy, old| {
        let i = (gy - y0) as usize * bw + (gx - x0) as usize;
        let o = old.map(|v| v as f64 * k);
        let b = blurred[i].map(|v| v as f64 * k);
        let diff = [0, 1, 2, 3].map(|c| o[c] - b[c]);
        let v = if diff.iter().fold(0.0f64, |m, d| m.max(d.abs())) <= t { o } else { [0, 1, 2, 3].map(|c| o[c] + amount * diff[c]) };
        quant(v)
    })
}

/// Нерезкая маска по уже размытой копии (её может посчитать и видеокарта).
#[allow(clippy::too_many_arguments, reason = "настройки фильтра раздельно, как в unsharp_mask")]
pub fn unsharp_from(src: &ColorMap, w: u32, h: u32, radius: f64, blurred: &ColorMap, amount: f64, threshold: u8, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let pad = (radius.max(0.1) * 3.0).ceil() as i32;
    let Some((x0, y0, bw, bh)) = gaussian_area(src, w, h, pad) else { return src.clone() };
    let t = threshold as f64 / 255.0;
    let k = 1.0 / ONE as f64;
    let bbuf = read_rect_par(blurred, x0, y0, bw, bh);
    write_computed_px(src, x0, y0, bw, bh, sel, |gx, gy, old| {
        let i = (gy - y0) as usize * bw + (gx - x0) as usize;
        let o = old.map(|v| v as f64 * k);
        let b = bbuf[i].map(|v| v as f64 * k);
        let diff = [0, 1, 2, 3].map(|c| o[c] - b[c]);
        let v = if diff.iter().fold(0.0f64, |m, d| m.max(d.abs())) <= t { o } else { [0, 1, 2, 3].map(|c| o[c] + amount * diff[c]) };
        quant(v)
    })
}

#[cfg(test)]
mod sharpen_tests {
    use super::*;
    use crate::pixel::{from_rgba8, to_rgba8};

    fn step() -> ColorMap {
        let mut m = ColorMap::new();
        for y in 0..20 {
            for x in 0..20 {
                let g = if x < 10 { 77 } else { 178 };
                m.set(x, y, from_rgba8([g, g, g, 255]));
            }
        }
        m
    }

    #[test]
    fn sharpen_raises_contrast_at_the_edge_only() {
        let out = sharpen(&step(), 20, 20, 0.5, &|_, _| ONE);
        let g = |x| to_rgba8(out.get(x, 10))[0] as i32;
        // 178 + 0,5·(178 − 77) ≈ 228; 77 − 0,5·101 ≈ 26; вдали от края — как было
        assert!((g(10) - 228).abs() <= 1 && (g(9) - 26).abs() <= 1, "{} {}", g(9), g(10));
        assert_eq!((g(3), g(16)), (77, 178));
    }

    #[test]
    fn unsharp_threshold_keeps_small_differences() {
        let src = step();
        let same = unsharp_mask(&src, 20, 20, 2.0, 1.0, 255, &|_, _| ONE);
        assert_eq!(to_rgba8(same.get(10, 10)), to_rgba8(src.get(10, 10)));
        let sharp = unsharp_mask(&src, 20, 20, 2.0, 1.0, 0, &|_, _| ONE);
        assert!(to_rgba8(sharp.get(10, 10))[0] > 178);
    }
}

/// «Изменение толщины линий» (как Adjust line width в Clip Studio Paint): `n` шагов, каждый берёт
/// у точки и соседей ту, что непрозрачнее (`thicken`) или прозрачнее; шаги по очереди квадратом
/// 3×3 и крестом, как расширение выделения (`selection::morph`).
pub fn adjust_line_width(src: &ColorMap, w: u32, h: u32, n: u32, thicken: bool, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Some((x0, y0, x1, y1)) = crate::selection::content_bounds(src) else { return src.clone() };
    let pad = if thicken { n as i32 + 1 } else { 1 };
    let (x0, y0) = ((x0 - pad).max(0), (y0 - pad).max(0));
    let (x1, y1) = ((x1 + pad).min(w as i32), (y1 + pad).min(h as i32));
    if x0 >= x1 || y0 >= y1 {
        return src.clone();
    }
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let mut buf: Vec<Px> = read_rect_par(src, x0, y0, bw, bh);
    let better = |a: Px, b: Px| if (b[3] > a[3]) == thicken && b[3] != a[3] { b } else { a };
    let threads = crate::threads();
    let rows = bh.div_ceil(threads).max(1);
    for step in 0..n {
        let prev = &buf;
        let mut next = vec![[0u16; 4]; bw * bh];
        let square = step % 2 == 0;
        std::thread::scope(|scope| {
            for (chunk_i, chunk) in next.chunks_mut(rows * bw).enumerate() {
                scope.spawn(move || {
                    for (ry, row) in chunk.chunks_mut(bw).enumerate() {
                        let y = (chunk_i * rows + ry) as isize;
                        for (xi, out) in row.iter_mut().enumerate() {
                            let x = xi as isize;
                            let at = |xx: isize, yy: isize| -> Px {
                                if xx < 0 || yy < 0 || xx >= bw as isize || yy >= bh as isize {
                                    [0; 4]
                                } else {
                                    prev[yy as usize * bw + xx as usize]
                                }
                            };
                            let mut v = prev[y as usize * bw + xi];
                            for dy in -1..=1isize {
                                for dx in -1..=1isize {
                                    if (dx, dy) != (0, 0) && (square || dx == 0 || dy == 0) {
                                        v = better(v, at(x + dx, y + dy));
                                    }
                                }
                            }
                            *out = v;
                        }
                    }
                });
            }
        });
        buf = next;
    }
    write_px_back(src, x0, y0, bw, &buf, sel)
}

/// Что убирает «Удаление пыли».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DustMode {
    /// Мелкие пятна на прозрачном — стереть.
    FromTransparency,
    /// Мелкие небелые пятна на белом — сделать белыми.
    FromWhite,
    /// Мелкие прозрачные дырки — залить цветом вокруг.
    GapsSurrounding,
    /// Мелкие прозрачные дырки — залить основным цветом.
    GapsColor([u8; 3]),
}

/// «Удаление пыли» (как Remove dust в Clip Studio Paint): связные (по 8 соседям) пятна площадью
/// не больше `size` точек убираются или заливаются по `mode`.
pub fn remove_dust(src: &ColorMap, w: u32, h: u32, size: u32, mode: DustMode, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let (wu, hu) = (w as usize, h as usize);
    let px: Vec<Px> = read_rect_par(src, 0, 0, wu, hu);
    // Пятно — по признаку цвета; признак считается один раз на точку (а не на каждого соседа
    // при обходе). Поле с рамкой в 1 точку: границы проверяются рамкой, а не ветвлениями.
    let white = |p: Px| crate::pixel::to_rgba8(p).iter().take(3).all(|&c| c >= 240) || p[3] == 0;
    let stride = wu + 2;
    let total = (hu + 2) * stride;
    let mut speck = vec![false; total];
    {
        let threads = crate::threads();
        let rows = hu.div_ceil(threads).max(1);
        let px = &px;
        let speck = &mut speck;
        std::thread::scope(|scope| {
            for (n, chunk) in speck[stride..(hu + 1) * stride].chunks_mut(rows * stride).enumerate() {
                scope.spawn(move || {
                    for (ry, row) in chunk.chunks_mut(stride).enumerate() {
                        let y = n * rows + ry;
                        if y >= hu {
                            break;
                        }
                        let prow = &px[y * wu..(y + 1) * wu];
                        for (x, &p) in prow.iter().enumerate() {
                            let on = match mode {
                                DustMode::FromTransparency => p[3] > 0,
                                DustMode::FromWhite => !white(p),
                                DustMode::GapsSurrounding | DustMode::GapsColor(_) => p[3] == 0,
                            };
                            row[x + 1] = on;
                        }
                    }
                });
            }
        });
    }
    let mut seen = vec![false; total];
    // Рамка уже «посещена» — в неё обход не заходит.
    for x in 0..stride {
        seen[x] = true;
        seen[(hu + 1) * stride + x] = true;
    }
    for y in 0..hu + 2 {
        seen[y * stride] = true;
        seen[y * stride + wu + 1] = true;
    }
    let mut out = src.clone();
    let mut stack: Vec<usize> = Vec::new();
    let mut comp: Vec<usize> = Vec::new();
    let offs: [isize; 8] = [
        -(stride as isize) - 1,
        -(stride as isize),
        -(stride as isize) + 1,
        -1,
        1,
        stride as isize - 1,
        stride as isize,
        stride as isize + 1,
    ];
    let limit = size as usize;
    for sy in 1..=hu {
        for sx in 1..=wu {
            let start = sy * stride + sx;
            if seen[start] || !speck[start] {
                continue;
            }
            comp.clear();
            stack.push(start);
            seen[start] = true;
            let mut count = 0usize;
            let mut touches_edge = false;
            while let Some(i) = stack.pop() {
                count += 1;
                if count <= limit + 1 {
                    comp.push(i);
                    if count <= limit && (i % stride == 1 || i % stride == wu || i / stride == 1 || i / stride == hu) {
                        touches_edge = true;
                    }
                }
                for &off in &offs {
                    let j = (i as isize + off) as usize;
                    if !seen[j] && speck[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
            // дырка у края холста — не дырка
            let gap = matches!(mode, DustMode::GapsSurrounding | DustMode::GapsColor(_));
            if count > limit || (gap && touches_edge) {
                continue;
            }
            let fill: Option<Px> = match mode {
                DustMode::FromTransparency => Some([0; 4]),
                DustMode::FromWhite => Some(crate::pixel::from_rgba8([255, 255, 255, 255])),
                DustMode::GapsColor(c) => Some(crate::pixel::from_rgba8([c[0], c[1], c[2], 255])),
                DustMode::GapsSurrounding => {
                    // средний цвет соседей дырки
                    let mut sum = [0u64; 4];
                    let mut n = 0u64;
                    for &ci in &comp {
                        let x = (ci % stride - 1) as isize;
                        let y = (ci / stride - 1) as isize;
                        for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                            let (nx, ny) = (x + dx, y + dy);
                            if nx >= 0 && ny >= 0 && nx < wu as isize && ny < hu as isize {
                                let p = px[ny as usize * wu + nx as usize];
                                if p[3] > 0 {
                                    for c in 0..4 {
                                        sum[c] += p[c] as u64;
                                    }
                                    n += 1;
                                }
                            }
                        }
                    }
                    (n > 0).then(|| sum.map(|v| (v / n) as u16))
                }
            };
            let Some(fill) = fill else { continue };
            for &ci in &comp {
                let y = ci / stride - 1;
                let x = ci % stride - 1;
                let s = sel(x as i32, y as i32);
                if s == 0 {
                    continue;
                }
                let old = px[y * wu + x];
                let n = if s >= ONE { fill } else { mix(old, fill, s) };
                if n != old {
                    out.set(x as i32, y as i32, n);
                }
            }
        }
    }
    out.tiles.retain(|_, t| t.0.iter().any(|p| p[3] != 0));
    out
}

#[cfg(test)]
mod correction_tests {
    use super::*;
    use crate::pixel::from_rgba8;

    #[test]
    fn line_width_and_dust() {
        let black = from_rgba8([0, 0, 0, 255]);
        let mut m = ColorMap::new();
        for x in 5..35 {
            m.set(x, 20, black);
        }
        m.set(30, 5, black); // пылинка
        let thick = adjust_line_width(&m, 40, 40, 2, true, &|_, _| ONE);
        assert_eq!((thick.get(10, 18)[3], thick.get(10, 23)[3]), (ONE as u16, 0));
        let thin = adjust_line_width(&thick, 40, 40, 2, false, &|_, _| ONE);
        assert_eq!((thin.get(10, 20)[3], thin.get(10, 19)[3]), (ONE as u16, 0));
        let clean = remove_dust(&m, 40, 40, 4, DustMode::FromTransparency, &|_, _| ONE);
        assert_eq!((clean.get(30, 5)[3], clean.get(10, 20)[3]), (0, ONE as u16));
        // дырка в заливке закрывается цветом вокруг
        let mut f = ColorMap::new();
        for y in 0..10 {
            for x in 0..10 {
                if (x, y) != (5, 5) {
                    f.set(x, y, from_rgba8([200, 0, 0, 255]));
                }
            }
        }
        let filled = remove_dust(&f, 10, 10, 3, DustMode::GapsSurrounding, &|_, _| ONE);
        assert_eq!(crate::pixel::to_rgba8(filled.get(5, 5)), [200, 0, 0, 255]);
    }
}

// ---------- «Эффекты» и «Отрисовка» как в Clip Studio Paint (0.8.33) ----------

/// Случайное 0..1 от целых координат (без состояния — одинаково при каждом предпросмотре).
fn hash01(x: i32, y: i32, seed: u32) -> f64 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^= h >> 15;
    (h & 0xff_ffff) as f64 / 16_777_215.0
}

/// Прямоугольник содержимого слоя на холсте (или пусто).
fn canvas_bounds(src: &ColorMap, w: u32, h: u32, pad: i32) -> Option<(i32, i32, i32, i32)> {
    let (x0, y0, x1, y1) = crate::selection::content_bounds(src)?;
    let b = ((x0 - pad).max(0), (y0 - pad).max(0), (x1 + pad).min(w as i32), (y1 + pad).min(h as i32));
    (b.0 < b.2 && b.1 < b.3).then_some(b)
}

/// Плотный срез слоя (предумноженные f64) с кадром из нулей шириной 1 точка: двулинейная
/// выборка без поиска плитки, без проверок границ на каждый угол и без повторного перевода
/// u16→f64. Вне среза — прозрачность, как у `ColorMap::get`.
struct F64View {
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
    pw: usize,
    data: Vec<[f64; 4]>,
}

impl F64View {
    fn read(src: &ColorMap, x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        use crate::tile::TILE;
        let (x0, y0, x1, y1) = (x0.max(0), y0.max(0), x1, y1);
        let w = (x1 - x0).max(0) as usize;
        let h = (y1 - y0).max(0) as usize;
        if w == 0 || h == 0 {
            return Self { x0, y0, w: 0, h: 0, pw: 0, data: Vec::new() };
        }
        let pw = w + 2;
        let ph = h + 2;
        // `vec![[0.0; 4]; n]` для конкретного типа — ленивые нулевые страницы; строки
        // заполняются параллельно сразу из плиток (без промежуточного `Vec<Px>`).
        let mut data = vec![[0f64; 4]; pw * ph];
        let rows = ph.div_ceil(crate::threads()).max(1);
        let (kx0, kx1) = (x0.div_euclid(TILE), (x0 + w as i32 - 1).div_euclid(TILE));
        let k = 1.0 / ONE as f64;
        std::thread::scope(|scope| {
            for (n, chunk) in data.chunks_mut(rows * pw).enumerate() {
                scope.spawn(move || {
                    let gp0 = n * rows;
                    for (ry, row) in chunk.chunks_mut(pw).enumerate() {
                        let gp = gp0 + ry;
                        if gp == 0 || gp > h {
                            continue;
                        }
                        let gy = y0 + (gp - 1) as i32;
                        let ky = gy.div_euclid(TILE);
                        let trow = (gy - ky * TILE) * TILE;
                        for kx in kx0..=kx1 {
                            let Some(t) = src.tiles.get(&(kx, ky)) else { continue };
                            let (xs, xe) = (x0.max(kx * TILE), (x0 + w as i32).min((kx + 1) * TILE));
                            if xs >= xe {
                                continue;
                            }
                            let a = (trow + (xs - kx * TILE)) as usize;
                            let d = (xs - x0) as usize + 1;
                            for (p, o) in t.0[a..a + (xe - xs) as usize].iter().zip(&mut row[d..d + (xe - xs) as usize]) {
                                *o = p.map(|c| c as f64 * k);
                            }
                        }
                    }
                });
            }
        });
        Self { x0, y0, w, h, pw, data }
    }

    fn full(src: &ColorMap, w: u32, h: u32) -> Self {
        Self::read(src, 0, 0, w as i32, h as i32)
    }

    /// Точка слоя без выборки соседей (цвет уже в f64).
    #[inline]
    fn get(&self, x: i32, y: i32) -> [f64; 4] {
        if x < self.x0 || y < self.y0 || x >= self.x0 + self.w as i32 || y >= self.y0 + self.h as i32 {
            return [0.0; 4];
        }
        self.data[(y - self.y0 + 1) as usize * self.pw + (x - self.x0 + 1) as usize]
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn sample_avx2(&self, x: f64, y: f64) -> [f64; 4] {
        use std::arch::x86_64::*;
        let (lo_x, hi_x) = (self.x0 as f64 - 0.5, self.x0 as f64 + self.w as f64 + 0.5);
        let (lo_y, hi_y) = (self.y0 as f64 - 0.5, self.y0 as f64 + self.h as f64 + 0.5);
        if self.w == 0 || x < lo_x || x >= hi_x || y < lo_y || y >= hi_y {
            return [0.0; 4];
        }
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (ix, iy) = (fx.floor() as i32, fy.floor() as i32);
        let (tx, ty) = (fx - ix as f64, fy - iy as f64);
        let (bx, by) = ((ix - self.x0 + 1) as usize, (iy - self.y0 + 1) as usize);
        let i = by * self.pw + bx;
        let (a, b, c, d) = (self.data[i].as_ptr() as *const f64, self.data[i + 1].as_ptr() as *const f64, self.data[i + self.pw].as_ptr() as *const f64, self.data[i + self.pw + 1].as_ptr() as *const f64);
        let vtx = _mm256_set1_pd(tx);
        let vty = _mm256_set1_pd(ty);
        let v1x = _mm256_set1_pd(1.0 - tx);
        let v1y = _mm256_set1_pd(1.0 - ty);
        let top = _mm256_add_pd(_mm256_mul_pd(_mm256_loadu_pd(a), v1x), _mm256_mul_pd(_mm256_loadu_pd(b), vtx));
        let bot = _mm256_add_pd(_mm256_mul_pd(_mm256_loadu_pd(c), v1x), _mm256_mul_pd(_mm256_loadu_pd(d), vtx));
        let out = _mm256_add_pd(_mm256_mul_pd(top, v1y), _mm256_mul_pd(bot, vty));
        let mut r = [0f64; 4];
        _mm256_storeu_pd(r.as_mut_ptr(), out);
        r
    }

    /// Двулинейная выборка — та же арифметика, что у прежней `sample` по `ColorMap`.
    #[inline]
    fn sample(&self, x: f64, y: f64) -> [f64; 4] {
        let (lo_x, hi_x) = (self.x0 as f64 - 0.5, self.x0 as f64 + self.w as f64 + 0.5);
        let (lo_y, hi_y) = (self.y0 as f64 - 0.5, self.y0 as f64 + self.h as f64 + 0.5);
        if self.w == 0 || x < lo_x || x >= hi_x || y < lo_y || y >= hi_y {
            return [0.0; 4];
        }
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (ix, iy) = (fx.floor() as i32, fy.floor() as i32);
        let (tx, ty) = (fx - ix as f64, fy - iy as f64);
        let (bx, by) = ((ix - self.x0 + 1) as usize, (iy - self.y0 + 1) as usize);
        let i = by * self.pw + bx;
        let (a, b, c, d) = (self.data[i], self.data[i + 1], self.data[i + self.pw], self.data[i + self.pw + 1]);
        [0, 1, 2, 3].map(|i| (a[i] * (1.0 - tx) + b[i] * tx) * (1.0 - ty) + (c[i] * (1.0 - tx) + d[i] * tx) * ty)
    }
}

/// Общий проход: новая точка по координатам `f(x, y)` в пределах прямоугольника.
fn per_pixel(src: &ColorMap, b: (i32, i32, i32, i32), sel: &(dyn Fn(i32, i32) -> u32 + Sync), f: &(dyn Fn(i32, i32) -> [f64; 4] + Sync)) -> ColorMap {
    let (x0, y0, x1, y1) = b;
    write_computed(src, x0, y0, (x1 - x0) as usize, (y1 - y0) as usize, sel, |x, y| quant(f(x, y)))
}

/// «Хроматическая аберрация»: красный и синий расходятся на `intensity` px — по кругу от
/// середины холста (`radial`) или вдоль угла `angle` (градусы).
pub fn chromatic_aberration(src: &ColorMap, w: u32, h: u32, radial: bool, intensity: f64, angle: f64, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let pad = intensity.ceil() as i32 + 1;
    let Some(b) = canvas_bounds(src, w, h, pad) else { return src.clone() };
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let far = cx.hypot(cy).max(1.0);
    let (dx, dy) = (angle.to_radians().cos() * intensity, angle.to_radians().sin() * intensity);
    let view = F64View::read(src, b.0, b.1, b.2, b.3);
    let avx = {
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!("avx2")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    };
    per_pixel(src, b, sel, &|x, y| {
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        let (sx, sy) = if radial { ((px - cx) / far * intensity, (py - cy) / far * intensity) } else { (dx, dy) };
        // за краем холста — край (иначе у края цветная рамка)
        let cl = |x: f64, y: f64| (x.clamp(0.5, w as f64 - 0.5), y.clamp(0.5, h as f64 - 0.5));
        let ((rx, ry), (bx, by)) = (cl(px - sx, py - sy), cl(px + sx, py + sy));
        let smp = |x: f64, y: f64| {
            #[cfg(target_arch = "x86_64")]
            if avx {
                return unsafe { view.sample_avx2(x, y) };
            }
            let _ = avx;
            view.sample(x, y)
        };
        let r = smp(rx, ry);
        let g = view.get(x, y);
        let bl = smp(bx, by);
        let a = r[3].max(g[3]).max(bl[3]);
        [r[0], g[1], bl[2], a]
    })
}

/// «Шум»: случайная добавка ±сила/2 к каждой точке (цветной — к каждому каналу своя).
pub fn noise(src: &ColorMap, w: u32, h: u32, color: bool, strength: f64, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Some((x0, y0, x1, y1)) = canvas_bounds(src, w, h, 0) else { return src.clone() };
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let k = 1.0 / ONE as f64;
    write_computed_px(src, x0, y0, bw, bh, sel, |x, y, old| {
        let p = old.map(|c| c as f64 * k);
        let n = |s: u32| (hash01(x, y, s) - 0.5) * strength * p[3];
        let d = if color { [n(1), n(2), n(3)] } else { let g = n(1); [g, g, g] };
        quant([p[0] + d[0], p[1] + d[1], p[2] + d[2], p[3]])
    })
}

/// «Мозаика»: квадраты `tile` px (от угла холста) — среднее по квадрату.
pub fn mosaic(src: &ColorMap, w: u32, h: u32, tile: u32, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let t = tile.max(1) as i32;
    let Some((cx0, cy0, cx1, cy1)) = canvas_bounds(src, w, h, 0) else { return src.clone() };
    let (x0, y0) = (cx0.div_euclid(t) * t, cy0.div_euclid(t) * t);
    let (x1, y1) = ((cx1 + t - 1).div_euclid(t) * t, (cy1 + t - 1).div_euclid(t) * t);
    let (bx1, by1) = (x1.min(w as i32), y1.min(h as i32));
    let (bw, bh) = ((bx1 - x0) as usize, (by1 - y0) as usize);
    let k = 1.0 / ONE as f64;
    let px = read_rect_par(src, x0, y0, bw, bh);
    let (nx, ny) = (((x1 - x0) / t) as usize, ((y1 - y0) / t) as usize);
    // Средние по квадратам независимы: каждый квадрат суммируется в прежнем порядке (строки,
    // внутри строки — слева направо), но квадраты считаются параллельно.
    let grid: Vec<[f64; 4]> = par_rows(nx, ny, |i| {
        let (bx, by) = (i % nx, i / nx);
        let (tx, ty) = (x0 + bx as i32 * t, y0 + by as i32 * t);
        let mut s = [0f64; 4];
        let mut n = 0.0f64;
        for y in ty..(ty + t).min(h as i32) {
            for x in tx..(tx + t).min(w as i32) {
                let p = px[(y - y0) as usize * bw + (x - x0) as usize];
                for c in 0..4 {
                    s[c] += p[c] as f64 * k;
                }
                n += 1.0;
            }
        }
        s.map(|v| v / n.max(1.0))
    });
    write_computed(src, x0, y0, bw, bh, sel, |x, y| {
        let g = grid[((y - y0) / t) as usize * nx + ((x - x0) / t) as usize];
        quant(g)
    })
}

/// «Медиана»: каждый канал (с предумноженной альфой) — медиана окна (2r+1)×(2r+1); убирает
/// одиночные точки, сохраняя края. Радиус 1–5.
pub fn median(src: &ColorMap, w: u32, h: u32, radius: u32, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let r = radius.clamp(1, 5) as i32;
    let Some(b) = canvas_bounds(src, w, h, r) else { return src.clone() };
    let k = 1.0 / ONE as f64;
    // соседи всех точек рамки — в рамке, расширенной ещё на r (за содержимым всё равно пусто):
    // плотный буфер вместо поиска плитки на каждого соседа
    let (rx0, ry0) = ((b.0 - r).max(0), (b.1 - r).max(0));
    let (rx1, ry1) = ((b.2 + r).min(w as i32), (b.3 + r).min(h as i32));
    let rw = (rx1 - rx0) as usize;
    let px = read_rect_par(src, rx0, ry0, rw, (ry1 - ry0) as usize);
    let (bw, bh) = ((b.2 - b.0) as usize, (b.3 - b.1) as usize);
    let mut res = vec![[0f64; 4]; bw * bh];
    let threads = crate::threads();
    let rows = bh.div_ceil(threads).max(1);
    // Скользящая гистограмма по строке: три уровня 5+5+6 бит (32769 значений, 0..=ONE).
    // Медиана — та же порядковая статистика n/2, что у select_nth, но без сортировки окна
    // на каждую точку: при сдвиге на 1 px меняются только 2 столбца окна.
    const VALS: usize = ONE as usize + 1;
    const TOP_N: usize = 32;
    const MID_N: usize = 1024;
    struct Hist {
        top: Vec<u16>,
        mid: Vec<u16>,
        low: Vec<u16>,
        /// Курсор медианы по каналам: значение и число элементов строго меньше него.
        /// При сдвиге окна на 1 px медиана почти всегда смещается на 1–2 значения, поэтому
        /// двигаем курсор по гистограмме, а не ищем порядковую статистику с нуля.
        cur: [usize; 4],
        below: [usize; 4],
    }
    impl Hist {
        fn new() -> Self {
            Self {
                top: vec![0; 4 * TOP_N],
                mid: vec![0; 4 * MID_N],
                low: vec![0; 4 * VALS],
                cur: [0; 4],
                below: [0; 4],
            }
        }
        #[inline]
        fn clear(&mut self) {
            self.top.fill(0);
            self.mid.fill(0);
            self.low.fill(0);
            self.cur = [0; 4];
            self.below = [0; 4];
        }
        #[inline]
        fn add(&mut self, p: Px) {
            for c in 0..4 {
                let v = p[c].min(ONE as u16) as usize;
                if v < self.cur[c] {
                    self.below[c] += 1;
                }
                self.top[c * TOP_N + (v >> 11)] += 1;
                self.mid[c * MID_N + (v >> 6)] += 1;
                self.low[c * VALS + v] += 1;
            }
        }
        #[inline]
        fn sub(&mut self, p: Px) {
            for c in 0..4 {
                let v = p[c].min(ONE as u16) as usize;
                if v < self.cur[c] {
                    self.below[c] -= 1;
                }
                self.top[c * TOP_N + (v >> 11)] -= 1;
                self.mid[c * MID_N + (v >> 6)] -= 1;
                self.low[c * VALS + v] -= 1;
            }
        }
        /// Найти значение порядка `kth` и число элементов строго меньше него.
        #[inline]
        fn locate(&self, c: usize, kth: usize) -> (usize, usize) {
            let mut rem = kth;
            let tb = c * TOP_N;
            let mut t = 0usize;
            while t + 1 < TOP_N && rem >= self.top[tb + t] as usize {
                rem -= self.top[tb + t] as usize;
                t += 1;
            }
            let mb = c * MID_N + t * 32;
            let mut m = 0usize;
            while m + 1 < 32 && rem >= self.mid[mb + m] as usize {
                rem -= self.mid[mb + m] as usize;
                m += 1;
            }
            let base = (t << 11) | (m << 6);
            let lb = c * VALS + base;
            let mut l = 0usize;
            while l + 1 < 64 && rem >= self.low[lb + l] as usize {
                rem -= self.low[lb + l] as usize;
                l += 1;
            }
            (base + l, kth - rem)
        }
        #[inline]
        fn init(&mut self, kth: usize) {
            for c in 0..4 {
                let (v, b) = self.locate(c, kth);
                self.cur[c] = v;
                self.below[c] = b;
            }
        }
        #[inline]
        fn median(&mut self, kth: usize) -> [u16; 4] {
            let mut out = [0u16; 4];
            for c in 0..4 {
                let lb = c * VALS;
                let mut cur = self.cur[c];
                let mut below = self.below[c];
                let mut steps = 0usize;
                let mut jumped = false;
                while below > kth {
                    if steps >= 96 {
                        let (v, b) = self.locate(c, kth);
                        cur = v;
                        below = b;
                        jumped = true;
                        break;
                    }
                    if cur == 0 {
                        break;
                    }
                    cur -= 1;
                    below -= self.low[lb + cur] as usize;
                    steps += 1;
                }
                if !jumped {
                    while below + self.low[lb + cur] as usize <= kth {
                        if steps >= 96 {
                            let (v, b) = self.locate(c, kth);
                            cur = v;
                            below = b;
                            jumped = true;
                            break;
                        }
                        below += self.low[lb + cur] as usize;
                        cur += 1;
                        steps += 1;
                    }
                }
                self.cur[c] = cur;
                self.below[c] = below;
                out[c] = cur as u16;
            }
            out
        }
    }
    std::thread::scope(|scope| {
        for (n, chunk) in res.chunks_mut(rows * bw).enumerate() {
            let px = &px;
            scope.spawn(move || {
                let mut hist = Hist::new();
                for (ry, out_row) in chunk.chunks_mut(bw).enumerate() {
                    let y = b.1 + (n * rows + ry) as i32;
                    let ya = (y - r).max(0);
                    let yb = (y + r).min(h as i32 - 1);
                    let nrows = (yb - ya + 1) as usize;
                    hist.clear();
                    let x_lo = (b.0 - r).max(0);
                    let x_hi = (b.0 + r).min(w as i32 - 1);
                    for yy in ya..=yb {
                        let row = (yy - ry0) as usize * rw;
                        for xx in x_lo..=x_hi {
                            hist.add(px[row + (xx - rx0) as usize]);
                        }
                    }
                    let mut ncols = (x_hi - x_lo + 1) as usize;
                    hist.init((nrows * ncols) / 2);
                    for x in b.0..b.2 {
                        let med = hist.median((nrows * ncols) / 2);
                        let mut q = [med[0] as f64 * k, med[1] as f64 * k, med[2] as f64 * k, med[3] as f64 * k];
                        // предумножение: цвет не ярче альфы
                        for c in 0..3 {
                            q[c] = q[c].min(q[3]);
                        }
                        out_row[(x - b.0) as usize] = q;
                        // сдвиг окна на 1 px: убрать выпавший столбец, добавить вошедший
                        let new_lo = (x + 1 - r).max(0);
                        let old_lo = (x - r).max(0);
                        if new_lo > old_lo {
                            for yy in ya..=yb {
                                let row = (yy - ry0) as usize * rw;
                                hist.sub(px[row + (old_lo - rx0) as usize]);
                            }
                        }
                        let new_hi = (x + 1 + r).min(w as i32 - 1);
                        let old_hi = (x + r).min(w as i32 - 1);
                        if new_hi > old_hi {
                            for yy in ya..=yb {
                                let row = (yy - ry0) as usize * rw;
                                hist.add(px[row + (new_hi - rx0) as usize]);
                            }
                        }
                        ncols = (new_hi - new_lo + 1) as usize;
                    }
                }
            });
        }
    });
    write_back(src, b.0, b.1, bw, &res, sel)
}

/// «Кристаллизация»: ячейки Вороного вокруг точек сетки `cell` px со сдвигом `random` (0..1);
/// точка получает средний цвет своей ячейки. `tiling` — ячейки повторяются по краям холста.
pub fn crystallize(src: &ColorMap, w: u32, h: u32, cell: u32, random: f64, tiling: bool, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let c = cell.max(2) as i32;
    let (gw, gh) = ((w as i32 + c - 1) / c, (h as i32 + c - 1) / c);
    let site = |gx: i32, gy: i32| -> (f64, f64) {
        let (wx, wy) = if tiling { (gx.rem_euclid(gw), gy.rem_euclid(gh)) } else { (gx, gy) };
        let jx = (hash01(wx, wy, 7) - 0.5) * random;
        let jy = (hash01(wx, wy, 11) - 0.5) * random;
        ((gx as f64 + 0.5 + jx) * c as f64, (gy as f64 + 0.5 + jy) * c as f64)
    };
    let Some(b) = canvas_bounds(src, w, h, c) else { return src.clone() };
    let k = 1.0 / ONE as f64;
    let (bw, bh) = ((b.2 - b.0) as usize, (b.3 - b.1) as usize);
    let px = src.read_rect(b.0, b.1, bw, bh);
    // Точки Вороного нужны только для ячеек около содержимого: заранее считаем их один раз,
    // вместо повторного хеширования на каждую точку (и ещё раз — при выводе).
    let gx_min = b.0.div_euclid(c) - 1;
    let gx_max = (b.2 - 1).div_euclid(c) + 1;
    let gy_min = b.1.div_euclid(c) - 1;
    let gy_max = (b.3 - 1).div_euclid(c) + 1;
    let (sw, sh) = ((gx_max - gx_min + 1) as usize, (gy_max - gy_min + 1) as usize);
    let mut sites = vec![(0.0f64, 0.0f64); sw * sh];
    for gy in gy_min..=gy_max {
        for gx in gx_min..=gx_max {
            sites[(gy - gy_min) as usize * sw + (gx - gx_min) as usize] = site(gx, gy);
        }
    }
    // Ячейка-получатель каждой точки; диапазон владельцев — соседние ячейки [-1..=gw]×[-1..=gh].
    let cw = (gw + 2) as usize;
    let ch = (gh + 2) as usize;
    let owners: Vec<usize> = par_rows(bw, bh, |i| {
        let (x, y) = (b.0 + (i % bw) as i32, b.1 + (i / bw) as i32);
        let (gx, gy) = (x.div_euclid(c), y.div_euclid(c));
        let (pxf, pyf) = (x as f64 + 0.5, y as f64 + 0.5);
        let mut best = (f64::MAX, (gx, gy));
        for dy in -1..=1 {
            for dx in -1..=1 {
                let (sx, sy) = sites[(gy + dy - gy_min) as usize * sw + (gx + dx - gx_min) as usize];
                let d = (sx - pxf).powi(2) + (sy - pyf).powi(2);
                if d < best.0 {
                    best = (d, (gx + dx, gy + dy));
                }
            }
        }
        let (ox, oy) = best.1;
        let (ox, oy) = if tiling { (ox.rem_euclid(gw), oy.rem_euclid(gh)) } else { (ox, oy) };
        (oy + 1) as usize * cw + (ox + 1) as usize
    });
    // Суммы по ячейкам — в прежнем порядке обхода (строки сверху вниз, слева направо), чтобы
    // сложение f64 давало тот же результат до бита.
    let mut sums = vec![([0f64; 4], 0f64); cw * ch];
    for (i, p) in px.iter().enumerate() {
        let e = &mut sums[owners[i]];
        for (acc, &v) in e.0.iter_mut().zip(p) {
            *acc += v as f64 * k;
        }
        e.1 += 1.0;
    }
    let res: Vec<[f64; 4]> = par_rows(bw, bh, |i| {
        let (s, n) = sums[owners[i]];
        if n > 0.0 { s.map(|v| v / n) } else { [0.0; 4] }
    });
    write_back(src, b.0, b.1, bw, &res, sel)
}

/// Пресет и эффект «Ретро-плёнки».
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetroFilm {
    /// 0 — винтаж (выцветание), 1 — современный (холоднее), 2 — тёплый.
    pub preset: u8,
    /// 0 — нет, 1 — сепия, 2 — засветка, 3 — сепия и засветка.
    pub effect: u8,
    pub intensity: f64,
    pub noise: f64,
}

/// «Ретро-плёнка»: тон пресета, сепия, засветка от угла, шум и лёгкая аберрация.
pub fn retro_film(src: &ColorMap, w: u32, h: u32, r: RetroFilm, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let ca = chromatic_aberration(src, w, h, true, 2.0 * r.intensity, 0.0, &|_, _| ONE);
    let Some(b) = canvas_bounds(&ca, w, h, 0) else { return src.clone() };
    let (bw, bh) = ((b.2 - b.0) as usize, (b.3 - b.1) as usize);
    let capx = read_rect_par(&ca, b.0, b.1, bw, bh);
    let k = 1.0 / ONE as f64;
    let diag = (w as f64).hypot(h as f64).max(1.0);
    write_computed(src, b.0, b.1, bw, bh, sel, |x, y| {
        let p = capx[(y - b.1) as usize * bw + (x - b.0) as usize].map(|c| c as f64 * k);
        if p[3] <= 0.0 {
            return quant([0.0; 4]);
        }
        let mut c = [p[0] / p[3], p[1] / p[3], p[2] / p[3]];
        let t = r.intensity;
        // тон пресета
        let tone = match r.preset {
            1 => [0.96, 1.0, 1.06],
            2 => [1.08, 1.0, 0.88],
            _ => [1.04, 1.0, 0.92],
        };
        let fade = if r.preset == 0 { 0.12 * t } else { 0.05 * t };
        for i in 0..3 {
            c[i] = (c[i] * (1.0 + (tone[i] - 1.0) * t)) * (1.0 - fade) + fade * 0.5;
        }
        if r.effect & 1 != 0 {
            let l = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
            let sepia = [l * 1.07 + 0.05, l * 0.95 + 0.02, l * 0.75];
            for i in 0..3 {
                c[i] += (sepia[i] - c[i]) * t;
            }
        }
        if r.effect & 2 != 0 {
            // засветка: оранжевое пятно от левого верхнего угла
            let d = ((x as f64).hypot(y as f64) / diag).min(1.0);
            let leak = (1.0 - d * 1.6).max(0.0).powi(2) * t;
            let col = [1.0, 0.55, 0.2];
            for i in 0..3 {
                c[i] = c[i] + (1.0 - c[i]) * col[i] * leak;
            }
        }
        let n = (hash01(x, y, 3) - 0.5) * r.noise;
        let q = |i: usize| (c[i] + n).clamp(0.0, 1.0) * p[3];
        quant([q(0), q(1), q(2), p[3]])
    })
}

/// Настройки «Шума Перлина».
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Perlin {
    /// Размер узора, px.
    pub scale: f64,
    pub amplitude: f64,
    /// Ослабление каждой следующей октавы (0..1).
    pub attenuation: f64,
    /// Число октав.
    pub repetition: u32,
    pub offset: [f64; 2],
}

fn perlin2(x: f64, y: f64) -> f64 {
    let (xi, yi) = (x.floor() as i32, y.floor() as i32);
    let (xf, yf) = (x - xi as f64, y - yi as f64);
    let grad = |ix: i32, iy: i32, dx: f64, dy: f64| {
        let a = hash01(ix, iy, 99) * std::f64::consts::TAU;
        a.cos() * dx + a.sin() * dy
    };
    let fade = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v) = (fade(xf), fade(yf));
    let n00 = grad(xi, yi, xf, yf);
    let n10 = grad(xi + 1, yi, xf - 1.0, yf);
    let n01 = grad(xi, yi + 1, xf, yf - 1.0);
    let n11 = grad(xi + 1, yi + 1, xf - 1.0, yf - 1.0);
    let a = n00 + (n10 - n00) * u;
    let b = n01 + (n11 - n01) * u;
    a + (b - a) * v
}

/// «Шум Перлина»: облачный серый узор по всему холсту (содержимое слоя заменяется, как у CSP).
pub fn perlin_noise(src: &ColorMap, w: u32, h: u32, p: Perlin, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let (bw, bh) = (w as usize, h as usize);
    let reps = p.repetition.clamp(1, 10) as usize;
    // Параметры октав — те же умножения, что в исходном цикле на каждую точку.
    let mut octs = Vec::with_capacity(reps);
    {
        let (mut f, mut a) = (1.0 / p.scale.max(1.0), 1.0);
        for _ in 0..reps {
            octs.push((f, a));
            f *= 2.0;
            a *= p.attenuation;
        }
    }
    let mut out = vec![[0f64; 4]; bw * bh];
    let rows = bh.div_ceil(crate::threads()).max(1);
    std::thread::scope(|scope| {
        for (n, chunk) in out.chunks_mut(rows * bw).enumerate() {
            let octs = &octs;
            scope.spawn(move || {
                // Для мелких октав (f ≤ 1) cos/sin углов решётки зависят только от строки:
                // считаем таблицу на строку один раз и переиспользуем на все пиксели.
                struct Tabs {
                    f: f64,
                    a: f64,
                    yi: i32,
                    yf: f64,
                    xi_min: i32,
                    c0: Vec<f64>,
                    s0: Vec<f64>,
                    c1: Vec<f64>,
                    s1: Vec<f64>,
                }
                let mut tabs: Vec<Option<Tabs>> = Vec::with_capacity(reps);
                for &(f, a) in octs {
                    if f <= 1.0 {
                        let xi_min = ((0.0 + p.offset[0]) * f).floor() as i32;
                        let xi_max = (((bw.saturating_sub(1)) as f64 + p.offset[0]) * f).floor() as i32 + 1;
                        let len = (xi_max - xi_min + 1).max(0) as usize;
                        tabs.push(Some(Tabs { f, a, yi: 0, yf: 0.0, xi_min, c0: vec![0.0; len], s0: vec![0.0; len], c1: vec![0.0; len], s1: vec![0.0; len] }));
                    } else {
                        tabs.push(None);
                    }
                }
                for (ry, row) in chunk.chunks_mut(bw).enumerate() {
                    let y = n * rows + ry;
                    for (j, &(f, a)) in octs.iter().enumerate() {
                        let gy = (y as f64 + p.offset[1]) * f;
                        let yi = gy.floor() as i32;
                        let yf = gy - yi as f64;
                        if let Some(tb) = tabs[j].as_mut() {
                            tb.yi = yi;
                            tb.yf = yf;
                            let _ = a;
                            let len = tb.c0.len();
                            for k in 0..len {
                                let ix = tb.xi_min + k as i32;
                                let a0 = hash01(ix, yi, 99) * std::f64::consts::TAU;
                                tb.c0[k] = a0.cos();
                                tb.s0[k] = a0.sin();
                                let a1 = hash01(ix, yi + 1, 99) * std::f64::consts::TAU;
                                tb.c1[k] = a1.cos();
                                tb.s1[k] = a1.sin();
                            }
                        }
                    }
                    for (x, o) in row.iter_mut().enumerate() {
                        let mut sum = 0.0f64;
                        for (j, &(f, a)) in octs.iter().enumerate() {
                            let fx = (x as f64 + p.offset[0]) * f;
                            let val = if let Some(tb) = tabs[j].as_ref() {
                                let xi = fx.floor() as i32;
                                let xf = fx - xi as f64;
                                let yf = tb.yf;
                                let k = (xi - tb.xi_min) as usize;
                                let fade = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
                                let (u, v) = (fade(xf), fade(yf));
                                let n00 = tb.c0[k] * xf + tb.s0[k] * yf;
                                let n10 = tb.c0[k + 1] * (xf - 1.0) + tb.s0[k + 1] * yf;
                                let n01 = tb.c1[k] * xf + tb.s1[k] * (yf - 1.0);
                                let n11 = tb.c1[k + 1] * (xf - 1.0) + tb.s1[k + 1] * (yf - 1.0);
                                let aa = n00 + (n10 - n00) * u;
                                let bb = n01 + (n11 - n01) * u;
                                aa + (bb - aa) * v
                            } else {
                                perlin2(fx, (y as f64 + p.offset[1]) * f)
                            };
                            sum += val * a;
                        }
                        let v = (0.5 + sum * p.amplitude).clamp(0.0, 1.0);
                        *o = [v, v, v, 1.0];
                    }
                }
            });
        }
    });
    write_back(src, 0, 0, bw, &out, sel)
}

#[cfg(test)]
mod effect_tests {
    use super::*;
    use crate::pixel::{from_rgba8, to_rgba8};

    fn spot() -> ColorMap {
        let mut m = ColorMap::new();
        for y in 0..40 {
            for x in 0..40 {
                let v = if (10..30).contains(&x) { 200 } else { 50 };
                m.set(x, y, from_rgba8([v, v, v, 255]));
            }
        }
        m
    }

    #[test]
    fn effects_do_what_they_say() {
        let all = |_: i32, _: i32| ONE;
        // мозаика 10 px: квадрат 0..10 по x — ровный цвет
        let m = mosaic(&spot(), 40, 40, 10, &all);
        assert_eq!(to_rgba8(m.get(0, 0)), to_rgba8(m.get(9, 9)));
        // аберрация сдвигом вправо: у левого края светлой полосы красный уже тёмный, синий светлый
        let ca = chromatic_aberration(&spot(), 40, 40, false, 3.0, 0.0, &all);
        let c = to_rgba8(ca.get(11, 20));
        assert!(c[0] < c[2], "{c:?}");
        // шум серый меняет, но не трогает альфу
        let n = noise(&spot(), 40, 40, false, 0.5, &all);
        assert_ne!(to_rgba8(n.get(5, 5)), to_rgba8(spot().get(5, 5)));
        assert_eq!(n.get(5, 5)[3], ONE as u16);
        // кристаллизация — значения из исходных (средние по ячейкам), Перлин — непрозрачный серый
        let cr = crystallize(&spot(), 40, 40, 8, 0.5, false, &all);
        assert!(to_rgba8(cr.get(20, 20))[0] >= 50);
        let pn = perlin_noise(&ColorMap::new(), 32, 32, Perlin { scale: 8.0, amplitude: 1.0, attenuation: 0.5, repetition: 3, offset: [0.0, 0.0] }, &all);
        let g = to_rgba8(pn.get(5, 7));
        assert!(g[0] == g[1] && g[3] == 255);
    }
}

// ---------- «Размытие» как в Clip Studio Paint (0.8.34) ----------

/// Середина рисунка слоя (для радиального размытия, вращения и искажений), иначе холста.
pub fn content_center(src: &ColorMap, w: u32, h: u32) -> (f64, f64) {
    crate::selection::content_bounds(src).map_or((w as f64 / 2.0, h as f64 / 2.0), |(x0, y0, x1, y1)| ((x0 + x1) as f64 / 2.0, (y0 + y1) as f64 / 2.0))
}

/// «Среднее»: выделенное (или весь рисунок слоя) — одним средним цветом.
pub fn average(src: &ColorMap, w: u32, h: u32, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Some(b) = canvas_bounds(src, w, h, 0) else { return src.clone() };
    let k = 1.0 / ONE as f64;
    let (bw, bh) = ((b.2 - b.0) as usize, (b.3 - b.1) as usize);
    let px = read_rect_par(src, b.0, b.1, bw, bh);
    let (mut sum, mut n) = ([0f64; 4], 0f64);
    for y in 0..bh {
        for x in 0..bw {
            let s = sel(b.0 + x as i32, b.1 + y as i32) as f64 * k;
            if s > 0.0 {
                let p = px[y * bw + x];
                for c in 0..4 {
                    sum[c] += p[c] as f64 * k * s;
                }
                n += s;
            }
        }
    }
    if n <= 0.0 {
        return src.clone();
    }
    let avg = sum.map(|v| v / n);
    write_computed(src, b.0, b.1, bw, bh, sel, |_, _| quant(avg))
}

/// Размытие по линиям выборки: точка — среднее (или с весом «плавно») по `n` точкам `pts(x, y, t)`,
/// t от 0 до 1.
fn line_pixel_scalar(view: &F64View, ts: &[f64], ws: &[f64], wsum: f64, x: f64, y: f64, coords: &(dyn Fn(f64, f64, usize, f64) -> (f64, f64) + Sync)) -> [f64; 4] {
    let mut acc = [0f64; 4];
    for i in 0..ts.len() {
        let (sx, sy) = coords(x, y, i, ts[i]);
        let p = view.sample(sx, sy);
        for c in 0..4 {
            acc[c] += p[c] * ws[i];
        }
    }
    acc.map(|v| v / wsum)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn line_pixel_avx2(view: &F64View, ts: &[f64], ws: &[f64], wsum: f64, x: f64, y: f64, coords: &(dyn Fn(f64, f64, usize, f64) -> (f64, f64) + Sync)) -> [f64; 4] {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_pd();
    let mut acc = zero;
    let (lo_x, hi_x) = (view.x0 as f64 - 0.5, view.x0 as f64 + view.w as f64 + 0.5);
    let (lo_y, hi_y) = (view.y0 as f64 - 0.5, view.y0 as f64 + view.h as f64 + 0.5);
    for i in 0..ts.len() {
        let (sx, sy) = coords(x, y, i, ts[i]);
        let p = if view.w == 0 || sx < lo_x || sx >= hi_x || sy < lo_y || sy >= hi_y {
            zero
        } else {
            let (fx, fy) = (sx - 0.5, sy - 0.5);
            let (ix, iy) = (fx.floor() as i32, fy.floor() as i32);
            let (tx, ty) = (fx - ix as f64, fy - iy as f64);
            let (bx, by) = ((ix - view.x0 + 1) as usize, (iy - view.y0 + 1) as usize);
            let idx = by * view.pw + bx;
            let a = view.data[idx].as_ptr() as *const f64;
            let b = view.data[idx + 1].as_ptr() as *const f64;
            let c = view.data[idx + view.pw].as_ptr() as *const f64;
            let d = view.data[idx + view.pw + 1].as_ptr() as *const f64;
            let vtx = _mm256_set1_pd(tx);
            let vty = _mm256_set1_pd(ty);
            let v1x = _mm256_set1_pd(1.0 - tx);
            let v1y = _mm256_set1_pd(1.0 - ty);
            let top = _mm256_add_pd(_mm256_mul_pd(_mm256_loadu_pd(a), v1x), _mm256_mul_pd(_mm256_loadu_pd(b), vtx));
            let bot = _mm256_add_pd(_mm256_mul_pd(_mm256_loadu_pd(c), v1x), _mm256_mul_pd(_mm256_loadu_pd(d), vtx));
            _mm256_add_pd(_mm256_mul_pd(top, v1y), _mm256_mul_pd(bot, vty))
        };
        acc = _mm256_add_pd(acc, _mm256_mul_pd(p, _mm256_set1_pd(ws[i])));
    }
    let d = _mm256_div_pd(acc, _mm256_set1_pd(wsum));
    let mut r = [0f64; 4];
    _mm256_storeu_pd(r.as_mut_ptr(), d);
    r
}

/// Размытие по линиям выборки: точка — среднее (или с весом «плавно») по `n` точкам `pts(x, y, t)`,
/// t от 0 до 1.
fn line_blur<S: Fn(f64, f64, usize, f64) -> (f64, f64) + Sync>(src: &ColorMap, b: (i32, i32, i32, i32), samples: usize, smooth: bool, sel: &(dyn Fn(i32, i32) -> u32 + Sync), coords: S) -> ColorMap {
    let n = samples.max(1);
    let mut ts = Vec::with_capacity(n);
    let mut ws = Vec::with_capacity(n);
    let mut wsum = 0.0f64;
    for i in 0..n {
        let t = if n == 1 { 0.5 } else { i as f64 / (n - 1) as f64 };
        // «плавно» — треугольный вес к середине выборки
        let wt = if smooth { 1.0 - (2.0 * t - 1.0).abs() * 0.9 } else { 1.0 };
        ts.push(t);
        ws.push(wt);
        wsum += wt;
    }
    let view = F64View::read(src, b.0, b.1, b.2, b.3);
    let (x0, y0, x1, y1) = b;
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        return write_computed(src, x0, y0, bw, bh, sel, |x, y| quant(unsafe { line_pixel_avx2(&view, &ts, &ws, wsum, x as f64 + 0.5, y as f64 + 0.5, &coords) }));
    }
    write_computed(src, x0, y0, bw, bh, sel, |x, y| quant(line_pixel_scalar(&view, &ts, &ws, wsum, x as f64 + 0.5, y as f64 + 0.5, &coords)))
}

/// Направленное размытие: сила (px для движения, доля для радиального), угол (градусы, только
/// движение), направление (0 — в обе стороны, 1 — вперёд/наружу, 2 — назад/внутрь), «плавно».
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Streak {
    pub strength: f64,
    pub angle: f64,
    pub dir: u8,
    pub smooth: bool,
}

/// «Размытие в движении»: длина `strength` px под углом.
pub fn motion_blur(src: &ColorMap, w: u32, h: u32, st: Streak, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Streak { strength: len, angle, dir, smooth } = st;
    let Some(b) = canvas_bounds(src, w, h, len.ceil() as i32 + 1) else { return src.clone() };
    let (ux, uy) = (angle.to_radians().cos(), angle.to_radians().sin());
    let (a, z) = match dir {
        1 => (0.0, len),
        2 => (-len, 0.0),
        _ => (-len / 2.0, len / 2.0),
    };
    line_blur(src, b, (len.ceil() as usize).clamp(1, 400), smooth, sel, move |x, y, _i, t| {
        let d = a + (z - a) * t;
        (x - ux * d, y - uy * d)
    })
}

/// «Радиальное размытие»: вдоль луча от центра на долю `strength` расстояния.
pub fn radial_blur(src: &ColorMap, w: u32, h: u32, center: (f64, f64), st: Streak, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Streak { strength, dir, smooth, .. } = st;
    let Some(b) = canvas_bounds(src, w, h, 0).map(|_| (0, 0, w as i32, h as i32)) else { return src.clone() };
    let (a, z) = match dir {
        1 => (0.0, strength),
        2 => (-strength, 0.0),
        _ => (-strength / 2.0, strength / 2.0),
    };
    let far = (w as f64).hypot(h as f64);
    line_blur(src, b, ((strength * far).ceil() as usize).clamp(1, 200), smooth, sel, move |x, y, _i, t| {
        let k = 1.0 - (a + (z - a) * t);
        (center.0 + (x - center.0) * k, center.1 + (y - center.1) * k)
    })
}

/// «Размытие вращением»: по дуге вокруг центра на `angle` градусов; `dir` 0 — в обе стороны,
/// 1 — по часовой, 2 — против.
pub fn spin_blur(src: &ColorMap, w: u32, h: u32, center: (f64, f64), angle: f64, dir: u8, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let b = (0, 0, w as i32, h as i32);
    if crate::selection::content_bounds(src).is_none() {
        return src.clone();
    }
    let ang = angle.to_radians();
    let (a, z) = match dir {
        1 => (0.0, ang),
        2 => (-ang, 0.0),
        _ => (-ang / 2.0, ang / 2.0),
    };
    let far = (w as f64).hypot(h as f64) / 2.0;
    let n = ((ang * far).ceil() as usize).clamp(1, 360);
    // Угол поворота зависит только от номера выборки, а не от пикселя: sin/cos считаем
    // один раз на выборку (иначе это десятки миллионов вызовов sin_cos на кадр).
    let table: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            let t = if n == 1 { 0.5 } else { i as f64 / (n - 1) as f64 };
            let r = -(a + (z - a) * t);
            r.sin_cos()
        })
        .collect();
    line_blur(src, b, n, true, sel, move |x, y, i, _t| {
        let (s, c) = table[i];
        let (dx, dy) = (x - center.0, y - center.1);
        (center.0 + dx * c - dy * s, center.1 + dx * s + dy * c)
    })
}

/// «Размытие» и «Сильное размытие»: квадрат `2r + 1` (r = 1 и 2), дважды — мягче, как у CSP.
pub fn box_blur(src: &ColorMap, w: u32, h: u32, r: i32, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Some((x0, y0, bw, bh, mut buf)) = dense(src, w, h, 2 * r + 1) else { return src.clone() };
    let div = (2 * r + 1) as f64;
    let ri = r.max(0) as usize;
    let l = 2 * ri + 1;
    for _ in 0..2 {
        let prev = &buf;
        // Горизонтальный и вертикальный проходы слиты в один: на каждый диапазон строк
        // держим кольцо из `2r+1` горизонтально усреднённых строк. Арифметика и порядок
        // суммирования — как в двух отдельных проходах (результат бит-в-бит тот же),
        // но вместо четырёх полных проходов по 16 МБ — два.
        buf = par_rows_init(bw, bh, move |r0, dst| {
            let mut ring = vec![[0f64; 4]; l * bw];
            let horiz_row = |yc: usize, out: &mut [[f64; 4]]| {
                let row = &prev[yc * bw..(yc + 1) * bw];
                for (x, o) in out.iter_mut().enumerate() {
                    let xi = x as isize;
                    let mut acc = [0f64; 4];
                    for d in -(ri as isize)..=ri as isize {
                        let p = row[(xi + d).clamp(0, bw as isize - 1) as usize];
                        for c in 0..4 {
                            acc[c] += p[c];
                        }
                    }
                    *o = acc.map(|v| v / div);
                }
            };
            for d in -(ri as isize)..=ri as isize {
                let yc = (r0 as isize + d).clamp(0, bh as isize - 1) as usize;
                let slot = yc % l;
                horiz_row(yc, &mut ring[slot * bw..(slot + 1) * bw]);
            }
            let nrows = dst.len() / bw;
            for ry in 0..nrows {
                let y = r0 + ry;
                if ry > 0 {
                    let yc = (y as isize + ri as isize).clamp(0, bh as isize - 1) as usize;
                    let slot = yc % l;
                    horiz_row(yc, &mut ring[slot * bw..(slot + 1) * bw]);
                }
                let orow = &mut dst[ry * bw..(ry + 1) * bw];
                for (x, o) in orow.iter_mut().enumerate() {
                    let mut acc = [0f64; 4];
                    for d in -(ri as isize)..=ri as isize {
                        let yc = (y as isize + d).clamp(0, bh as isize - 1) as usize;
                        let p = ring[(yc % l) * bw + x];
                        for c in 0..4 {
                            acc[c] += p[c];
                        }
                    }
                    *o = acc.map(|v| v / div);
                }
            }
        });
    }
    write_computed(src, x0, y0, bw, bh, sel, |x, y| {
        quant(buf[(y - y0) as usize * bw + (x - x0) as usize])
    })
}

/// «Сглаживание»: размытие 3×3 только там, где край — разница с соседями больше порога (ступеньки
/// линий), ровные места не трогаются.
pub fn smoothing(src: &ColorMap, w: u32, h: u32, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let Some((x0, y0, x1, y1)) = canvas_bounds(src, w, h, 1) else { return src.clone() };
    let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let (rx0, ry0) = ((x0 - 1).max(0), (y0 - 1).max(0));
    let (rx1, ry1) = ((x1 + 1).min(w as i32), (y1 + 1).min(h as i32));
    let (rw, rh) = ((rx1 - rx0) as usize, (ry1 - ry0) as usize);
    let px = read_rect_par(src, rx0, ry0, rw, rh);
    let k = 1.0 / ONE as f64;
    write_computed(src, x0, y0, bw, bh, sel, |gx, gy| {
        let (x, y) = ((gx - rx0) as isize, (gy - ry0) as isize);
        let at = |x: isize, y: isize| px[y.clamp(0, rh as isize - 1) as usize * rw + x.clamp(0, rw as isize - 1) as usize];
        let cv = |p: Px| p.map(|v| v as f64 * k);
        let c = cv(at(x, y));
        let edge = [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)].iter().any(|&(dx, dy)| {
            let n = cv(at(x + dx, y + dy));
            (0..4).any(|k| (n[k] - c[k]).abs() > 0.25)
        });
        if !edge {
            return quant(c);
        }
        let mut acc = [0f64; 4];
        for (dy, wy) in [(-1isize, 1.0), (0, 2.0), (1, 1.0)] {
            for (dx, wx) in [(-1isize, 1.0), (0, 2.0), (1, 1.0)] {
                let p = cv(at(x + dx, y + dy));
                for k in 0..4 {
                    acc[k] += p[k] * wx * wy;
                }
            }
        }
        quant(acc.map(|v| v / 16.0))
    })
}

/// «Размытие линзы»: усреднение по кругу (или многоугольнику с `sides` ≥ 3 углами) радиуса
/// `radius`; светлые места усиливаются (блики) в доле `highlight`. Круг считается полосами строк
/// с накопленными суммами — быстро и для больших радиусов.
pub fn lens_blur(src: &ColorMap, w: u32, h: u32, radius: f64, sides: u32, highlight: f64, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let r = radius.max(0.5).ceil() as i32;
    let Some((x0, y0, bw, bh, buf)) = dense(src, w, h, r) else { return src.clone() };
    // блики: значения поднимаются в степень перед усреднением и возвращаются после
    let gamma = 1.0 + 2.0 * highlight.clamp(0.0, 1.0);
    let fast2 = gamma == 2.0;
    // ширина фигуры в строке dy: круг или правильный многоугольник
    let half = |dy: i32| -> f64 {
        let y = dy as f64;
        if sides < 3 {
            return (radius * radius - y * y).max(0.0).sqrt();
        }
        // наибольшее |x| точки многоугольника на высоте y (вершина сверху)
        let n = sides as f64;
        let mut best = -1.0f64;
        for i in 0..sides {
            let a0 = std::f64::consts::FRAC_PI_2 + i as f64 * std::f64::consts::TAU / n;
            let a1 = a0 + std::f64::consts::TAU / n;
            let (p0, p1) = ((radius * a0.cos(), radius * a0.sin()), (radius * a1.cos(), radius * a1.sin()));
            if (p0.1 - y) * (p1.1 - y) <= 0.0 && (p1.1 - p0.1).abs() > 1e-9 {
                let t = (y - p0.1) / (p1.1 - p0.1);
                best = best.max((p0.0 + (p1.0 - p0.0) * t).abs());
            }
        }
        best.max(0.0)
    };
    let spans: Vec<(i32, i32)> = (-r..=r).map(|dy| (dy, half(dy).floor() as i32)).filter(|s| s.1 >= 0 || s.0 == 0).collect();
    // Накопленные суммы по строкам (строки — по потокам). Линейный цвет (степень gamma)
    // считаем прямо здесь, не сохраняя отдельный 16-МБ буфер `lin`.
    let pre = {
        let buf = &buf;
        par_rows_init(bw + 1, bh, move |r0, dst| {
            for ry in 0..dst.len() / (bw + 1) {
                let y = r0 + ry;
                let row = &mut dst[ry * (bw + 1)..(ry + 1) * (bw + 1)];
                row[0] = [0f64; 4];
                for x in 0..bw {
                    let q = buf[y * bw + x];
                    let p = if q[3] <= 0.0 {
                        [0.0; 4]
                    } else if fast2 {
                        let f = |c: f64| {
                            let t = (c / q[3]).clamp(0.0, 1.0);
                            t * t * q[3]
                        };
                        [f(q[0]), f(q[1]), f(q[2]), q[3]]
                    } else {
                        let f = |c: f64| (c / q[3]).clamp(0.0, 1.0).powf(gamma) * q[3];
                        [f(q[0]), f(q[1]), f(q[2]), q[3]]
                    };
                    let a = row[x];
                    row[x + 1] = [a[0] + p[0], a[1] + p[1], a[2] + p[2], a[3] + p[3]];
                }
            }
        })
    };
    let inv_gamma = 1.0 / gamma;
    // Выход считаем вертикальными полосами столбцов: для полосы шириной ~80 px все 41
    // строки `pre` вокруг текущей строки занимают ~100 КБ и остаются в L2 между соседними
    // строками (при обходе по строкам на всю ширину это 1.2 МБ и постоянные промахи в L3).
    let out: Vec<Px> = {
        let pre = &pre;
        let spans = &spans;
        let len = bw * bh;
        let mut out_v: Vec<Px> = Vec::with_capacity(len);
        let addr = out_v.as_mut_ptr() as usize;
        let threads = crate::threads().min(bw).max(1);
        let cols = bw.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for n in 0..bw.div_ceil(cols) {
                let x0b = n * cols;
                let x1b = (x0b + cols).min(bw);
                if x0b >= x1b {
                    continue;
                }
                scope.spawn(move || {
                    let nx = x1b - x0b;
                    let mut acc = vec![[0f64; 4]; nx];
                    let mut ns = vec![0f64; nx];
                    for y in 0..bh {
                        acc.fill([0.0; 4]);
                        ns.fill(0.0);
                        for &(dy, hw) in spans {
                            let yy = y as i32 + dy;
                            if yy < 0 || yy >= bh as i32 {
                                continue;
                            }
                            let base = yy as usize * (bw + 1);
                            let rowpre = &pre[base..base + bw + 1];
                            for j in 0..nx {
                                let x = x0b + j;
                                let a = ((x as i32 - hw).max(0)) as usize;
                                let z = ((x as i32 + hw + 1) as usize).min(bw);
                                if a >= z {
                                    continue;
                                }
                                let (pa, pz) = (rowpre[a], rowpre[z]);
                                let q = &mut acc[j];
                                q[0] += pz[0] - pa[0];
                                q[1] += pz[1] - pa[1];
                                q[2] += pz[2] - pa[2];
                                q[3] += pz[3] - pa[3];
                                ns[j] += (z - a) as f64;
                            }
                        }
                        let row_off = y * bw + x0b;
                        if inv_gamma == 0.5 {
                            for j in 0..nx {
                                let p = acc[j].map(|v| v / ns[j].max(1.0));
                                let px = if p[3] <= 0.0 {
                                    quant([0.0; 4])
                                } else {
                                    let f = |c: f64| (c / p[3]).clamp(0.0, 1.0).sqrt() * p[3];
                                    quant([f(p[0]), f(p[1]), f(p[2]), p[3]])
                                };
                                unsafe { (addr as *mut Px).add(row_off + j).write(px) };
                            }
                        } else {
                            for j in 0..nx {
                                let p = acc[j].map(|v| v / ns[j].max(1.0));
                                let px = if p[3] <= 0.0 {
                                    quant([0.0; 4])
                                } else {
                                    let f = |c: f64| (c / p[3]).clamp(0.0, 1.0).powf(inv_gamma) * p[3];
                                    quant([f(p[0]), f(p[1]), f(p[2]), p[3]])
                                };
                                unsafe { (addr as *mut Px).add(row_off + j).write(px) };
                            }
                        }
                    }
                });
            }
        });
        unsafe { out_v.set_len(len) };
        out_v
    };
    write_px_back(src, x0, y0, bw, &out, sel)
}

/// Вид искажения (подменю «Искажение» как в Clip Studio Paint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DistortKind {
    Pinch,
    Ripple,
    Fisheye,
    Polar,
    Wave,
    Twirl,
}

/// Настройки искажения.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Distort {
    pub kind: DistortKind,
    /// Середина (точки холста) и радиус действия (px): щипок, рябь, «рыбий глаз», скручивание;
    /// у полярных координат — только середина.
    pub center: (f64, f64),
    pub radius: f64,
    /// Щипок −1…1 (плюс — к середине), «рыбий глаз» 0…1, скручивание — угол в градусах.
    pub amount: f64,
    /// Рябь и волна: размах и длина волны (px); волна: угол сдвига (градусы) и форма
    /// (0 — синус, 1 — треугольник, 2 — прямоугольник).
    pub amplitude: f64,
    pub wavelength: f64,
    pub angle: f64,
    pub shape: u8,
    /// Полярные координаты: из прямоугольных в полярные (`true`) или обратно.
    pub to_polar: bool,
}

/// Откуда взять точку `(px, py)` после искажения; `None` — точка не сдвигается.
fn distort_source(d: &Distort, w: u32, h: u32, px: f64, py: f64) -> Option<(f64, f64)> {
    use std::f64::consts::{FRAC_PI_2, TAU};
    let (cx, cy) = d.center;
    let (dx, dy) = (px - cx, py - cy);
    let r = dx.hypot(dy);
    let t = r / d.radius.max(1.0);
    let scaled = |k: f64| Some((cx + dx * k, cy + dy * k));
    let local = t < 1.0 && r > 0.0;
    match d.kind {
        // щипок: множитель sin(π/2·t)^(−a) — на краю круга 1, к середине растёт (сжатие) или падает
        DistortKind::Pinch if local => scaled((t * FRAC_PI_2).sin().powf(-0.75 * d.amount.clamp(-1.0, 1.0))),
        // «рыбий глаз»: r' = r·(1 − s + s·t²) — середина увеличена в 1/(1 − s) раз
        DistortKind::Fisheye if local => {
            let s = d.amount.clamp(0.0, 0.95);
            scaled(1.0 - s + s * t * t)
        }
        // скручивание: поворот на угол·(1 − t)², к краю круга сходит на нет
        DistortKind::Twirl if local => {
            let (sn, cs) = (-d.amount.to_radians() * (1.0 - t) * (1.0 - t)).sin_cos();
            Some((cx + dx * cs - dy * sn, cy + dx * sn + dy * cs))
        }
        // рябь: сдвиг вдоль луча на размах·sin(2πr/λ); затухает к краю круга и в первые
        // полволны у середины (иначе середина выворачивается)
        DistortKind::Ripple if local => {
            let lam = d.wavelength.max(1.0);
            scaled((r + d.amplitude * (TAU * r / lam).sin() * (1.0 - t) * (2.0 * r / lam).min(1.0)) / r)
        }
        DistortKind::Wave => {
            let (sn, cs) = d.angle.to_radians().sin_cos();
            let q = (-px * sn + py * cs) / d.wavelength.max(1.0);
            let f = match d.shape {
                1 => 4.0 * ((q - 0.25).rem_euclid(1.0) - 0.5).abs() - 1.0,
                2 => {
                    if q.rem_euclid(1.0) < 0.5 {
                        1.0
                    } else {
                        -1.0
                    }
                }
                _ => (TAU * q).sin(),
            };
            Some((px - cs * d.amplitude * f, py - sn * d.amplitude * f))
        }
        // полярные: верх прямоугольника — середина круга, ширина — оборот по часовой от 12 часов;
        // радиус круга — половина меньшей стороны холста
        DistortKind::Polar => {
            let rm = w.min(h) as f64 / 2.0;
            if d.to_polar {
                let turn = (dx.atan2(-dy) / TAU).rem_euclid(1.0);
                Some((turn * w as f64, r / rm * h as f64))
            } else {
                let (sn, cs) = (px / w as f64 * TAU).sin_cos();
                let rr = py / h as f64 * rm;
                Some((cx + rr * sn, cy - rr * cs))
            }
        }
        _ => None,
    }
}

/// «Искажение»: каждая точка холста берётся из места, которое даёт `distort_source`
/// (двулинейно; за краем холста — край).
pub fn distort(src: &ColorMap, w: u32, h: u32, d: &Distort, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    if crate::selection::content_bounds(src).is_none() {
        return src.clone();
    }
    let view = F64View::full(src, w, h);
    let avx = {
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!("avx2")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    };
    per_pixel(src, (0, 0, w as i32, h as i32), sel, &|x, y| {
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        match distort_source(d, w, h, px, py) {
            Some((sx, sy)) => {
                let (sx, sy) = (sx.clamp(0.5, w as f64 - 0.5), sy.clamp(0.5, h as f64 - 0.5));
                #[cfg(target_arch = "x86_64")]
                if avx {
                    return unsafe { view.sample_avx2(sx, sy) };
                }
                let _ = avx;
                view.sample(sx, sy)
            }
            None => view.get(x, y),
        }
    })
}

/// Один горизонтальный проход скользящего среднего (та же арифметика, что в цикле по строке).
fn blur_gray_row(src: &[f64], out: &mut [f64], w: usize, h: usize, r: usize) {
    let div = (2 * r + 1) as f64;
    let ri = r as isize;
    let rows = h.div_ceil(crate::threads()).max(1);
    std::thread::scope(|scope| {
        for (n, chunk) in out.chunks_mut(rows * w).enumerate() {
            let src = &*src;
            scope.spawn(move || {
                for (ry, orow) in chunk.chunks_mut(w).enumerate() {
                    let line = n * rows + ry;
                    if line >= h {
                        continue;
                    }
                    let row = &src[line * w..(line + 1) * w];
                    let at = |i: isize| row[i.clamp(0, w as isize - 1) as usize];
                    let mut acc: f64 = (-ri..=ri).map(|k| at(k)).sum();
                    for i in 0..w as isize {
                        orow[i as usize] = acc / div;
                        acc += at(i + ri + 1) - at(i - ri);
                    }
                }
            });
        }
    });
}

/// Размытие серого буфера: три прохода квадратом радиуса `r` (почти гаусс); за краем — край.
/// Горизонтальный проход — скользящее среднее по строкам, вертикальный — по столбцам в
/// параллельных блоках (без шести транспонирований и копий на итерацию). Порядок сложения
/// тот же, что в старом «транспонируй и повтори», — значения бит-в-бит совпадают.
fn blur_gray(mut buf: Vec<f64>, bw: usize, bh: usize, r: usize) -> Vec<f64> {
    if r == 0 || buf.is_empty() {
        return buf;
    }
    let div = (2 * r + 1) as f64;
    let ri = r as isize;
    let len = bw * bh;
    for _ in 0..3 {
        let tmp = {
            let src = &buf;
            par_rows_init(bw, bh, move |r0, dst| {
                let nrows = dst.len() / bw;
                for ry in 0..nrows {
                    let line = r0 + ry;
                    let row = &src[line * bw..(line + 1) * bw];
                    let at = |i: isize| row[i.clamp(0, bw as isize - 1) as usize];
                    let mut acc: f64 = (-ri..=ri).map(|k| at(k)).sum();
                    let orow = &mut dst[ry * bw..(ry + 1) * bw];
                    for i in 0..bw as isize {
                        orow[i as usize] = acc / div;
                        acc += at(i + ri + 1) - at(i - ri);
                    }
                }
            })
        };
        let mut next: Vec<f64> = Vec::with_capacity(len);
        let addr = next.as_mut_ptr() as usize;
        let threads = crate::threads().min(bw).max(1);
        let cols = bw.div_ceil(threads).max(1);
        {
            let tmp = &tmp;
            std::thread::scope(|scope| {
                for n in 0..bw.div_ceil(cols) {
                    let x0 = n * cols;
                    let x1 = (x0 + cols).min(bw);
                    if x0 >= x1 {
                        continue;
                    }
                    scope.spawn(move || {
                        let nx = x1 - x0;
                        let mut acc = vec![0f64; nx];
                        for k in -ri..=ri {
                            let yy = k.clamp(0, bh as isize - 1) as usize;
                            let row = &tmp[yy * bw + x0..yy * bw + x1];
                            for j in 0..nx {
                                acc[j] += row[j];
                            }
                        }
                        for y in 0..bh {
                            for j in 0..nx {
                                unsafe {
                                    (addr as *mut f64).add(y * bw + x0 + j).write(acc[j] / div);
                                }
                            }
                            let old = (y as isize - ri).clamp(0, bh as isize - 1) as usize;
                            let new = (y as isize + ri + 1).clamp(0, bh as isize - 1) as usize;
                            let old_row = &tmp[old * bw + x0..old * bw + x1];
                            let new_row = &tmp[new * bw + x0..new * bw + x1];
                            for j in 0..nx {
                                acc[j] += new_row[j] - old_row[j];
                            }
                        }
                    });
                }
            });
        }
        unsafe { next.set_len(len) };
        buf = next;
    }
    buf
}

fn luma(c: [f64; 3]) -> f64 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

/// «Карандашный рисунок» (своя версия; у CSP способ закрыт).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pencil {
    /// Толщина линий, px (радиус размытия для осветления основы).
    pub thickness: f64,
    /// Темнота линий 0…1.
    pub darkness: f64,
    /// Штриховка тёмных мест 0…1.
    pub hatching: f64,
    /// Оставить цвет (иначе серый карандаш).
    pub color: bool,
}

/// Карандашный рисунок: серое поверх белого делится на своё размытие (осветление основы) —
/// ровные места белеют, края остаются линиями; темнота — степень, штриховка — шум, вытянутый по
/// диагонали, в тёмных местах. Альфа слоя сохраняется.
pub fn pencil_drawing(src: &ColorMap, w: u32, h: u32, p: Pencil, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let r = p.thickness.round().max(1.0) as usize;
    let Some((x0, y0, bw, bh, buf)) = dense(src, w, h, 3 * r as i32) else { return src.clone() };
    let n = buf.len();
    let white: Vec<[f64; 3]> = par_rows(bw, bh, |i| {
        let q = buf[i];
        [q[0] + 1.0 - q[3], q[1] + 1.0 - q[3], q[2] + 1.0 - q[3]]
    });
    let gray: Vec<f64> = {
        let white = &white;
        par_rows(bw, bh, |i| luma(white[i]))
    };
    let mut soft: Vec<f64> = Vec::with_capacity(n);
    soft.extend_from_slice(&gray);
    let soft = blur_gray(soft, bw, bh, r);
    let gamma = 1.0 + 3.0 * p.darkness;
    let res: Vec<[f64; 4]> = par_rows(bw, bh, |i| {
            let mut s = (gray[i] / soft[i].max(1e-4)).min(1.0).powf(gamma);
            if p.hatching > 0.0 {
                let (x, y) = (x0 + (i % bw) as i32, y0 + (i / bw) as i32);
                let n = (0..12).map(|k| hash01(x - k, y + k, 7)).sum::<f64>() / 12.0;
                let streak = ((n - 0.5) * 5.0 + 0.5).clamp(0.0, 1.0);
                s *= 1.0 - p.hatching * (1.0 - soft[i]) * streak;
            }
            let a = buf[i][3];
            let c = if p.color { white[i].map(|v| v * s) } else { [s; 3] };
            [c[0] * a, c[1] * a, c[2] * a, a]
        });
    write_back(src, x0, y0, bw, &res, sel)
}

/// «Художественный» (своя версия): сглаживание Кувахары, плакатные уровни и тёмные контуры.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Artistic {
    /// Радиус сглаживания (мазка), px.
    pub radius: u32,
    /// Уровней на канал (2–16), 0 — без плаката.
    pub levels: u32,
    /// Контуры 0…1 (0 — без контуров).
    pub edges: f64,
}

/// Художественный: у каждой точки из четырёх квадратов `(r+1)²` вокруг берётся средний цвет
/// самого ровного (наименьший разброс яркости) — мазки с чёткими краями; затем уровни яркости и
/// контур по Собелю на яркости.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn artistic_sat_avx2(buf: &[[f64; 4]], bw: usize, bh: usize, sat: *mut [f64; 8]) {
    use std::arch::x86_64::*;
    let sw = bw + 1;
    let p = sat as *mut f64;
    for x in 0..sw * 8 {
        *p.add(x) = 0.0;
    }
    let zero = _mm256_setzero_pd();
    for y in 1..=bh {
        let prev = p.add((y - 1) * sw * 8);
        let cur = p.add(y * sw * 8);
        for c in 0..8 {
            *cur.add(c) = 0.0;
        }
        for x in 1..=bw {
            let q = buf[(y - 1) * bw + (x - 1)];
            let l = luma([q[0], q[1], q[2]]);
            let vlo = _mm256_set_pd(q[3], q[2], q[1], q[0]);
            let vhi = _mm256_set_pd(0.0, 0.0, l * l, l);
            let top = _mm256_loadu_pd(prev.add(x * 8));
            let top_hi = _mm256_loadu_pd(prev.add(x * 8 + 4));
            let left = _mm256_loadu_pd(cur.add((x - 1) * 8));
            let left_hi = _mm256_loadu_pd(cur.add((x - 1) * 8 + 4));
            let tl = _mm256_loadu_pd(prev.add((x - 1) * 8));
            let tl_hi = _mm256_loadu_pd(prev.add((x - 1) * 8 + 4));
            // Тот же порядок: (v + top) + left - tl.
            let lo = _mm256_sub_pd(_mm256_add_pd(_mm256_add_pd(vlo, top), left), tl);
            let hi = _mm256_sub_pd(_mm256_add_pd(_mm256_add_pd(vhi, top_hi), left_hi), tl_hi);
            _mm256_storeu_pd(cur.add(x * 8), lo);
            _mm256_storeu_pd(cur.add(x * 8 + 4), hi);
        }
    }
    let _ = zero;
}

fn artistic_sat_scalar(buf: &[[f64; 4]], bw: usize, bh: usize, sat: *mut [f64; 8]) {
    let sw = bw + 1;
    unsafe {
        for x in 0..sw {
            *sat.add(x) = [0.0; 8];
        }
        for y in 1..=bh {
            *sat.add(y * sw) = [0.0; 8];
            for x in 1..=bw {
                let q = buf[(y - 1) * bw + (x - 1)];
                let l = luma([q[0], q[1], q[2]]);
                let v = [q[0], q[1], q[2], q[3], l, l * l, 0.0, 0.0];
                let top = *sat.add((y - 1) * sw + x);
                let left = *sat.add(y * sw + x - 1);
                let tl = *sat.add((y - 1) * sw + x - 1);
                let mut out = [0.0; 8];
                for c in 0..8 {
                    out[c] = v[c] + top[c] + left[c] - tl[c];
                }
                *sat.add(y * sw + x) = out;
            }
        }
    }
}

pub fn artistic(src: &ColorMap, w: u32, h: u32, a: Artistic, sel: &(dyn Fn(i32, i32) -> u32 + Sync)) -> ColorMap {
    let r = a.radius.max(1) as isize;
    let Some((x0, y0, bw, bh, buf)) = dense(src, w, h, r as i32 + 2) else { return src.clone() };
    let sw = bw + 1;
    // 2D-префиксные суммы: рекуррентность `v + top + left - top_left` сохраняется бит-в-бит,
    // но 6 каналов считаются одной AVX2-операцией за клетку в последовательном порядке строк.
    let sat_len = sw * (bh + 1);
    let mut sat_vec: Vec<[f64; 8]> = Vec::with_capacity(sat_len);
    let sat_addr = sat_vec.as_mut_ptr();
    #[cfg(target_arch = "x86_64")]
    if std::env::var_os("GRAZY_ART_SCALAR").is_none() && std::arch::is_x86_feature_detected!("avx2") {
        unsafe { artistic_sat_avx2(&buf, bw, bh, sat_addr) };
    } else {
        artistic_sat_scalar(&buf, bw, bh, sat_addr);
    }
    #[cfg(not(target_arch = "x86_64"))]
    artistic_sat_scalar(&buf, bw, bh, sat_addr);
    let sat = unsafe {
        sat_vec.set_len(sat_len);
        sat_vec
    };
    let smooth: Vec<[f64; 4]> = par_rows(bw, bh, |i| {
        let (x, y) = ((i % bw) as isize, (i / bw) as isize);
        let mut best = (f64::MAX, buf[i]);
        for (dx, dy) in [(-r, -r), (0, -r), (-r, 0), (0, 0)] {
            let (xa, ya) = ((x + dx).max(0) as usize, (y + dy).max(0) as usize);
            let (xb, yb) = ((x + dx + r + 1).min(bw as isize) as usize, (y + dy + r + 1).min(bh as isize) as usize);
            let n = ((xb - xa) * (yb - ya)) as f64;
            let s: [f64; 6] = std::array::from_fn(|c| sat[yb * sw + xb][c] - sat[ya * sw + xb][c] - sat[yb * sw + xa][c] + sat[ya * sw + xa][c]);
            let mean = s[4] / n;
            let var = s[5] / n - mean * mean;
            if var < best.0 {
                best = (var, [s[0] / n, s[1] / n, s[2] / n, s[3] / n]);
            }
        }
        best.1
    });
    let lum: Vec<f64> = par_rows(bw, bh, |i| {
        let q = smooth[i];
        luma([0, 1, 2].map(|i| q[i] + 1.0 - q[3]))
    });
    let at = |x: isize, y: isize| lum[y.clamp(0, bh as isize - 1) as usize * bw + x.clamp(0, bw as isize - 1) as usize];
    let res: Vec<[f64; 4]> = par_rows(bw, bh, |i| {
            let q = smooth[i];
            if q[3] <= 0.0 {
                return q;
            }
            let mut c = [0, 1, 2].map(|k| (q[k] / q[3]).clamp(0.0, 1.0));
            // уровни — по яркости, оттенок остаётся (поканально цвета уходят в розовое и зелёное)
            if a.levels >= 2 {
                let n = (a.levels - 1) as f64;
                let l = luma(c);
                let lq = (l * n).round() / n;
                c = if l > 1e-6 { c.map(|v| (v * lq / l).clamp(0.0, 1.0)) } else { [lq; 3] };
            }
            if a.edges > 0.0 {
                let (x, y) = ((i % bw) as isize, (i / bw) as isize);
                let gx = at(x + 1, y - 1) + 2.0 * at(x + 1, y) + at(x + 1, y + 1) - at(x - 1, y - 1) - 2.0 * at(x - 1, y) - at(x - 1, y + 1);
                let gy = at(x - 1, y + 1) + 2.0 * at(x, y + 1) + at(x + 1, y + 1) - at(x - 1, y - 1) - 2.0 * at(x, y - 1) - at(x + 1, y - 1);
                let mag = gx.hypot(gy) / 4.0;
                let line = ((mag * (1.0 + 4.0 * a.edges) - 0.15) * 3.0).clamp(0.0, 1.0);
                c = c.map(|v| v * (1.0 - 0.85 * line));
            }
            [c[0] * q[3], c[1] * q[3], c[2] * q[3], q[3]]
        });
    write_back(src, x0, y0, bw, &res, sel)
}

#[cfg(test)]
mod stylize_tests {
    use super::*;
    use crate::pixel::{from_rgba8, to_rgba8};

    #[test]
    fn pencil_whitens_flat_areas_and_artistic_posterizes() {
        let all = |_: i32, _: i32| ONE;
        let mut m = ColorMap::new();
        for y in 0..60 {
            for x in 0..60 {
                let c = if x < 30 { [40, 60, 200, 255] } else { [(x * 3) as u8, 180, 90, 255] };
                m.set(x, y, from_rgba8(c));
            }
        }
        let px = |c: &ColorMap, x, y| to_rgba8(c.get(x, y));
        // карандаш: ровное место белое, край тёмный, цвет — серый
        let p = pencil_drawing(&m, 60, 60, Pencil { thickness: 3.0, darkness: 0.5, hatching: 0.0, color: false }, &all);
        assert!(px(&p, 10, 30)[0] > 245);
        assert!(px(&p, 29, 30)[0] < 200, "{:?}", px(&p, 29, 30));
        let e = px(&p, 29, 30);
        assert!(e[0] == e[1] && e[1] == e[2]);
        // художественный: уровней 2 — яркость 0 или 1 (синее уходит в чёрное); край — темнее
        let a = artistic(&m, 60, 60, Artistic { radius: 3, levels: 2, edges: 0.0 }, &all);
        assert_eq!(px(&a, 10, 10)[..3], [0, 0, 0]);
        let ae = artistic(&m, 60, 60, Artistic { radius: 3, levels: 0, edges: 1.0 }, &all);
        assert!(px(&ae, 30, 30)[2] < px(&m, 31, 30)[2].max(px(&m, 29, 30)[2]) / 2 + 20);
        assert_eq!(px(&ae, 10, 10), px(&m, 10, 10));
    }
}

#[cfg(test)]
mod distort_tests {
    use super::*;
    use crate::pixel::{from_rgba8, to_rgba8};

    #[test]
    fn distortions_move_points_and_keep_identity_at_zero() {
        let all = |_: i32, _: i32| ONE;
        let mut m = ColorMap::new();
        for y in 0..100 {
            for x in 0..100 {
                m.set(x, y, from_rgba8([(x * 2) as u8, (y * 2) as u8, 100, 255]));
            }
        }
        let base = Distort { kind: DistortKind::Pinch, center: (50.0, 50.0), radius: 40.0, amount: 0.0, amplitude: 0.0, wavelength: 20.0, angle: 0.0, shape: 0, to_polar: true };
        let px = |c: &ColorMap, x, y| to_rgba8(c.get(x, y));
        let close = |a: [u8; 4], b: [u8; 4], tol: i32| a.iter().zip(b).all(|(p, q)| (*p as i32 - q as i32).abs() <= tol);
        // нулевая сила — ничего не меняется
        for kind in [DistortKind::Pinch, DistortKind::Fisheye, DistortKind::Twirl, DistortKind::Ripple, DistortKind::Wave] {
            let out = distort(&m, 100, 100, &Distort { kind, ..base }, &all);
            assert!(close(px(&out, 37, 61), px(&m, 37, 61), 1), "{kind:?}");
        }
        // щипок к середине: точка в круге берёт цвет дальше от середины; вне круга — без изменений
        let p = distort(&m, 100, 100, &Distort { amount: 1.0, ..base }, &all);
        assert!(px(&p, 60, 50)[0] > px(&m, 60, 50)[0] + 4);
        assert_eq!(px(&p, 95, 5), px(&m, 95, 5));
        // «рыбий глаз» увеличивает середину: цвет ближе к середине
        let f = distort(&m, 100, 100, &Distort { kind: DistortKind::Fisheye, amount: 0.5, ..base }, &all);
        assert!(px(&f, 70, 50)[0] < px(&m, 70, 50)[0] - 4);
        // волна вдоль x: сдвиг по x меняется с y
        let wv = distort(&m, 100, 100, &Distort { kind: DistortKind::Wave, amplitude: 5.0, ..base }, &all);
        assert_ne!(px(&wv, 50, 5)[0], px(&m, 50, 5)[0]);
        assert_eq!(px(&wv, 50, 5)[1], px(&m, 50, 5)[1]);
        // полярные туда и обратно — почти исходное (вдали от середины круга)
        let pol = distort(&m, 100, 100, &Distort { kind: DistortKind::Polar, ..base }, &all);
        let back = distort(&pol, 100, 100, &Distort { kind: DistortKind::Polar, to_polar: false, ..base }, &all);
        assert!(close(px(&back, 50, 30), px(&m, 50, 30), 8), "{:?} {:?}", px(&back, 50, 30), px(&m, 50, 30));
    }
}

#[cfg(test)]
mod blur_tests {
    use super::*;
    use crate::pixel::{from_rgba8, to_rgba8};

    #[test]
    fn blurs_spread_and_keep_flat_areas() {
        let all = |_: i32, _: i32| ONE;
        let mut m = ColorMap::new();
        for y in 0..60 {
            for x in 0..60 {
                let v = if x >= 30 { 220 } else { 30 };
                m.set(x, y, from_rgba8([v, v, v, 255]));
            }
        }
        let g = |c: &ColorMap, x, y| to_rgba8(c.get(x, y))[0] as i32;
        // движение по горизонтали размывает край, по вертикали — нет
        let st = |angle| Streak { strength: 10.0, angle, dir: 0, smooth: false };
        let mh = motion_blur(&m, 60, 60, st(0.0), &all);
        let mv = motion_blur(&m, 60, 60, st(90.0), &all);
        assert!(g(&mh, 30, 30) < 200 && g(&mh, 30, 30) > 60);
        assert_eq!(g(&mv, 30, 30), 220);
        // среднее — один цвет
        let av = average(&m, 60, 60, &all);
        assert_eq!(g(&av, 2, 2), g(&av, 58, 58));
        // линза и квадрат: край размыт, середина половин прежняя
        for out in [lens_blur(&m, 60, 60, 5.0, 0, 0.0, &all), lens_blur(&m, 60, 60, 5.0, 6, 0.5, &all), box_blur(&m, 60, 60, 2, &all)] {
            assert!(g(&out, 29, 30) > 30 && g(&out, 30, 30) < 220);
            assert_eq!((g(&out, 5, 30), g(&out, 55, 30)), (30, 220));
        }
        // сглаживание трогает только край
        let sm = smoothing(&m, 60, 60, &all);
        assert_eq!(g(&sm, 10, 10), 30);
        assert!(g(&sm, 30, 10) < 220);
        let _ = (radial_blur(&m, 60, 60, (30.0, 30.0), Streak { strength: 0.2, angle: 0.0, dir: 0, smooth: true }, &all), spin_blur(&m, 60, 60, (30.0, 30.0), 20.0, 0, &all));
    }
}

#[cfg(test)]
mod levels_median_tests {
    use super::*;
    use crate::pixel::{from_rgba8, to_rgba8};

    #[test]
    fn levels_default_is_identity_and_stretches() {
        let l = Levels::default();
        for v in [0, 37, 128, 255] {
            let p = from_rgba8([v, v, v, 255]);
            assert_eq!(to_rgba8(l.apply(p)), to_rgba8(p));
        }
        let l = Levels { in_black: 50, in_white: 200, ..Default::default() };
        assert_eq!(to_rgba8(l.apply(from_rgba8([50, 125, 200, 255])))[..3], [0, 128, 255]);
        let l = Levels { out_black: 100, out_white: 150, ..Default::default() };
        assert_eq!(to_rgba8(l.apply(from_rgba8([0, 255, 0, 255])))[..2], [100, 150]);
    }

    #[test]
    fn median_removes_a_speck_and_keeps_an_edge() {
        let (w, h) = (20u32, 20u32);
        let mut m = ColorMap::new();
        for y in 0..20 {
            for x in 0..20 {
                let v = if x < 10 { 0 } else { 255 };
                m.set(x, y, from_rgba8([v, v, v, 255]));
            }
        }
        m.set(4, 4, from_rgba8([255, 255, 255, 255]));
        let out = median(&m, w, h, 1, &|_, _| ONE);
        assert_eq!(to_rgba8(out.get(4, 4))[0], 0, "точка убрана");
        assert_eq!((to_rgba8(out.get(9, 10))[0], to_rgba8(out.get(10, 10))[0]), (0, 255), "край на месте");
    }
}

