//! Параметры и вычисления коррекций C3, которых нет в SAI/PSD: CMYK, «线条强化»
//! (Line Art), «网点» (Halftone) и «Хроматическая аберрация». Формулы перенесены из C3
//! (`C2AdjustmentShaders.metal`) — это те же проходы, что C3 считает на GPU.

use crate::adjust::{ChromaticAberration, ColorBalance};
use crate::tile::TILE;

/// C3 «Хроматическая аберрация» по готовому полю соседей (как `webApplyChromaticAberration`).
/// `padded` — предумноженное сведение стопки под слоем с запасом `pad` вокруг плитки `key`.
/// `canvas` — размер холста; выборка за краем повторяет крайний пиксель, как в C3.
#[allow(clippy::too_many_arguments)]
pub fn chromatic_apply(
    out: &mut [[f32; 4]],
    padded: &[[f32; 4]],
    pw: usize,
    pad: usize,
    key: (i32, i32),
    canvas: (i32, i32),
    paper: [f32; 3],
    ca: &ChromaticAberration,
) {
    let ph = padded.len() / pw;
    let (kx, ky) = (key.0 * TILE, key.1 * TILE);
    let (cw, ch) = (canvas.0, canvas.1);
    let strength = ca.strength.clamp(0.0, 100.0);
    if strength <= 1e-6 {
        return;
    }
    let edge_sharpen = ca.edge_sharpen.clamp(0.0, 100.0) / 100.0;
    let angle = ca.angle * std::f32::consts::PI / 180.0;
    let corner_boost = ca.corner_boost.clamp(0.0, 500.0) / 500.0;
    let dynamic_blur = ca.dynamic_blur.clamp(0.0, 100.0) / 100.0;
    let (cos, sin) = (angle.cos(), angle.sin());
    let base_offset = (strength / 100.0 * 12.0).max(0.25);
    let lum = [0.299f32, 0.587, 0.114];

    let sample = |ax: i32, ay: i32| -> [f32; 3] {
        let x = ax.clamp(0, cw.max(1) - 1);
        let y = ay.clamp(0, ch.max(1) - 1);
        let px = (x + pad as i32 - kx) as usize;
        let py = (y + pad as i32 - ky) as usize;
        if px >= pw || py >= ph {
            return paper;
        }
        let p = padded[py * pw + px];
        if p[3] <= 1e-6 {
            // Прозрачное — это бумага, а не чёрная дыра: иначе на стыке плиток
            // и по краю мазка появляются тёмные квадраты.
            return paper;
        }
        [p[0] / p[3], p[1] / p[3], p[2] / p[3]]
    };

    for y in 0..TILE as i32 {
        for x in 0..TILE as i32 {
            let i = y as usize * TILE as usize + x as usize;
            let alpha = out[i][3];
            if alpha <= 0.0 {
                continue;
            }
            let ax = kx + x;
            let ay = ky + y;
            let base = sample(ax, ay);
            let center_luma = base[0] * lum[0] + base[1] * lum[1] + base[2] * lum[2];
            let mut edge_mask = 0.0;
            if edge_sharpen > 1e-6 {
                let l = sample(ax - 1, ay);
                let r = sample(ax + 1, ay);
                let u = sample(ax, ay - 1);
                let d = sample(ax, ay + 1);
                let gx = (r[0] * lum[0] + r[1] * lum[1] + r[2] * lum[2] - (l[0] * lum[0] + l[1] * lum[1] + l[2] * lum[2])).abs();
                let gy = (d[0] * lum[0] + d[1] * lum[1] + d[2] * lum[2] - (u[0] * lum[0] + u[1] * lum[1] + u[2] * lum[2])).abs();
                edge_mask = ((gx + gy) * 1.75).clamp(0.0, 1.0);
            }
            let edge_distance = ax.min(ay).min((cw - 1 - ax).max(0)).min((ch - 1 - ay).max(0));
            let edge_t = 1.0 - (edge_distance as f32 / (cw.min(ch).max(1) as f32 * 0.5)).clamp(0.0, 1.0);
            let edge_norm = edge_t * edge_t * (3.0 - 2.0 * edge_t);
            let highlight = ((center_luma - 0.55) / 0.45).clamp(0.0, 1.0);
            let highlight = highlight * highlight * (3.0 - 2.0 * highlight);
            let offset_scale = 1.0 + edge_mask * edge_sharpen * 1.5 + edge_norm * corner_boost * 5.25;
            let dx = (cos * base_offset * offset_scale).round() as i32;
            let dy = (sin * base_offset * offset_scale).round() as i32;
            let (rx, ry) = (ax + dx, ay + dy);
            let (bx, by) = (ax - dx, ay - dy);
            let blur_radius = base_offset * dynamic_blur * (0.35 + highlight * 1.85);
            let rgb;
            if blur_radius <= 0.45 {
                rgb = [sample(rx, ry)[0], base[1], sample(bx, by)[2]];
            } else {
                let bdx = (cos * blur_radius).round() as i32;
                let bdy = (sin * blur_radius).round() as i32;
                let tap = |cx: i32, cy: i32, ch: usize| -> f32 {
                    sample(cx, cy)[ch] * 0.4
                        + sample(cx + bdx, cy + bdy)[ch] * 0.22
                        + sample(cx - bdx, cy - bdy)[ch] * 0.22
                        + sample(cx + bdx * 2, cy + bdy * 2)[ch] * 0.08
                        + sample(cx - bdx * 2, cy - bdy * 2)[ch] * 0.08
                };
                let r = tap(rx, ry, 0);
                let b = tap(bx, by, 2);
                let g_blur = tap(ax, ay, 1);
                let mix = (dynamic_blur * (0.15 + highlight * 0.4)).clamp(0.0, 1.0);
                let g = base[1] + (g_blur - base[1]) * mix;
                rgb = [r, g, b];
            }
            out[i] = [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha];
        }
    }
}

