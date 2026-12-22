//! Бумага слоя (`ptex` в `.sai2`): серая текстура, по которой краска слоя где-то густеет и
//! темнеет, а где-то светлеет. Как в SAI 2: текстура повторяется по холсту с масштабом
//! 10–500 %, светлее середины — краска светлеет, темнее — густеет; сила 0–100 % задаёт, насколько
//! далеко пиксель уходит к этим двум крайним значениям (не больше чем на половину пути).
//!
//! Сами текстуры — файлы BMP из папки `papertex` программы SAI; в проект они не входят. Где
//! искать: `GRAZYSAI_PAPERTEX` (папка), иначе `papertex` рядом с программой.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Бумага слоя: имя текстуры и параметры, как в файле.
#[derive(Clone, Debug)]
pub struct Paper {
    pub name: String,
    /// Сила, 0–100 %.
    pub strength: u16,
    /// Масштаб, 10–500 %.
    pub scale: u16,
    /// Третий параметр файла (0 или 1); на вывод не влияет, хранится для записи.
    pub flag: u16,
    /// Текстура, если файл найден.
    pub texture: Option<Arc<PaperTexture>>,
}

impl Paper {
    pub fn new(name: &str, strength: u16, scale: u16, flag: u16) -> Self {
        Self {
            name: name.to_string(),
            strength: strength.min(100),
            scale: scale.clamp(10, 500),
            flag: u16::from(flag != 0),
            texture: texture(name),
        }
    }
}

/// Серая текстура, 8 бит на точку.
#[derive(Clone)]
pub struct PaperTexture {
    pub width: usize,
    pub height: usize,
    pub gray: Vec<u8>,
}

impl std::fmt::Debug for PaperTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PaperTexture({}×{})", self.width, self.height)
    }
}

fn le16(b: &[u8], o: usize) -> Option<u32> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?) as u32)
}

fn le32(b: &[u8], o: usize) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

impl PaperTexture {
    /// BMP без сжатия: 8 бит (берётся номер цвета), 24 или 32 бита (переводится в серый).
    pub fn from_bmp(b: &[u8]) -> Option<Self> {
        if b.get(0..2)? != b"BM" || le32(b, 30)? != 0 && le32(b, 30)? != 3 {
            return None;
        }
        let off = le32(b, 10)? as usize;
        let width = le32(b, 18)?;
        let h = le32(b, 22)?;
        let bits = le16(b, 28)?;
        let height = h.unsigned_abs() as usize;
        if width <= 0 || height == 0 || width > 8192 || height > 8192 {
            return None;
        }
        let width = width as usize;
        let row = (width * bits as usize).div_ceil(32) * 4;
        let mut gray = vec![0u8; width * height];
        let lum = |r: u8, g: u8, bl: u8| ((r as u32 * 77 + g as u32 * 150 + bl as u32 * 29 + 128) >> 8) as u8;
        for y in 0..height {
            // строки снизу вверх, если высота положительная
            let src = if h > 0 { height - 1 - y } else { y };
            let line = b.get(off + src * row..off + src * row + row)?;
            for x in 0..width {
                gray[y * width + x] = match bits {
                    // как в SAI: номер цвета и есть значение, палитра не смотрится
                    8 => line[x],
                    24 => lum(line[x * 3 + 2], line[x * 3 + 1], line[x * 3]),
                    32 => lum(line[x * 4 + 2], line[x * 4 + 1], line[x * 4]),
                    _ => return None,
                };
            }
        }
        Some(Self { width, height, gray })
    }

    /// BMP 8 бит с серой палитрой — так, как его читает [`Self::from_bmp`] (номер цвета — значение).
    pub fn to_bmp(&self) -> Vec<u8> {
        let row = self.width.div_ceil(4) * 4;
        let off = 14 + 40 + 256 * 4;
        let size = off + row * self.height;
        let mut b = Vec::with_capacity(size);
        b.extend_from_slice(b"BM");
        for v in [size as u32, 0, off as u32, 40, self.width as u32, self.height as u32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&8u16.to_le_bytes());
        for v in [0u32, (row * self.height) as u32, 2835, 2835, 256, 256] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for i in 0..=255u8 {
            b.extend_from_slice(&[i, i, i, 0]);
        }
        // строки снизу вверх
        for y in (0..self.height).rev() {
            b.extend_from_slice(&self.gray[y * self.width..(y + 1) * self.width]);
            b.resize(b.len() + row - self.width, 0);
        }
        b
    }

    /// Двулинейно, веса по 14 бит с отбрасыванием дробной части; координаты в 1/65536 точки.
    /// Координаты неотрицательны (так их дают `sample` и `sample_rot`), поэтому `rem_euclid` — `%`.
    fn bilinear(&self, u: i64, v: i64) -> u32 {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 || self.gray.len() < w * h {
            return 0;
        }
        let (fx, fy) = ((u & 0xffff) as u32 >> 2, (v & 0xffff) as u32 >> 2);
        let (x, y) = ((u >> 16) as u64, (v >> 16) as u64);
        let x0 = (x % w as u64) as usize;
        let y0 = (y % h as u64) as usize;
        let x1 = if x0 + 1 == w { 0 } else { x0 + 1 };
        let y1 = if y0 + 1 == h { 0 } else { y0 + 1 };
        let g = &self.gray;
        let (r0, r1) = (&g[y0 * w..y0 * w + w], &g[y1 * w..y1 * w + w]);
        let top = (r0[x0] as u32 * (0x4000 - fx) + r0[x1] as u32 * fx) >> 14;
        let bot = (r1[x0] as u32 * (0x4000 - fx) + r1[x1] as u32 * fx) >> 14;
        (top * (0x4000 - fy) + bot * fy) >> 14
    }
}