/// «Цветовой баланс» по буферу плитки (предумноженные точки).
pub fn color_balance_apply(cb: &ColorBalance, buf: &mut [[f32; 4]]) {
    for p in buf.iter_mut() {
        if p[3] <= 0.0 {
            continue;
        }
        let a = p[3];
        let c = cb.apply_rgb([p[0] / a, p[1] / a, p[2] / a]);
        *p = [c[0] * a, c[1] * a, c[2] * a, a];
    }
}

/// Форма растровой точки в «网点».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HalftoneShape {
    Round,
    Diamond,
    Ellipse,
    Square,
    Cross,
    Line,
}

impl HalftoneShape {
    pub const ALL: [HalftoneShape; 6] =
        [HalftoneShape::Round, HalftoneShape::Diamond, HalftoneShape::Ellipse, HalftoneShape::Square, HalftoneShape::Cross, HalftoneShape::Line];

    /// Название для списка в окне настроек.
    pub fn label(self) -> &'static str {
        match self {
            HalftoneShape::Round => "Круг",
            HalftoneShape::Diamond => "Ромб",
            HalftoneShape::Ellipse => "Эллипс",
            HalftoneShape::Square => "Прямоугольник",
            HalftoneShape::Cross => "Крест",
            HalftoneShape::Line => "Линия",
        }
    }

    /// Как C3 пишет форму в SSSP.
    pub fn c3_name(self) -> &'static str {
        match self {
            HalftoneShape::Round => "round",
            HalftoneShape::Diamond => "diamond",
            HalftoneShape::Ellipse => "ellipse",
            HalftoneShape::Square => "square",
            HalftoneShape::Cross => "cross",
            HalftoneShape::Line => "line",
        }
    }

    pub fn from_c3(name: &str) -> HalftoneShape {
        match name {
            "square" => HalftoneShape::Square,
            "line" => HalftoneShape::Line,
            "ellipse" => HalftoneShape::Ellipse,
            "diamond" => HalftoneShape::Diamond,
            "cross" => HalftoneShape::Cross,
            _ => HalftoneShape::Round,
        }
    }

    pub fn from_index(i: i64) -> HalftoneShape {
        match i {
            1 => HalftoneShape::Diamond,
            2 => HalftoneShape::Ellipse,
            3 => HalftoneShape::Square,
            4 => HalftoneShape::Cross,
            5 => HalftoneShape::Line,
            _ => HalftoneShape::Round,
        }
    }

    pub fn index(self) -> i64 {
        match self {
            HalftoneShape::Round => 0,
            HalftoneShape::Diamond => 1,
            HalftoneShape::Ellipse => 2,
            HalftoneShape::Square => 3,
            HalftoneShape::Cross => 4,
            HalftoneShape::Line => 5,
        }
    }
}

/// Как чернила «线条强化» ложатся на рисунок.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineArtBlend {
    Normal,
    Multiply,
    Screen,
    Overlay,
}

impl LineArtBlend {
    pub const ALL: [LineArtBlend; 4] = [LineArtBlend::Normal, LineArtBlend::Multiply, LineArtBlend::Screen, LineArtBlend::Overlay];

    pub fn label(self) -> &'static str {
        match self {
            LineArtBlend::Normal => "Обычный",
            LineArtBlend::Multiply => "Умножение",
            LineArtBlend::Screen => "Экран",
            LineArtBlend::Overlay => "Перекрытие",
        }
    }

    pub fn c3_name(self) -> &'static str {
        match self {
            LineArtBlend::Normal => "normal",
            LineArtBlend::Multiply => "multiply",
            LineArtBlend::Screen => "screen",
            LineArtBlend::Overlay => "overlay",
        }
    }

    pub fn from_c3(name: &str) -> LineArtBlend {
        match name {
            "multiply" => LineArtBlend::Multiply,
            "screen" => LineArtBlend::Screen,
            "overlay" => LineArtBlend::Overlay,
            _ => LineArtBlend::Normal,
        }
    }

    pub fn from_index(i: i64) -> LineArtBlend {
        match i {
            1 => LineArtBlend::Multiply,
            2 => LineArtBlend::Screen,
            3 => LineArtBlend::Overlay,
            _ => LineArtBlend::Normal,
        }
    }

    pub fn index(self) -> i64 {
        match self {
            LineArtBlend::Normal => 0,
            LineArtBlend::Multiply => 1,
            LineArtBlend::Screen => 2,
            LineArtBlend::Overlay => 3,
        }
    }
}

/// CMYK-печать: четыре растровые сетки с разными углами, как в C3.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CmykScreen {
    /// Сторона ячейки в пикселях (C3: 2..96).
    pub dot_size: f32,
    /// Базовый угол сетки.
    pub angle: f32,
    /// Сила голубой / пурпурной / жёлтой / чёрной краски в процентах (-100..100).
    pub cyan: f32,
    pub magenta: f32,
    pub yellow: f32,
    pub black: f32,
}

impl Default for CmykScreen {
    fn default() -> Self {
        Self { dot_size: 82.0, angle: 15.0, cyan: 0.0, magenta: 0.0, yellow: 0.0, black: 0.0 }
    }
}

/// «线条强化»: чернила вдоль краёв рисунка снизу.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineArt {
    pub intensity: f32,
    pub sharpness: f32,
    pub thickness: f32,
    pub shadows: f32,
    pub midtones: f32,
    pub highlights: f32,
    pub color: [u8; 3],
    pub blend: LineArtBlend,
}

impl Default for LineArt {
    fn default() -> Self {
        // Значения C3 для нового слоя; их же C3 пишет в SSSP.
        Self {
            intensity: 100.0,
            sharpness: 100.0,
            thickness: 13.0,
            shadows: 24.0,
            midtones: 32.0,
            highlights: 90.0,
            color: [0, 0, 0],
            blend: LineArtBlend::Multiply,
        }
    }
}

/// «网点»: одна сетка на тон или по сетке на канал.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Halftone {
    /// Период сетки в пикселях.
    pub size: f32,
    pub angle: f32,
    pub density: f32,
    pub contrast: f32,
    pub brightness: f32,
    pub jitter: f32,
    pub shape: HalftoneShape,
    pub color: bool,
    pub preserve_white: bool,
    /// Порог белого и чёрного в процентах: концы тонального диапазона печатаются как бумага/краска.
    pub white: f32,
    pub black: f32,
}

impl Default for Halftone {
    fn default() -> Self {
        Self {
            // C3 по умолчанию: frequency 32 → ячейка 180 / 32 = 5.625 px.
            size: 180.0 / 32.0,
            angle: 45.0,
            density: 50.0,
            contrast: 0.0,
            brightness: 0.0,
            jitter: 0.0,
            shape: HalftoneShape::Round,
            color: false,
            preserve_white: true,
            white: 0.0,
            black: 0.0,
        }
    }
}

const PI: f32 = 3.141_592_7;

/// sin/cos по углу с маленьким кэшем на поток: в сетках угол один на проход, а точек —
/// тысячи; сам `sin_cos` стоит дороже всей остальной точки.
fn sin_cos_deg(degrees: f32) -> (f32, f32) {
    sin_cos_rad(degrees * PI / 180.0)
}

fn sin_cos_rad(radians: f32) -> (f32, f32) {
    struct Cache {
        slots: [(u32, f32, f32); 8],
        next: usize,
    }
    thread_local! {
        static CACHE: std::cell::RefCell<Cache> = const { std::cell::RefCell::new(Cache { slots: [(u32::MAX, 0.0, 0.0); 8], next: 0 }) };
    }
    let bits = radians.to_bits();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        for &(b, sin, cos) in c.slots.iter() {
            if b == bits {
                return (sin, cos);
            }
        }
        let (sin, cos) = radians.sin_cos();
        let i = c.next;
        c.slots[i] = (bits, sin, cos);
        c.next = (i + 1) % 8;
        (sin, cos)
    })
}

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn ink_strength(ink: f32, adjustment: f32) -> f32 {
    let amount = (adjustment / 100.0).clamp(-1.0, 1.0);
    let base = ink.clamp(0.0, 1.0);
    if amount >= 0.0 {
        base + (1.0 - base) * (amount * (1.0 - base * 0.35))
    } else {
        base * (1.0 + amount)
    }
}