/// Значения текстуры (0–255) для области холста `x0..x0+w`, `y0..y0+h` при масштабе `scale` %.
/// Текстура привязана к началу холста; шаг считается от начала каждого блока 32 точки, как в SAI.
/// Арифметика целая и повторяет прежний построчный `area`/`bilinear` бит в бит (деления на
/// точку убраны: строка текстуры и её веса считаются раз на строку вывода, индексы текселей
/// заворачиваются приращением).
pub fn sample(tex: &PaperTexture, scale: u16, x0: i32, y0: i32, w: usize, h: usize) -> Vec<u8> {
    let s = scale.clamp(10, 500) as f64 / 100.0;
    let axis = |size: usize| {
        let scaled = ((size as f64 * s) as i64).max(1);
        let ratio = size as f64 / scaled as f64;
        (scaled, ratio, ratio.max(1.0))
    };
    let (sw, rx, bx) = axis(tex.width);
    let (sh, ry, by) = axis(tex.height);
    let up = (tex.width as i64) < sw;
    let up_y = (tex.height as i64) < sh;
    // начало блока в 1/256 точки текстуры и шаг на точку
    let start = |p: i32, ratio: f64, boxw: f64, size: usize| {
        let block = p.div_euclid(32) * 32;
        let u = (((block as f64 + 0.5) * ratio - boxw * 0.5) * 256.0) as i64;
        (block, u.rem_euclid(size as i64 * 256))
    };
    let mut out = vec![0u8; w * h];
    let (tw, th) = (tex.width, tex.height);
    let gray = &tex.gray;
    if tw == 0 || th == 0 || gray.len() < tw * th {
        return out;
    }
    let step_u = (rx * 256.0) as i64;
    let step_up = (rx * 65536.0) as i64;
    let step_v = (ry * 256.0) as i64;
    let step_vup = (ry * 65536.0) as i64;
    if up || up_y {
        // при увеличении: двулинейно, шаг в 1/65536; строка `v` постоянна на всю строку вывода
        for row in 0..h {
            let y = y0 + row as i32;
            let (by0, v0) = start(y, ry, by, tex.height);
            let sv = v0 * 256 + (y - by0) as i64 * step_vup;
            let fy = ((sv & 0xffff) as u32) >> 2;
            let y_i = ((sv >> 16) as u64 % th as u64) as usize;
            let y1 = if y_i + 1 == th { 0 } else { y_i + 1 };
            let (r0, r1) = (y_i * tw, y1 * tw);
            let mut col = 0usize;
            while col < w {
                let x = x0 + col as i32;
                let (bx0, u0) = start(x, rx, bx, tex.width);
                let n = ((bx0 + 32 - x) as usize).min(w - col);
                let mut su = u0 * 256 + (x - bx0) as i64 * step_up;
                let mut xcur = su >> 16;
                let mut xi = (xcur as u64 % tw as u64) as usize;
                for k in 0..n {
                    let fx = ((su & 0xffff) as u32) >> 2;
                    let x1 = if xi + 1 == tw { 0 } else { xi + 1 };
                    let top = (gray[r0 + xi] as u32 * (0x4000 - fx) + gray[r0 + x1] as u32 * fx) >> 14;
                    let bot = (gray[r1 + xi] as u32 * (0x4000 - fx) + gray[r1 + x1] as u32 * fx) >> 14;
                    out[row * w + col + k] = ((top * (0x4000 - fy) + bot * fy) >> 14) as u8;
                    su += step_up;
                    let nx = su >> 16;
                    if nx != xcur {
                        xi += (nx - xcur) as usize;
                        xcur = nx;
                        if xi >= tw {
                            xi %= tw;
                        }
                    }
                }
                col += n;
            }
        }
        return out;
    }
    // уменьшение/100 %: среднее по площади прямоугольника; веса строк — раз на строку вывода
    let bw = (bx * 256.0) as i64;
    let bh = (by * 256.0) as i64;
    let one_to_one = bw == 256 && bh == 256;
    let mut rows: Vec<(usize, u64)> = Vec::new();
    for row in 0..h {
        let y = y0 + row as i32;
        let (by0, v0) = start(y, ry, by, tex.height);
        let v = v0 + (y - by0) as i64 * step_v;
        let v1 = v + bh;
        rows.clear();
        let mut j = v >> 8;
        let j_end = (v1 + 255) >> 8;
        let mut yj = (j as u64 % th as u64) as usize;
        let mut sum_wy = 0u64;
        while j < j_end {
            let wy = (v1.min((j + 1) << 8) - v.max(j << 8)).max(0) as u64;
            if wy != 0 {
                rows.push((yj * tw, wy));
                sum_wy += wy;
            }
            j += 1;
            yj += 1;
            if yj == th {
                yj = 0;
            }
        }
        // 100 % и ровное попадание в тексель: один столбец и одна строка с весом 256 —
        // среднее равно самому значению текселя.
        let single = one_to_one && rows.len() == 1 && rows[0].1 == 256;
        let mut col = 0usize;
        while col < w {
            let x = x0 + col as i32;
            let (bx0, u0) = start(x, rx, bx, tex.width);
            let n = ((bx0 + 32 - x) as usize).min(w - col);
            let mut u = u0 + (x - bx0) as i64 * step_u;
            let mut i = u >> 8;
            let mut xi = (i as u64 % tw as u64) as usize;
            for k in 0..n {
                if single && (u & 255) == 0 {
                    out[row * w + col + k] = gray[rows[0].0 + xi];
                } else {
                    let u1 = u + bw;
                    let mut i2 = i;
                    let i_end = (u1 + 255) >> 8;
                    let mut xi2 = xi;
                    let (mut sum, mut total) = (0u64, 0u64);
                    while i2 < i_end {
                        let wx = (u1.min((i2 + 1) << 8) - u.max(i2 << 8)).max(0) as u64;
                        if wx != 0 {
                            for &(roff, wy) in rows.iter() {
                                sum += gray[roff + xi2] as u64 * wx * wy;
                            }
                            total += wx * sum_wy;
                        }
                        i2 += 1;
                        xi2 += 1;
                        if xi2 == tw {
                            xi2 = 0;
                        }
                    }
                    out[row * w + col + k] = sum.checked_div(total).unwrap_or(0) as u8;
                }
                if k + 1 < n {
                    u += step_u;
                    let ni = u >> 8;
                    if ni != i {
                        xi += (ni - i) as usize;
                        i = ni;
                        if xi >= tw {
                            xi %= tw;
                        }
                    }
                }
            }
            col += n;
        }
    }
    out
}