fn fract01(v: f32) -> f32 {
    v - v.floor()
}

/// C3 `webScreenPrintDot`: круглая точка площади `ink` в повёрнутой ячейке.
fn cmyk_dot(x: f32, y: f32, angle_degrees: f32, cell_size: f32, ink: f32) -> f32 {
    let ink = ink.clamp(0.0, 1.0);
    if ink <= 0.0 {
        return 0.0;
    }
    let (sin, cos) = sin_cos_deg(angle_degrees);
    let rotated = (x * cos - y * sin, x * sin + y * cos);
    let cell = cell_size.max(1.0);
    let cx = fract01(rotated.0 / cell) - 0.5;
    let cy = fract01(rotated.1 / cell) - 0.5;
    let radius = ink.sqrt() * 0.62;
    let distance = (cx * cx + cy * cy).sqrt();
    let edge = radius + 0.055;
    if distance <= radius {
        1.0
    } else if distance >= edge {
        0.0
    } else {
        let t = (distance - radius) / (edge - radius);
        1.0 - t * t * (3.0 - 2.0 * t)
    }
}

/// Цвет после CMYK-печати для точки `(x, y)` холста.
pub fn cmyk_pixel(rgb: [f32; 3], x: i32, y: i32, p: &CmykScreen) -> [f32; 3] {
    let cell_size = p.dot_size.clamp(2.0, 512.0);
    let pos = (x as f32 + 0.5, y as f32 + 0.5);
    let rgb = [rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0)];
    let cmy = [1.0 - rgb[0], 1.0 - rgb[1], 1.0 - rgb[2]];
    let mut k = cmy[0].min(cmy[1]).min(cmy[2]);
    let cmy_only = [
        ink_strength((cmy[0] - k) / (1.0 - k).max(1e-4), p.cyan),
        ink_strength((cmy[1] - k) / (1.0 - k).max(1e-4), p.magenta),
        ink_strength((cmy[2] - k) / (1.0 - k).max(1e-4), p.yellow),
    ];
    k = ink_strength(k.clamp(0.0, 1.0), p.black);
    let c = cmyk_dot(pos.0 - 1.0, pos.1 - 1.0, p.angle + 15.0, cell_size, cmy_only[0]);
    let m = cmyk_dot(pos.0 + 1.0, pos.1 - 1.0, p.angle + 75.0, cell_size, cmy_only[1]);
    let y_ink = cmyk_dot(pos.0 - 1.0, pos.1 + 1.0, p.angle, cell_size, cmy_only[2]);
    // C/M/Y/K — четыре отдельные печатные формы. Каждая сдвинута на один пиксель от центра
    // исходной точки, иначе при малом размере ячейки все четыре цвета ложатся почти в одну
    // точку и CMYK читается как чёрно-белая сетка, а не как цветоделение.
    let black = cmyk_dot(pos.0 + 1.0, pos.1 + 1.0, p.angle + 45.0, cell_size * 0.86, k);
    // Каждая краска гасит свой канал бумаги: C — красный, M — зелёный, Y — синий, K — все.
    // Раньше здесь было одно скалярное произведение на все три канала, из-за чего цвет
    // превращался в чёрно-белую сетку, а не в цветоделение.
    let paper = [
        (1.0 - c * 0.92) * (1.0 - black * 0.94),
        (1.0 - m * 0.90) * (1.0 - black * 0.94),
        (1.0 - y_ink * 0.86) * (1.0 - black * 0.94),
    ];
    std::array::from_fn(|i| (rgb[i] + (paper[i].clamp(0.0, 1.0) - rgb[i]) * 0.86).clamp(0.0, 1.0))
}

fn merge_at(shape: HalftoneShape) -> f32 {
    match shape {
        HalftoneShape::Round => 0.785_398_2,
        HalftoneShape::Diamond | HalftoneShape::Ellipse => 0.5,
        HalftoneShape::Square | HalftoneShape::Cross | HalftoneShape::Line => 1.0,
    }
}