/// Значения текстуры с поворотом на `angle` градусов вокруг начала холста (SAI: «Поворот»).
/// Координаты точки поворачиваются обратно, поэтому рисунок текстуры вращается вместе с холстом.
pub fn sample_rot(tex: &PaperTexture, scale: u16, angle: f32, x0: i32, y0: i32, w: usize, h: usize) -> Vec<u8> {
    let s = scale.clamp(10, 500) as f64 / 100.0;
    let (sin, cos) = (angle as f64).to_radians().sin_cos();
    let mut out = vec![0u8; w * h];
    for row in 0..h {
        let y = (y0 + row as i32) as f64;
        for col in 0..w {
            let x = (x0 + col as i32) as f64;
            // SAI 2: положительный угол поворачивает текстуру против часовой стрелки.
            let rx = x * cos - y * sin;
            let ry = x * sin + y * cos;
            let u = ((rx * s).rem_euclid(tex.width as f64) * 65536.0) as i64;
            let v = ((ry * s).rem_euclid(tex.height as f64) * 65536.0) as i64;
            out[row * w + col] = tex.bilinear(u, v) as u8;
        }
    }
    out
}

/// Накладывает бумагу на пиксель: предумноженный RGBA в долях 1/16384 (`0x4000` — единица).
/// `g` — значение текстуры, `strength` — сила 0–100.
pub fn apply_q14(p: [i32; 4], g: u8, strength: u16) -> [i32; 4] {
    apply_q14_fx(p, g, strength, 0)
}

/// «Цвет эффектов слоя» холста (Layer Effect Color в SAI) по метке из файла: 0 — обычный,
/// 1 — яркий, 2 — глубокий, 3 — умножение, 4 — как в версии 1.
pub fn fx_of(tag: &[u8; 4]) -> u8 {
    match tag {
        b"vivd" => 1,
        b"deep" => 2,
        b"mult" => 3,
        b"ver1" => 4,
        _ => 0,
    }
}

/// Метка в файле по номеру цвета эффектов.
pub fn fx_tag(fx: u8) -> [u8; 4] {
    *[b"norm", b"vivd", b"deep", b"mult", b"ver1"][fx.min(4) as usize]
}

/// Бумага с учётом цвета эффектов (по коду SAI, пять своих функций).
pub fn apply_q14_fx(p: [i32; 4], g: u8, strength: u16, fx: u8) -> [i32; 4] {
    if p.iter().all(|&c| c <= 0) {
        return p;
    }
    let one = 0x4000i32;
    let s = (strength.min(100) as i32) * one / 100;
    let t = (g as i32 * 257) >> 1;
    let k = (((t - one) * s) >> 16) * 2;
    let w = k.abs();
    match fx {
        // глубокий: в тёмную сторону — на (2a − c)·k, в светлую — на a·k; не больше a
        2 => {
            let a = p[3];
            let mut out = p;
            for c in 0..3 {
                let d = if k < 0 { 2 * a - p[c] } else { a };
                out[c] = (p[c] + (((d * k) >> 16) << 1)).clamp(0, a);
            }
            out
        }
        // умножение: тёмная цель — цвет на белом, умноженный сам на себя; к ней вдвое сильнее
        3 => {
            let (target, w) = if k < 0 { (mult_q14(p), (2 * w).min(0x7fff)) } else { (light_q14(p), w) };
            toward_q14(p, target, w)
        }
        // как в версии 1: своя тёмная цель, шаг с отбрасыванием младших разрядов
        4 => {
            let w = ((t - one).abs() * 2 * s) >> 16;
            let target = if t < one { ver1_q14(p) } else { light_q14(p) };
            let mut out = p;
            for c in 0..4 {
                let d = target[c].min(one) - p[c];
                out[c] = (p[c] + (((d * w) >> 16) << 2)).max(0);
            }
            out
        }
        _ => {
            let target = if k < 0 { dense_q14_fx(p, fx == 0) } else { light_q14(p) };
            toward_q14(p, target, w)
        }
    }
}

/// «Густая» цель (её же использует кайма): цвет сводится к серому на 1/8 разброса каналов
/// (`gray`; у «яркого» цвета эффектов этого шага нет), затем удваивается с поправкой у ярких
/// каналов; непрозрачность растёт примерно в полтора раза, избыток сверх единицы вычитается из всех
/// каналов. Без ограничения 0..единица.
pub(crate) fn dense_q14_fx(p: [i32; 4], gray: bool) -> [i32; 4] {
    let one = 0x4000;
    let [c0, c1, c2, a] = p;
    let mn = c0.min(c1).min(c2);
    let mx = c0.max(c1).max(c2);
    let d = if gray { (mx - mn) >> 3 } else { 0 };
    let cp = [c0, c1, c2].map(|c| (c - d).max(0));
    let col = cp.map(|c| 2 * c - (a >> 1).min((2 * (mx - c)).min(0x7fff)));
    let alpha = a + ((a.min(mx) + a) >> 1);
    let e = (alpha - one).max(0);
    [col[0] - e, col[1] - e, col[2] - e, alpha - e]
}

/// Цель «умножения»: цвет на белом, умноженный сам на себя, обратно в предумноженный вид:
/// `(c + 1 − a)² − (1 − a)²`; непрозрачность — `1 − (1 − a)²`.
pub(crate) fn mult_q14(p: [i32; 4]) -> [i32; 4] {
    let t = 0x4000 - p[3];
    let sq = |v: i32| ((2 * v) * (2 * v)) >> 16;
    p.map(|c| (sq(c + t) - sq(t)).max(0))
}

/// Цель «как в версии 1»: цвет `max(3c − 2a, 0)` минус четверть суммы недостач `max(2a − 3c, 0)`
/// по трём каналам; непрозрачность — `2a`.
pub(crate) fn ver1_q14(p: [i32; 4]) -> [i32; 4] {
    let a = p[3];
    let short: i32 = (0..3).map(|c| (2 * a - 3 * p[c]).max(0)).sum();
    let col = |c: i32| ((3 * c - 2 * a).max(0) - (short >> 2)).max(0);
    [col(p[0]), col(p[1]), col(p[2]), 2 * a]
}

/// «Светлая» цель: каждый канал сдвигается к непрозрачности (к белому), непрозрачность прежняя.
fn light_q14(p: [i32; 4]) -> [i32; 4] {
    let [c0, c1, c2, a] = p;
    let l = |c: i32| ((((3 * c + a) & 0xffff) >> 2) + c).min(a);
    [l(c0), l(c1), l(c2), a]
}

/// Пиксель на долю `w` (единица — 16384) к цели `target`, с ограничением цели 0..единица.
pub(crate) fn toward_q14(p: [i32; 4], target: [i32; 4], w: i32) -> [i32; 4] {
    let mut out = p;
    for i in 0..4 {
        let diff = target[i].clamp(0, 0x4000) - p[i];
        out[i] = p[i] + ((diff * w) >> 14);
    }
    out
}

/// Бумага на плитку предумноженных пикселей в долях единицы. `vals` — значения текстуры.
pub fn apply(buf: &mut [[f32; 4]], vals: &[u8], strength: u16, fx: u8) {
    for (px, &g) in buf.iter_mut().zip(vals) {
        if px[3] <= 0.0 {
            continue;
        }
        let q = px.map(|v| (v * 16384.0).round() as i32);
        let r = apply_q14_fx(q, g, strength, fx);
        *px = r.map(|v| v as f32 / 16384.0);
    }
}

static FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);
static USER: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Своя папка программы (рядом с настройками): там лежат текстуры, взятые из кистей CSP.
pub fn set_user_dir(dir: Option<PathBuf>) {
    *USER.lock().unwrap() = dir;
}

/// Папка вида `kind` в своей папке программы, если она задана.
pub fn user_dir(kind: &str) -> Option<PathBuf> {
    USER.lock().unwrap().as_ref().map(|d| d.join(kind))
}

/// Папка с текстурами, выбранная в программе (ищется первой).
pub fn set_folder(dir: Option<PathBuf>) {
    *FOLDER.lock().unwrap() = dir;
}

/// Папки, где искать текстуры вида `kind` (`papertex`, `brushtex`, `blotmap`). Выбранная в
/// программе папка может быть самой `papertex` или папкой SAI — соседние папки ищутся рядом.
fn dirs(kind: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(d) = FOLDER.lock().unwrap().clone() {
        if kind == "papertex" {
            out.push(d.clone());
        }
        out.push(d.join(kind));
        if let Some(parent) = d.parent() {
            out.push(parent.join(kind));
        }
        // SAI 2 2020+: формы и щетина — в `settings/brushfom/…`
        if matches!(kind, "blotmap" | "bristle") {
            out.push(d.join("brushfom").join(kind));
            if let Some(parent) = d.parent() {
                out.push(parent.join("brushfom").join(kind));
            }
        }
    }
    // прежнее имя переменной (до 0.8.42) тоже понимается
    if let Some(d) = std::env::var_os("GRAZYSAI_PAPERTEX").or_else(|| std::env::var_os(concat!("SO", "SAI_PAPERTEX"))) {
        let d = PathBuf::from(d);
        if kind == "papertex" {
            out.push(d.clone());
        }
        if let Some(parent) = d.parent() {
            out.push(parent.join(kind));
        }
    }
    if let Some(exe) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        out.push(exe.join(kind));
    }
    // Текстуры берутся только из корневой папки программы (рядом с .exe); AppData не примешиваем.
    // Исключение — отпечатки кисти (`tips`) и узоры «渗化» (`blotmap`): их пользователь добавляет
    // сам, поэтому они сохраняются в его папке настроек и оттуда же читаются.
    if kind == "tips" || kind == "blotmap" {
        if let Some(d) = user_dir(kind) {
            out.push(d);
        }
    }
    out
}

/// Имена узоров «渗化» (`blotmap/*.bmp`): из корневой папки программы и своей папки настроек,
/// без повторов, по алфавиту. Старый общий узор «渗化和杂色» не показывается («杂色» отключён).
pub fn blot_names() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in dirs("blotmap") {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bmp")) {
                if let Some(n) = p.file_stem().and_then(|n| n.to_str()) {
                    if n != "渗化和杂色" && !out.iter().any(|o| o == n) {
                        out.push(n.to_string());
                    }
                }
            }
        }
    }
    out.sort_by_key(|n| n.to_lowercase());
    out
}

/// Имена текстур бумаги (файлы `.bmp`) в первой найденной папке, по алфавиту.
pub fn names() -> Vec<String> {
    names_of("papertex")
}

/// Имена текстур вида `kind`: из первой найденной папки (корень программы рядом с .exe).
pub fn names_of(kind: &str) -> Vec<String> {
    let list = |d: &Path| -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(d) else { return Vec::new() };
        rd.flatten()
            .filter_map(|e| {
                let p = e.path();
                let bmp = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bmp"));
                bmp.then(|| p.file_stem()?.to_str().map(str::to_string)).flatten()
            })
            .collect()
    };
    let mut out = dirs(kind).iter().map(|d| list(d)).find(|v| !v.is_empty()).unwrap_or_default();
    out.sort_by_key(|n| n.to_lowercase());
    out
}

/// Текстура бумаги по имени (имя файла без `.bmp`).
pub fn texture(name: &str) -> Option<Arc<PaperTexture>> {
    texture_of("papertex", name)
}

/// Текстура вида `kind` по имени; прочитанные держатся в памяти, ненайденные ищутся снова в
/// следующий раз (папку могли указать позже).
pub fn texture_of(kind: &str, name: &str) -> Option<Arc<PaperTexture>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<PaperTexture>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = format!("{kind}/{name}");
    if let Some(t) = cache.lock().unwrap().get(&key) {
        return Some(t.clone());
    }
    let found = dirs(kind).into_iter().find_map(|d| {
        let bytes = std::fs::read(d.join(format!("{name}.bmp"))).ok()?;
        PaperTexture::from_bmp(&bytes).map(Arc::new)
    });
    if let Some(t) = &found {
        cache.lock().unwrap().insert(key, t.clone());
    }
    found
}