fn shape_distance(shape: HalftoneShape, dx: f32, dy: f32, area: f32, period: f32) -> f32 {
    let (ax, ay) = (dx.abs(), dy.abs());
    const FRAC_1_SQRT_2: f32 = 0.707_106_78;
    match shape {
        HalftoneShape::Round => (dx * dx + dy * dy).sqrt() - period * (area / PI).sqrt(),
        HalftoneShape::Diamond => (ax + ay - period * (area * 0.5).sqrt()) * FRAC_1_SQRT_2,
        HalftoneShape::Ellipse => {
            let r = period * (area / PI).sqrt();
            let (a, b) = (r * 1.4, r * 0.7);
            (((dx * dx) / (a * a) + (dy * dy) / (b * b)).sqrt() - 1.0) * b
        }
        HalftoneShape::Square => ax.max(ay) - period * area.sqrt() * 0.5,
        HalftoneShape::Cross => ax.min(ay) - period * (1.0 - (1.0 - area).sqrt()) * 0.5,
        HalftoneShape::Line => ay - period * area * 0.5,
    }
}

fn cell_noise(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ 0x9e37_79b9;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    (h & 0xffff) as f32 / 65536.0
}

fn halftone_dot(tone: f32, x: i32, y: i32, axis: usize, p: &Halftone) -> f32 {
    let period = p.size.clamp(1.0, 512.0);
    let (sin, cos) = sin_cos_rad((p.angle + [15.0, 75.0, 0.0][axis.min(2)]).to_radians());
    let u = x as f32 * cos + y as f32 * sin;
    let v = y as f32 * cos - x as f32 * sin;
    let iu = (u / period).floor();
    let iv = (v / period).floor();
    let fu = u - iu * period;
    let fv = v - iv * period;
    let cell = (iu as i32, iv as i32);
    let jitter = p.jitter.clamp(0.0, 100.0) / 100.0;
    let ox = (cell_noise(cell.0, cell.1) - 0.5) * jitter * period;
    let oy = (cell_noise(cell.0 + 7919, cell.1 + 104_729) - 0.5) * jitter * period;
    let dx = fu - 0.5 * period - ox;
    let dy = fv - 0.5 * period - oy;
    let contrast = p.contrast.clamp(-100.0, 100.0) / 100.0;
    let brightness = p.brightness.clamp(-100.0, 100.0) / 200.0;
    let mut t = ((tone - 0.5) * (1.0 + contrast) + 0.5 + brightness).clamp(0.0, 1.0);
    let white = p.white.clamp(0.0, 100.0) / 100.0;
    let black = p.black.clamp(0.0, 100.0) / 100.0;
    if t >= 1.0 - white {
        t = 1.0;
    } else if t <= black {
        t = 0.0;
    }
    let gain = p.density.clamp(0.0, 100.0) / 50.0;
    let area = ((1.0 - t) * gain).clamp(0.0, 1.0);
    let cell_area = period * period;
    let (ax, ay) = (dx.abs(), dy.abs());
    if area <= merge_at(p.shape) {
        let sd = shape_distance(p.shape, dx, dy, area.max(1e-4), period);
        return (0.5 - sd).clamp(0.0, 1.0).min(area * cell_area);
    }
    let paper = 1.0 - area;
    let r = period * (paper / PI).sqrt();
    let (cx, cy) = (ax - 0.5 * period, ay - 0.5 * period);
    let hole = (0.5 - ((cx * cx + cy * cy).sqrt() - r)).clamp(0.0, 1.0).min(paper * cell_area);
    1.0 - hole
}

/// Цвет после растровой сетки для точки `(x, y)` холста.
pub fn halftone_pixel(rgb: [f32; 3], x: i32, y: i32, p: &Halftone) -> [f32; 3] {
    const WHITE_MIN: f32 = 252.0 / 255.0;
    if p.preserve_white && rgb.iter().all(|v| *v >= WHITE_MIN) {
        return rgb;
    }
    let c = [rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0)];
    if p.color {
        // C3's 彩色 网点 — это не три RGB-сетки, а четыре печатные формы CMYK.
        // Цветные точки C/M/Y/K сдвинуты на пиксель и ложатся как в цветовой модели:
        // C+M — синий, C+Y — зелёный, M+Y — красный, все четыре — чёрный.
        let contrast = p.contrast.clamp(-100.0, 100.0) / 100.0;
        let brightness = p.brightness.clamp(-100.0, 100.0) / 200.0;
        let tone = c.map(|v| ((v - 0.5) * (1.0 + contrast) + 0.5 + brightness).clamp(0.0, 1.0));
        let ink = (p.density.clamp(0.0, 100.0) - 50.0) * 2.0;
        let screen = CmykScreen {
            dot_size: p.size.clamp(2.0, 512.0),
            angle: p.angle,
            cyan: ink,
            magenta: ink,
            yellow: ink,
            black: ink,
        };
        cmyk_pixel(tone, x, y, &screen)
    } else {
        let tone = 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
        let v = 1.0 - halftone_dot(tone, x, y, 2, p);
        [v; 3]
    }
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn smoothstep(edge0: f32, edge1: f32, value: f32) -> f32 {
    if edge0 >= edge1 {
        return if value < edge0 { 0.0 } else { 1.0 };
    }
    let t = clamp01((value - edge0) / (edge1 - edge0));
    t * t * (3.0 - 2.0 * t)
}