/// «杂色»: поле белого шума 256×256 для универсального параметра кисти. Детерминированное
/// (одно и то же на всех машинах и запусках), значения 0–255 равномерно; сэмплируется тем же
/// [`sample`], что и текстуры, поэтому «比例» задаёт зерно шума так же, как масштаб `blotmap`.
pub fn noise_texture() -> Arc<PaperTexture> {
    static NOISE: OnceLock<Arc<PaperTexture>> = OnceLock::new();
    NOISE
        .get_or_init(|| {
            const N: usize = 256;
            let mut gray = vec![0u8; N * N];
            // xorshift64* с фиксированным зерном: белый шум без корреляций
            let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
            for v in gray.iter_mut() {
                s ^= s >> 12;
                s ^= s << 25;
                s ^= s >> 27;
                *v = (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8;
            }
            Arc::new(PaperTexture { width: N, height: N, gray })
        })
        .clone()
}

type TipStamps = HashMap<String, Arc<crate::stroke::Stamp>>;
type TipSets = HashMap<String, Vec<Arc<crate::stroke::Stamp>>>;
static TIP_CACHE: OnceLock<Mutex<TipStamps>> = OnceLock::new();
static TIP_SETS: OnceLock<Mutex<TipSets>> = OnceLock::new();

/// Отпечаток-картинка по имени: `tips/<имя>.png` в своей папке программы (или рядом с SAI).
pub fn stamp_of(name: &str) -> Option<Arc<crate::stroke::Stamp>> {
    let cache = TIP_CACHE.get_or_init(Default::default);
    if let Some(s) = cache.lock().unwrap().get(name) {
        return Some(s.clone());
    }
    let found = dirs("tips").into_iter().find_map(|d| {
        let (w, h, rgba) = crate::io::decode_png(&std::fs::read(d.join(format!("{name}.png"))).ok()?).ok()?;
        // цветной (ARGB) — только с меткой рядом: `<имя набора>.argb`
        let set = name.rsplit_once('.').filter(|(_, k)| k.parse::<u32>().is_ok()).map_or(name, |(b, _)| b);
        Some(Arc::new(if d.join(format!("{set}.argb")).exists() {
            crate::stroke::Stamp::from_rgba_color(w as usize, h as usize, &rgba)
        } else {
            crate::stroke::Stamp::from_rgba(w as usize, h as usize, &rgba)
        }))
    });
    if let Some(s) = &found {
        cache.lock().unwrap().insert(name.to_string(), s.clone());
    }
    found
}

/// Все картинки отпечатка: `<имя>.png`, затем `<имя>.2.png`, `<имя>.3.png`… (набор, меняется по
/// ходу мазка).
pub fn stamps_of(name: &str) -> Vec<Arc<crate::stroke::Stamp>> {
    let cache = TIP_SETS.get_or_init(Default::default);
    if let Some(v) = cache.lock().unwrap().get(name) {
        return v.clone();
    }
    let mut out: Vec<Arc<crate::stroke::Stamp>> = stamp_of(name).into_iter().collect();
    if !out.is_empty() {
        for i in 2.. {
            match stamp_of(&format!("{name}.{i}")) {
                Some(s) => out.push(s),
                None => break,
            }
        }
        cache.lock().unwrap().insert(name.to_string(), out.clone());
    }
    out
}

/// Слепок папок `tips`: имена, размеры и время картинок. Пока не изменился, прочитанные
/// отпечатки можно держать в памяти.
pub fn tips_stamp() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for d in dirs("tips") {
        d.hash(&mut h);
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut list: Vec<(String, u64, Option<std::time::SystemTime>)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) {
                    return None;
                }
                let m = e.metadata().ok()?;
                Some((p.file_name()?.to_str()?.to_string(), m.len(), m.modified().ok()))
            })
            .collect();
        list.sort();
        list.hash(&mut h);
    }
    h.finish()
}

/// Забыть прочитанные отпечатки: файлы в `tips` заменили или убрали.
pub fn forget_tips() {
    if let Some(c) = TIP_CACHE.get() {
        c.lock().unwrap().clear();
    }
    if let Some(c) = TIP_SETS.get() {
        c.lock().unwrap().clear();
    }
}

/// Имена отпечатков-картинок (`tips/*.png`), по алфавиту.
pub fn tip_names() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in dirs("tips") {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) {
                if let Some(n) = p.file_stem().and_then(|n| n.to_str()) {
                    // «имя.2», «имя.3» — следующие картинки набора, не отдельные отпечатки
                    let cell = n.rsplit_once('.').is_some_and(|(_, k)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()));
                    if !cell && !out.iter().any(|o| o == n) {
                        out.push(n.to_string());
                    }
                }
            }
        }
    }
    out.sort_by_key(|n| n.to_lowercase());
    out
}

/// Сохранить набор картинок отпечатка (первая — `<имя>.png`, следующие — `<имя>.2.png`…).
pub fn save_tips(name: &str, cells: &[crate::stroke::Stamp]) -> Result<String, Box<dyn std::error::Error>> {
    let first = cells.first().ok_or("нет картинок")?;
    let n = save_tip(name, first)?;
    let dir = user_dir("tips").ok_or("нет папки настроек")?;
    for (i, s) in cells.iter().enumerate().skip(1) {
        let rgba: Vec<u8> = s.alpha.iter().flat_map(|&a| [0, 0, 0, a]).collect();
        crate::io::save_image(&dir.join(format!("{n}.{}.png", i + 1)), s.width as u32, s.height as u32, &rgba)?;
    }
    // лишние картинки прежнего набора с тем же именем
    for i in cells.len() + 1.. {
        if std::fs::remove_file(dir.join(format!("{n}.{i}.png"))).is_err() {
            break;
        }
    }
    Ok(n)
}

/// Сохранить отпечаток в свою папку программы (`tips/<имя>.png`: чёрное с прозрачностью) под
/// свободным именем; возвращает имя.
pub fn save_tip(name: &str, s: &crate::stroke::Stamp) -> Result<String, Box<dyn std::error::Error>> {
    let dir = user_dir("tips").ok_or("нет папки настроек")?;
    std::fs::create_dir_all(&dir)?;
    let clean: String = name.chars().map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' }).collect();
    let clean = if clean.trim().is_empty() { "tip".to_string() } else { clean.trim().to_string() };
    let rgba: Vec<u8> = s.alpha.iter().flat_map(|&a| [0, 0, 0, a]).collect();
    let mut n = clean.clone();
    let mut i = 2;
    while dir.join(format!("{n}.png")).exists() {
        // тот же отпечаток уже есть (повторный импорт) — он и берётся
        let same = std::fs::read(dir.join(format!("{n}.png"))).ok().and_then(|d| crate::io::decode_png(&d).ok()).is_some_and(|(w, h, px)| (w as usize, h as usize) == (s.width, s.height) && px == rgba);
        if same {
            return Ok(n);
        }
        n = format!("{clean} {i}");
        i += 1;
    }
    crate::io::save_image(&dir.join(format!("{n}.png")), s.width as u32, s.height as u32, &rgba)?;
    Ok(n)
}

/// Серое поле узора «渗化» 256×256 из картинки RGBA: яркость; прозрачное — как белое
/// (не режет покрытие). Картинка другого размера приводится к 256×256 билинейно, как образцы
/// `blotmap` SAI 2, чтобы «比例» 100 % значила одну и ту же крупность для всех узоров.
pub fn blot_texture_from_rgba(w: usize, h: usize, rgba: &[u8]) -> Option<PaperTexture> {
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }
    const N: usize = 256;
    let mut src = vec![0u8; w * h];
    for i in 0..w * h {
        let p = &rgba[i * 4..i * 4 + 4];
        let lum = (p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29 + 128) >> 8;
        let a = p[3] as u32;
        src[i] = ((lum * a + 255 * (255 - a) + 127) / 255) as u8;
    }
    if w == N && h == N {
        return Some(PaperTexture { width: N, height: N, gray: src });
    }
    let mut gray = vec![0u8; N * N];
    for y in 0..N {
        let fy = ((y as f32 + 0.5) * h as f32 / N as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let wy = fy - y0 as f32;
        for x in 0..N {
            let fx = ((x as f32 + 0.5) * w as f32 / N as f32 - 0.5).clamp(0.0, (w - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let wx = fx - x0 as f32;
            let top = src[y0 * w + x0] as f32 * (1.0 - wx) + src[y0 * w + x1] as f32 * wx;
            let bot = src[y1 * w + x0] as f32 * (1.0 - wx) + src[y1 * w + x1] as f32 * wx;
            gray[y * N + x] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
        }
    }
    Some(PaperTexture { width: N, height: N, gray })
}

/// Сохранить узор «渗化» в свою папку программы (`blotmap/<имя>.bmp`, 8 бит) под свободным
/// именем; тот же узор повторно не плодится, занятое имя (в т.ч. встроенное) не перекрывается.
/// Возвращает имя без `.bmp`.
pub fn save_blot(name: &str, tex: &PaperTexture) -> Result<String, Box<dyn std::error::Error>> {
    let dir = user_dir("blotmap").ok_or("нет папки настроек")?;
    std::fs::create_dir_all(&dir)?;
    let clean: String = name.chars().map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' }).collect();
    let clean = if clean.trim().is_empty() { "blot".to_string() } else { clean.trim().to_string() };
    let mut n = clean.clone();
    let mut i = 2;
    while dirs("blotmap").iter().any(|d| d.join(format!("{n}.bmp")).exists()) {
        // тот же узор уже есть (повторный импорт) — он и берётся
        let same = std::fs::read(dir.join(format!("{n}.bmp")))
            .ok()
            .and_then(|d| PaperTexture::from_bmp(&d))
            .is_some_and(|t| t.width == tex.width && t.height == tex.height && t.gray == tex.gray);
        if same {
            return Ok(n);
        }
        n = format!("{clean} {i}");
        i += 1;
    }
    crate::io::write_atomic(&dir.join(format!("{n}.bmp")), &tex.to_bmp())?;
    Ok(n)
}

/// Картинка (PNG, JPEG, BMP…) как новый узор «渗化»: серое 256×256 и запись в `blotmap`.
pub fn save_blot_rgba(name: &str, w: usize, h: usize, rgba: &[u8]) -> Result<String, Box<dyn std::error::Error>> {
    let tex = blot_texture_from_rgba(w, h, rgba).ok_or("пустая картинка")?;
    save_blot(name, &tex)
}

/// Волоски щетины из папки `bristle` (BMP 63×63, 24 или 32 бита, как проверяет SAI 2017):
/// каждый чёрный пиксель — волосок, не больше 63. Координаты — (x − 31, y − 31) / 31, y вниз.
pub fn bristle_of(name: &str) -> Option<Arc<Vec<(f32, f32)>>> {
    type Hairs = Arc<Vec<(f32, f32)>>;
    static CACHE: OnceLock<Mutex<HashMap<String, Hairs>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(h) = cache.lock().unwrap().get(name) {
        return Some(h.clone());
    }
    let found = dirs("bristle").into_iter().find_map(|d| hairs_from_bmp(&std::fs::read(d.join(format!("{name}.bmp"))).ok()?)).map(Arc::new);
    if let Some(h) = &found {
        cache.lock().unwrap().insert(name.to_string(), h.clone());
    }
    found
}

/// Чёрные пиксели BMP 24/32 бита (63×63) как волоски.
pub fn hairs_from_bmp(d: &[u8]) -> Option<Vec<(f32, f32)>> {
    let u16_at = |o: usize| d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let i32_at = |o: usize| d.get(o..o + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if d.get(..2) != Some(b"BM") {
        return None;
    }
    let off = i32_at(10)? as usize;
    let (w, h) = (i32_at(18)?, i32_at(22)?);
    let bpp = u16_at(28)? as usize;
    if w != 63 || h.abs() != 63 || !matches!(bpp, 24 | 32) {
        return None;
    }
    let px = bpp / 8;
    let row = (63 * px).div_ceil(4) * 4;
    let mut out = Vec::new();
    for y in 0..63usize {
        // строки BMP снизу вверх (высота > 0) или сверху вниз
        let src = if h > 0 { 62 - y } else { y };
        for x in 0..63usize {
            let o = off + src * row + x * px;
            let c = d.get(o..o + 3)?;
            if c.iter().all(|&v| v < 128) && out.len() < 63 {
                out.push(((x as f32 - 31.0) / 31.0, (y as f32 - 31.0) / 31.0));
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn gray_bmp_round_trip() {
        let t = super::PaperTexture { width: 3, height: 2, gray: vec![0, 10, 20, 200, 254, 255] };
        let back = super::PaperTexture::from_bmp(&t.to_bmp()).unwrap();
        assert_eq!((back.width, back.height, back.gray), (3, 2, t.gray));
    }

    use super::*;

    /// Папка настроек (`set_user_dir`) — одна на процесс: тесты, меняющие её, идут по очереди.
    static USER_LOCK: Mutex<()> = Mutex::new(());

    fn bmp8(w: usize, h: usize, px: &[u8]) -> Vec<u8> {
        let row = w.div_ceil(4) * 4;
        let off = 14 + 40 + 1024;
        let mut b = vec![0u8; off + row * h];
        b[0..2].copy_from_slice(b"BM");
        b[10..14].copy_from_slice(&(off as u32).to_le_bytes());
        b[14..18].copy_from_slice(&40u32.to_le_bytes());
        b[18..22].copy_from_slice(&(w as i32).to_le_bytes());
        b[22..26].copy_from_slice(&(h as i32).to_le_bytes());
        b[28..30].copy_from_slice(&8u16.to_le_bytes());
        // палитра не серая — значение всё равно номер цвета
        for i in 0..256 {
            b[54 + i * 4] = 255 - i as u8;
        }
        for y in 0..h {
            for x in 0..w {
                b[off + (h - 1 - y) * row + x] = px[y * w + x];
            }
        }
        b
    }

    #[test]
    fn bmp_takes_color_index_and_flips_rows() {
        let t = PaperTexture::from_bmp(&bmp8(3, 2, &[1, 2, 3, 4, 5, 6])).unwrap();
        assert_eq!((t.width, t.height, t.gray), (3, 2, vec![1, 2, 3, 4, 5, 6]));
    }

    #[test]
    fn full_scale_repeats_texture_exactly() {
        let t = PaperTexture { width: 4, height: 2, gray: (0..8).collect() };
        let v = sample(&t, 100, -2, 0, 8, 3);
        assert_eq!(&v[0..8], &[2, 3, 0, 1, 2, 3, 0, 1]);
        assert_eq!(&v[8..16], &[6, 7, 4, 5, 6, 7, 4, 5]);
        assert_eq!(&v[16..24], &v[0..8]);
        // вдвое крупнее: соседние точки — между значениями текстуры
        let t = PaperTexture { width: 2, height: 1, gray: vec![0, 200] };
        let v = sample(&t, 200, 0, 0, 4, 1);
        assert!(v.iter().any(|&g| g > 0 && g < 200), "{v:?}");
    }

    #[test]
    fn rotated_texture_turns_the_axis() {
        // полосы вдоль X: при повороте на 90° они идут вдоль Y — в строке значения равны
        let t = PaperTexture { width: 4, height: 4, gray: (0..16).map(|i| (i % 4) as u8 * 40).collect() };
        let flat = sample(&t, 100, 0, 0, 4, 4);
        assert!(flat.chunks(4).all(|r| r.windows(2).any(|w| w[0] != w[1])));
        let turned = sample_rot(&t, 100, 90.0, 0, 0, 4, 4);
        for row in turned.chunks(4) {
            assert!(row.iter().all(|&v| (v as i32 - row[0] as i32).abs() <= 1), "{row:?}");
        }
    }

    #[test]
    fn sample_matches_reference_for_all_scales() {
        // Эталон — прежняя построчная `area`/`bilinear` (целая арифметика 1/256 и 1/65536).
        fn at(tex: &PaperTexture, x: i64, y: i64) -> u32 {
            let x = x.rem_euclid(tex.width as i64) as usize;
            let y = y.rem_euclid(tex.height as i64) as usize;
            tex.gray[y * tex.width + x] as u32
        }
        fn area(tex: &PaperTexture, u0: i64, v0: i64, u1: i64, v1: i64) -> u32 {
            let (mut sum, mut total) = (0u64, 0u64);
            for j in v0.div_euclid(256)..(v1 + 255).div_euclid(256) {
                let wy = (v1.min((j + 1) * 256) - v0.max(j * 256)).max(0) as u64;
                for i in u0.div_euclid(256)..(u1 + 255).div_euclid(256) {
                    let wx = (u1.min((i + 1) * 256) - u0.max(i * 256)).max(0) as u64;
                    sum += at(tex, i, j) as u64 * wx * wy;
                    total += wx * wy;
                }
            }
            sum.checked_div(total).unwrap_or(0) as u32
        }
        fn bilinear(tex: &PaperTexture, u: i64, v: i64) -> u32 {
            let (x, y) = (u >> 16, v >> 16);
            let (fx, fy) = ((u & 0xffff) as u32 >> 2, (v & 0xffff) as u32 >> 2);
            let row = |y| (at(tex, x, y) * (0x4000 - fx) + at(tex, x + 1, y) * fx) >> 14;
            (row(y) * (0x4000 - fy) + row(y + 1) * fy) >> 14
        }
        fn reference(tex: &PaperTexture, scale: u16, x0: i32, y0: i32, w: usize, h: usize) -> Vec<u8> {
            let s = scale.clamp(10, 500) as f64 / 100.0;
            let axis = |size: usize| {
                let scaled = ((size as f64 * s) as i64).max(1);
                let ratio = size as f64 / scaled as f64;
                (scaled, ratio, ratio.max(1.0))
            };
            let (sw, rx, bx) = axis(tex.width);
            let (sh, ry, by) = axis(tex.height);
            let up = (tex.width as i64) < sw;
            let up_y = (tex.height as i64) < sh;
            let start = |p: i32, ratio: f64, boxw: f64, size: usize| {
                let block = p.div_euclid(32) * 32;
                let u = (((block as f64 + 0.5) * ratio - boxw * 0.5) * 256.0) as i64;
                (block, u.rem_euclid(size as i64 * 256))
            };
            let mut out = vec![0u8; w * h];
            for row in 0..h {
                let y = y0 + row as i32;
                let (by0, v0) = start(y, ry, by, tex.height);
                let v = v0 + (y - by0) as i64 * (ry * 256.0) as i64;
                for col in 0..w {
                    let x = x0 + col as i32;
                    let (bx0, u0) = start(x, rx, bx, tex.width);
                    let u = u0 + (x - bx0) as i64 * (rx * 256.0) as i64;
                    out[row * w + col] = if up || up_y {
                        let su = u0 * 256 + (x - bx0) as i64 * (rx * 65536.0) as i64;
                        let sv = v0 * 256 + (y - by0) as i64 * (ry * 65536.0) as i64;
                        bilinear(tex, su, sv)
                    } else {
                        area(tex, u, v, u + (bx * 256.0) as i64, v + (by * 256.0) as i64)
                    } as u8;
                }
            }
            out
        }
        let tex = PaperTexture {
            width: 37,
            height: 29,
            gray: (0..37 * 29).map(|i| ((i * 53 + 17) % 256) as u8).collect(),
        };
        for &scale in &[10u16, 13, 37, 75, 99, 100, 101, 133, 250, 400, 500] {
            for &(x0, y0, w, h) in &[(0, 0, 64, 48), (-45, -17, 64, 48), (110, 205, 70, 33)] {
                let got = sample(&tex, scale, x0, y0, w, h);
                let want = reference(&tex, scale, x0, y0, w, h);
                assert_eq!(got, want, "scale={scale} rect=({x0},{y0},{w},{h})");
            }
        }
        // квадратная текстура 256×256 и нечётные размеры
        let sq = PaperTexture { width: 64, height: 64, gray: (0..4096).map(|i| ((i * 7 + 3) % 256) as u8).collect() };
        for &scale in &[10u16, 50, 100, 200, 500] {
            let got = sample(&sq, scale, -13, 29, 40, 40);
            let want = reference(&sq, scale, -13, 29, 40, 40);
            assert_eq!(got, want, "sq scale={scale}");
        }
    }

    #[test]
    fn dark_paper_thickens_light_paper_lightens() {
        let one = 0x4000;
        let px = [one / 4, one / 2, one / 4, one / 2];
        // середина текстуры почти ничего не меняет, нулевая сила — ничего
        let mid = apply_q14(px, 128, 100);
        assert!((0..4).all(|i| (mid[i] - px[i]).abs() <= 16), "{mid:?}");
        assert_eq!(apply_q14(px, 0, 0), px);
        let dark = apply_q14(px, 0, 100);
        assert!(dark[3] > px[3], "{dark:?}");
        let light = apply_q14(px, 255, 100);
        assert_eq!(light[3], px[3]);
        assert!(light[0] > px[0] && light[0] <= light[3], "{light:?}");
        // прозрачное не трогается
        assert_eq!(apply_q14([0; 4], 0, 100), [0; 4]);
    }

    /// Отпечатки берутся из `tips` своей папки; замена файла меняет слепок, сброс кэша даёт новую
    /// картинку (так «笔尖» обновляется без перезапуска).
    #[test]
    fn tips_refresh_from_the_user_folder() {
        let _guard = USER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("gs-tips-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("tips")).unwrap();
        set_user_dir(Some(dir.clone()));
        let ink = [0u8, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0];
        crate::io::save_image(&dir.join("tips/проба.png"), 2, 2, &ink).unwrap();
        assert!(tip_names().iter().any(|n| n == "проба"));
        let before = tips_stamp();
        assert_eq!(stamp_of("проба").unwrap().alpha, vec![255, 0, 255, 0]);
        // картинку заменили: слепок другой, после сброса читается новое содержимое
        let other = [0u8, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255];
        crate::io::save_image(&dir.join("tips/проба.png"), 2, 2, &other).unwrap();
        assert_ne!(before, tips_stamp());
        forget_tips();
        assert_eq!(stamp_of("проба").unwrap().alpha, vec![0, 255, 0, 255]);
        // набор: «имя.2.png» — вторая картинка, а не отдельный отпечаток
        std::fs::remove_file(dir.join("tips/проба.png")).unwrap();
        std::fs::write(dir.join("tips/проба.2.png"), b"not a png").unwrap();
        assert!(!tip_names().iter().any(|n| n == "проба.2"));
        forget_tips();
        std::fs::remove_dir_all(&dir).ok();
        set_user_dir(None);
    }

    /// Пользовательский узор «渗化»: картинка пишется в свою папку (`blotmap`, 256×256 BMP),
    /// находится по имени, повторный импорт не плодит копий, старый общий узор скрыт.
    #[test]
    fn blot_saves_to_user_folder_and_lists() {
        let _guard = USER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("gs-blot-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("blotmap")).unwrap();
        set_user_dir(Some(dir.clone()));
        let ink = [0u8, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0];
        let n = save_blot_rgba("проба узора", 2, 2, &ink).unwrap();
        assert_eq!(n, "проба узора");
        let t = texture_of("blotmap", &n).unwrap();
        assert_eq!((t.width, t.height), (256, 256));
        assert_eq!((t.gray[0], t.gray[255]), (0, 255));
        assert!(blot_names().iter().any(|x| x == &n));
        assert_eq!(save_blot_rgba("проба узора", 2, 2, &ink).unwrap(), n);
        let other = [255u8, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255];
        assert_eq!(save_blot_rgba("проба узора", 2, 2, &other).unwrap(), "проба узора 2");
        std::fs::write(dir.join("blotmap/渗化和杂色.bmp"), PaperTexture { width: 2, height: 2, gray: vec![0; 4] }.to_bmp()).unwrap();
        assert!(!blot_names().iter().any(|x| x == "渗化和杂色"));
        std::fs::remove_dir_all(&dir).ok();
        set_user_dir(None);
    }

    /// Проверка на настоящих отпечатках: `TIPS_DIR=папка_с_tips_рядом cargo test -p paint-core -- --ignored reads_local_tips`.
    #[test]
    #[ignore]
    fn reads_local_tips() {
        let Some(dir) = std::env::var_os("TIPS_DIR") else { return };
        set_user_dir(Some(std::path::PathBuf::from(dir)));
        let names = tip_names();
        println!("отпечатков: {}", names.len());
        assert!(names.len() >= 10, "{names:?}");
        for n in &names {
            let s = stamp_of(n).unwrap_or_else(|| panic!("«{n}» не прочитан"));
            println!("  «{n}» {}x{} краски {}", s.width, s.height, s.alpha.iter().filter(|&&a| a > 0).count());
            assert!(s.width > 0 && s.height > 0 && s.alpha.iter().any(|&a| a > 0));
        }
        set_user_dir(None);
    }
}