fn sample_weight(distance: f32, thickness: f32) -> f32 {
    let reach = thickness.max(0.1);
    let soft_edge = 1.35f32.max(reach * 0.42);
    let radial = 1.0 - smoothstep(reach, reach + soft_edge, distance);
    let center_fade = smoothstep(0.12, 0.45f32.max(reach * 0.28), distance);
    clamp01(radial * center_fade)
}

fn line_radius(thickness: f32) -> i32 {
    let t = thickness.max(0.1);
    let soft = 1.35f32.max(t * 0.42);
    (t + soft).ceil().min(10.0) as i32
}

fn ring(thickness: f32) -> (Vec<(i32, i32, f32)>, f32, i32) {
    let t = thickness.max(0.1);
    let soft = 1.35f32.max(t * 0.42);
    let outer = t + soft;
    let outer_sq = outer * outer;
    let radius = line_radius(t);
    let mut offsets = Vec::new();
    let mut sum = 0.0;
    for oy in -radius..=radius {
        for ox in -radius..=radius {
            if ox == 0 && oy == 0 {
                continue;
            }
            let d2 = (ox * ox + oy * oy) as f32;
            if d2 >= outer_sq {
                continue;
            }
            let w = sample_weight(d2.sqrt(), t);
            if w > 0.0 {
                offsets.push((ox, oy, w));
                sum += w;
            }
        }
    }
    (offsets, sum.max(1e-5), radius)
}

fn tap_value(center_luma: f32, center: [f32; 3], neighbor_luma: f32, neighbor: &[f32; 4], weight: f32) -> f32 {
    let luma_term = (neighbor_luma - center_luma).abs() * 2.4;
    if luma_term >= 1.0 {
        return weight;
    }
    let d = [neighbor[0] - center[0], neighbor[1] - center[1], neighbor[2] - center[2]];
    let chroma_sq = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    if chroma_sq * 2.1025 <= luma_term * luma_term * 0.9999 {
        return luma_term * weight;
    }
    (chroma_sq.sqrt() * 1.45).max(luma_term).min(1.0) * weight
}

/// Смещения кольца и сумма весов для видеокарты: то же поле, что [`line_art_field`],
/// но ядро считается шейдером (там нужен список смещений).
pub fn line_art_taps(thickness: f32) -> (Vec<[f32; 4]>, f32) {
    let (offsets, sum, _radius) = ring(thickness);
    (offsets.into_iter().map(|(dx, dy, w)| [dx as f32, dy as f32, w, 0.0]).collect(), sum)
}

/// Поле `maxDiff` для **центральной** плитки `w×h`, лежащей в `padded` с отступом
/// `(ox, oy)`. В `padded` должны быть соседи не меньше чем на [`line_radius`] пикселей,
/// иначе край плитки снова даст шов.
pub fn line_art_field(padded: &[[f32; 4]], pw: usize, ph: usize, ox: usize, oy: usize, w: usize, h: usize, thickness: f32) -> Vec<f32> {
    let (offsets, weight_sum, _radius) = ring(thickness);
    let luma_all: Vec<f32> = padded.iter().map(|p| luma([p[0], p[1], p[2]])).collect();
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        let py = oy + y;
        for x in 0..w {
            let px = ox + x;
            let i = py * pw + px;
            if padded[i][3] <= 0.0 {
                continue;
            }
            let c = [padded[i][0], padded[i][1], padded[i][2]];
            let center_luma = luma_all[i];
            let mut acc = 0.0;
            for &(dx, dy, weight) in &offsets {
                let nx = px as i32 + dx;
                let ny = py as i32 + dy;
                if nx < 0 || ny < 0 || nx >= pw as i32 || ny >= ph as i32 {
                    continue;
                }
                let ni = ny as usize * pw + nx as usize;
                // nx, ny уже проверены по границам `padded`
                let neighbor = unsafe { padded.get_unchecked(ni) };
                acc += tap_value(center_luma, c, unsafe { *luma_all.get_unchecked(ni) }, neighbor, weight);
            }
            out[y * w + x] = clamp01(acc / weight_sum);
        }
    }
    out
}

/// Наложить чернила «线条强化» на premultiplied-буфер `buf` (центральная плитка).
pub fn line_art_apply(buf: &mut [[f32; 4]], field: &[f32], p: &LineArt) {
    let intensity = p.intensity.clamp(0.0, 300.0) / 100.0;
    if intensity <= 1e-6 {
        return;
    }
    let sharpness = p.sharpness.clamp(0.0, 100.0) / 100.0;
    let zone = [
        clamp01(p.shadows / 100.0),
        clamp01(p.midtones / 100.0),
        clamp01(p.highlights / 100.0),
    ];
    let line_color = [p.color[0] as f32 / 255.0, p.color[1] as f32 / 255.0, p.color[2] as f32 / 255.0];
    let edge_soft = (0.085 - sharpness.powf(1.35) * 0.082).max(1e-5);
    for (i, px) in buf.iter_mut().enumerate() {
        let a = px[3];
        if a <= 0.0 {
            continue;
        }
        let c = [px[0] / a, px[1] / a, px[2] / a];
        let t = luma(c).clamp(0.0, 1.0);
        let w = [
            clamp01((0.5 - t) * 2.0),
            clamp01(1.0 - (t - 0.5).abs() * 2.0),
            clamp01((t - 0.5) * 2.0),
        ];
        let opacity = clamp01(w[0] * zone[0] + w[1] * zone[1] + w[2] * zone[2]);
        if opacity <= 1e-6 {
            continue;
        }
        let max_diff = field.get(i).copied().unwrap_or(0.0);
        let edge_mask = smoothstep(0.06, 0.06 + edge_soft, max_diff);
        let alpha = clamp01(edge_mask * (max_diff * 1.2).clamp(0.0, 1.0) * intensity * opacity);
        if alpha <= 0.0 {
            continue;
        }
        let blended = match p.blend {
            LineArtBlend::Normal => line_color,
            LineArtBlend::Multiply => [c[0] * line_color[0], c[1] * line_color[1], c[2] * line_color[2]],
            LineArtBlend::Screen => [
                1.0 - (1.0 - c[0]) * (1.0 - line_color[0]),
                1.0 - (1.0 - c[1]) * (1.0 - line_color[1]),
                1.0 - (1.0 - c[2]) * (1.0 - line_color[2]),
            ],
            LineArtBlend::Overlay => std::array::from_fn(|ch| {
                if c[ch] >= 0.5 {
                    1.0 - 2.0 * (1.0 - c[ch]) * (1.0 - line_color[ch])
                } else {
                    2.0 * c[ch] * line_color[ch]
                }
            }),
        };
        for ch in 0..3 {
            px[ch] = clamp01(c[ch] + (blended[ch] - c[ch]) * alpha) * a;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmyk_keeps_the_ink_colors() {
        // Голубой исходник: C гасит красный канал, M и Y почти не должны его трогать.
        // Раньше все каналы гасились одним и тем же произведением красок и цвет
        // сваливался в серую сетку.
        let p = CmykScreen { dot_size: 16.0, angle: 0.0, cyan: 0.0, magenta: 0.0, yellow: 0.0, black: 0.0 };
        let mut max_spread = 0.0f32;
        for y in 0..48 {
            for x in 0..48 {
                let out = cmyk_pixel([0.2, 0.8, 0.9], x, y, &p);
                let spread = out.iter().cloned().fold(0.0f32, f32::max) - out.iter().cloned().fold(1.0f32, f32::min);
                max_spread = max_spread.max(spread);
            }
        }
        assert!(max_spread > 0.3, "CMYK потерял цвет: максимальный разброс каналов {max_spread}");
    }

    #[test]
    fn halftone_color_mode_prints_cmyk() {
        let p = Halftone { size: 64.0, angle: 0.0, color: true, ..Default::default() };
        let mut max_spread = 0.0f32;
        for y in 0..64 {
            for x in 0..64 {
                let out = halftone_pixel([0.2, 0.8, 0.9], x, y, &p);
                let max = out.iter().cloned().fold(0.0f32, f32::max);
                let min = out.iter().cloned().fold(1.0f32, f32::min);
                max_spread = max_spread.max(max - min);
            }
        }
        assert!(max_spread > 0.3, "彩色网点 должен печатать CMYK, а не серую сетку: {max_spread}");
    }

    #[test]
    fn cmyk_and_halftone_change_the_tone() {
        let c = cmyk_pixel([0.5, 0.5, 0.5], 3, 4, &CmykScreen::default());
        assert!(c.iter().any(|v| (*v - 0.5).abs() > 0.01));
        let h = halftone_pixel([0.5, 0.5, 0.5], 3, 4, &Halftone::default());
        assert!(h.iter().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    #[ignore = "замер"]
    fn field_lanes_probe() {
        let n = 84usize;
        let mut px = vec![[0.0f32; 4]; n * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                px[y * n + x] = [v, 1.0 - v, v * 0.5, 1.0];
            }
        }
        let la = LineArt::default();
        let (offsets, weight_sum, _radius) = ring(la.thickness);
        let luma_all: Vec<f32> = px.iter().map(|p| luma([p[0], p[1], p[2]])).collect();
        let lanes = 12;
        for pass in 0..4 {
            let t = std::time::Instant::now();
            let mut out = vec![0.0f32; 64 * 64];
            let chunk = (64usize).div_ceil(lanes);
            std::thread::scope(|s| {
                for (i, rows) in out.chunks_mut(chunk * 64).enumerate() {
                    let offsets = &offsets;
                    let luma_all = &luma_all;
                    let padded = &px;
                    s.spawn(move || {
                        for (y, row) in rows.chunks_mut(64).enumerate() {
                            let py = 10 + i * chunk + y;
                            for x in 0..64 {
                                let px_i = 10 + x;
                                let i2 = py * n + px_i;
                                if padded[i2][3] <= 0.0 {
                                    continue;
                                }
                                let c = [padded[i2][0], padded[i2][1], padded[i2][2]];
                                let center_luma = luma_all[i2];
                                let mut acc = 0.0;
                                for &(dx, dy, weight) in offsets {
                                    let nx = px_i as i32 + dx;
                                    let ny = py as i32 + dy;
                                    if nx < 0 || ny < 0 || nx >= n as i32 || ny >= n as i32 {
                                        continue;
                                    }
                                    let ni = ny as usize * n + nx as usize;
                                    acc += tap_value(center_luma, c, luma_all[ni], &padded[ni], weight);
                                }
                                row[x] = clamp01(acc / weight_sum);
                            }
                        }
                    });
                }
            });
            eprintln!("lanes {lanes} pass {pass}: {:?}", t.elapsed());
        }
    }

    #[test]
    #[ignore = "замер"]
    fn field_offset_major_probe() {
        let n = 84usize;
        let mut px = vec![[0.0f32; 4]; n * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                px[y * n + x] = [v, 1.0 - v, v * 0.5, 1.0];
            }
        }
        let la = LineArt::default();
        let (offsets, weight_sum, _) = ring(la.thickness);
        eprintln!("смещений: {}", offsets.len());
        let luma_all: Vec<f32> = px.iter().map(|p| luma([p[0], p[1], p[2]])).collect();
        for pass in 0..3 {
            let t = std::time::Instant::now();
            let mut out = vec![0.0f32; 64 * 64];
            for &(dx, dy, weight) in &offsets {
                for y in 0..64usize {
                    let py = 10 + y;
                    for x in 0..64usize {
                        let pxx = 10 + x;
                        let i = py * n + pxx;
                        if px[i][3] <= 0.0 {
                            continue;
                        }
                        let nx = (pxx as i32 + dx) as usize;
                        let ny = (py as i32 + dy) as usize;
                        let ni = ny * n + nx;
                        out[y * 64 + x] += tap_value(luma_all[i], [px[i][0], px[i][1], px[i][2]], luma_all[ni], &px[ni], weight);
                    }
                }
            }
            for v in out.iter_mut() {
                *v = clamp01(*v / weight_sum);
            }
            eprintln!("offset-major проход {pass}: {:?}", t.elapsed());
        }
    }

    #[test]
    #[ignore = "замер"]
    fn field_speed_probe() {
        let n = 84usize;
        let mut px = vec![[0.0f32; 4]; n * n];
        for y in 0..n {
            for x in 0..n {
                let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
                px[y * n + x] = [v, 1.0 - v, v * 0.5, 1.0];
            }
        }
        let la = LineArt::default();
        for pass in 0..3 {
            let t = std::time::Instant::now();
            let field = line_art_field(&px, n, n, 10, 10, 64, 64, la.thickness);
            let e1 = t.elapsed();
            let mut adj = px.clone();
            let t2 = std::time::Instant::now();
            line_art_apply(&mut adj, &field, &la);
            eprintln!("pass {pass}: поле {e1:?}, наложение {:?}", t2.elapsed());
        }
    }

    #[test]
    fn line_art_leaves_flat_areas_and_inks_an_edge() {
        let mut px = vec![[1.0, 1.0, 1.0, 1.0]; 64 * 64];
        for y in 0..64 {
            for x in 32..64 {
                px[y * 64 + x] = [0.05, 0.05, 0.05, 1.0];
            }
        }
        let field = line_art_field(&px, 64, 64, 0, 0, 64, 64, 13.0);
        let mut out = px.clone();
        line_art_apply(&mut out, &field, &LineArt::default());
        assert!(out[32 * 64 + 31][0] < 0.9);
        assert!((out[0][0] - 1.0).abs() < 1e-6);
    }
}
