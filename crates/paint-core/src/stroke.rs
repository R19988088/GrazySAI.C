//! Штрих: цепочка отпечатков кисти вдоль траектории пера.
//!
//! Пока перо не поднято, штрих копит «покрытие» в отдельной маске. Отпечатки накладываются
//! друг на друга как полупрозрачные слои; непрозрачность каждого подобрана так, чтобы вдоль оси
//! мазка получалась заданная плотность (так устроено в образце). Сверх этой плотности маска не
//! растёт, поэтому повторный проход тем же штрихом краску не темнит. На слой штрих переносится
//! целиком — это же даёт одну запись отмены.

use crate::brush::BrushParams;
use crate::dab::{step_factor, Dab, DabInput};
use crate::pattern::{ColorPattern, PatternDab};

/// Симметрия штриха: оси x = `x` (отражение слева направо) и/или y = `y` (сверху вниз).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mirror {
    pub x: Option<f32>,
    pub y: Option<f32>,
    /// Бесшовный режим: размер холста (ширина, высота). Отпечаток переносится внутрь холста, а у
    /// края повторяется с другой стороны.
    pub wrap: Option<(f32, f32)>,
    /// Симметрия по кругу (симметричная линейка SAI 2019+): вместо осей `x`/`y`.
    pub radial: Option<Radial>,
}

/// Симметрия по кругу: центр, угол первой оси (радианы, 0 — вертикальная, по часовой), число
/// частей `n` (1–20) и отражение. С отражением — `n` осей и `2n` копий, без — `n` копий поворотом.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Radial {
    pub cx: f32,
    pub cy: f32,
    pub angle: f32,
    pub n: u8,
    pub mirror: bool,
}

impl Radial {
    /// Копии точки (сама точка — первой).
    pub fn copies(&self, x: f32, y: f32) -> Vec<(f32, f32)> {
        let n = self.n.clamp(1, 20) as usize;
        let (vx, vy) = (x - self.cx, y - self.cy);
        // отражение относительно первой оси (направление (sin a, −cos a) — вверх от центра)
        let (dx, dy) = (self.angle.sin(), -self.angle.cos());
        let dot = vx * dx + vy * dy;
        let (mxv, myv) = (2.0 * dot * dx - vx, 2.0 * dot * dy - vy);
        let mut out = Vec::with_capacity(n * 2);
        for k in 0..n {
            let t = std::f32::consts::TAU * k as f32 / n as f32;
            let (s, c) = t.sin_cos();
            out.push((self.cx + vx * c - vy * s, self.cy + vx * s + vy * c));
        }
        if self.mirror {
            for k in 0..n {
                let t = std::f32::consts::TAU * k as f32 / n as f32;
                let (s, c) = t.sin_cos();
                out.push((self.cx + mxv * c - myv * s, self.cy + mxv * s + myv * c));
            }
        }
        out
    }
}

impl Mirror {
    /// Точка и её отражения (сама точка — первой); в бесшовном режиме — ещё и копии со сдвигом на
    /// размер холста, которые достают до холста отпечатком радиуса `reach`.
    fn images(&self, p: InputPoint, reach: f32) -> Vec<InputPoint> {
        let mut out = self.reflections(p);
        if let Some((w, h)) = self.wrap.filter(|&(w, h)| w > 0.0 && h > 0.0) {
            let near = |v: f32, size: f32| v > -reach && v < size + reach;
            out = out
                .into_iter()
                .flat_map(|q| {
                    let base = InputPoint { x: q.x.rem_euclid(w), y: q.y.rem_euclid(h), ..q };
                    let shifts = [0.0, -1.0, 1.0];
                    shifts.into_iter().flat_map(move |kx| shifts.into_iter().map(move |ky| (kx, ky))).filter_map(move |(kx, ky)| {
                        let c = InputPoint { x: base.x + kx * w, y: base.y + ky * h, ..base };
                        (near(c.x, w) && near(c.y, h)).then_some(c)
                    })
                })
                .collect();
        }
        out
    }

    fn reflections(&self, p: InputPoint) -> Vec<InputPoint> {
        if let Some(r) = self.radial {
            return r.copies(p.x, p.y).into_iter().map(|(x, y)| InputPoint { x, y, ..p }).collect();
        }
        let mut out = vec![p];
        if let Some(ax) = self.x {
            out.push(InputPoint { x: 2.0 * ax - p.x, ..p });
        }
        if let Some(ay) = self.y {
            let n = out.len();
            for i in 0..n {
                out.push(InputPoint { y: 2.0 * ay - out[i].y, ..out[i] });
            }
        }
        out
    }
}

/// Отпечаток по модели образца.
#[derive(Clone)]
enum Shape {
    Sai(Dab, f32),
    /// Двоичное перо: круг радиуса `r` без сглаживания (точка закрашена, если её центр в круге),
    /// непрозрачность `o`.
    Binary(f32, f32),
    /// Отпечаток-картинка с заранее посчитанными коэффициентами отображения.
    Stamp(StampShape),
}

/// Картинка отпечатка и её отображение на холст: всё, что не зависит от точки, посчитано один раз
/// на отпечаток (иначе на каждую точку приходилось бы по два деления).
#[derive(Clone)]
struct StampShape {
    st: Arc<Stamp>,
    /// Радиус (половина большей стороны в пикселях холста).
    r: f32,
    cos: f32,
    sin: f32,
    ratio: f32,
    /// `u = (cx·cos + cy·sin)·k + hw`.
    k: f32,
    /// `v = (-cx·sin + cy·cos)·ky + hh`.
    ky: f32,
    hw: f32,
    hh: f32,
    /// Радиус на холсте, за которым покрытие строго нулевое (с запасом на билинейный охват).
    clip_r: f32,
}

impl StampShape {
    fn new(st: Arc<Stamp>, hardness: f32, r: f32, cos: f32, sin: f32, ratio: f32) -> Self {
        // У картинки-отпечатка жёсткость не заложена в саму картинку: смягчаем её один раз
        // (с кэшем на отпечатке), дальше и CPU, и GPU видят одну и ту же готовую текстуру.
        let st = st.softened(hardness);
        let r = r.max(0.5);
        let k = st.width.max(st.height) as f32 / (2.0 * r.max(0.01));
        let ky = k / ratio.max(0.01);
        // Точка холста может задеть тексели в пределах `радиус содержимого + 1,5` текселя;
        // переводим это в радиус холста по обеим осям (эллипс вписан в этот круг).
        let texels = st.content_radius() + 1.5;
        let clip_r = if k > 1e-9 && ky > 1e-9 { texels * (1.0 / k).hypot(1.0 / ky) + 1.0 } else { r * std::f32::consts::SQRT_2 + 1.0 };
        let clip_r = clip_r.min(r * std::f32::consts::SQRT_2 + 1.0);
        let (hw, hh) = (st.width as f32 / 2.0, st.height as f32 / 2.0);
        Self { st, r, cos, sin, ratio, k, ky, hw, hh, clip_r }
    }

    #[inline]
    fn uv(&self, cx: f32, cy: f32) -> (f32, f32) {
        let u = (cx * self.cos + cy * self.sin) * self.k + self.hw;
        let v = (-cx * self.sin + cy * self.cos) * self.ky + self.hh;
        (u, v)
    }
}

/// Отпечаток-картинка с его настройками.
#[derive(Clone, Debug)]
pub struct Tip {
    pub stamp: Arc<Stamp>,
    /// Поворот, радианы (по часовой при y вниз).
    pub angle: f32,
    /// Случайный разброс поворота каждого отпечатка, радианы (±): как angle jitter в PhotoCraft.
    pub angle_jitter: f32,
    /// Толщина: доля по второй оси (1 — как есть, 0.2 — сплюснут впятеро).
    pub ratio: f32,
    /// Поворот ещё и по направлению мазка.
    pub follow: bool,
    /// Следующие картинки набора (кисти GIMP `.gih`, наборы CSP): отпечатки меняются по ходу мазка.
    pub more: Vec<Arc<Stamp>>,
    /// Смена картинок набора вразнобой, а не по порядку.
    pub random: bool,
}

impl Tip {
    pub fn new(stamp: Arc<Stamp>) -> Self {
        Self { stamp, angle: 0.0, angle_jitter: 0.0, ratio: 1.0, follow: false, more: Vec::new(), random: false }
    }

    /// Картинка для отпечатка номер `n` штриха.
    fn pick(&self, n: u64) -> Arc<Stamp> {
        let count = self.more.len() as u64 + 1;
        let i = if self.random {
            // перемешивание номера (splitmix64): повторяется от штриха к штриху, без генератора
            let mut z = n.wrapping_add(0x9e37_79b9_7f4a_7c15);
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) % count
        } else {
            n % count
        };
        if i == 0 { self.stamp.clone() } else { self.more[i as usize - 1].clone() }
    }
}

/// Случайный доворот отпечатка номер `n` в пределах ±`jitter` радиан (как angle jitter
/// в PhotoCraft: значение в градусах — максимальный разброс на каждый отпечаток).
#[inline]
fn tip_angle_jitter(n: u64, jitter: f32) -> f32 {
    if jitter <= 0.0 {
        return 0.0;
    }
    let r = crate::dynamics::hash01(n.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x5bd1_e995_2a_77_2f3d);
    (r * 2.0 - 1.0) * jitter
}

/// Отпечаток-картинка (кончик кисти CSP, Photoshop, GIMP, Krita): значения 0..=255, 255 — краска.
/// Большая сторона картинки вписывается в диаметр кисти.
#[derive(Clone, Debug)]
pub struct Stamp {
    pub width: usize,
    pub height: usize,
    pub alpha: Vec<u8>,
    /// Цветной отпечаток (ресурс «Картинка слоя (ARGB)», цветные кисти GIMP): свой цвет каждой
    /// точки, без предумножения; такой отпечаток кладёт свои цвета, а не основной.
    pub color: Option<Vec<[u8; 3]>>,
    /// Копия картинки с прозрачной рамкой в 1 тексель и цветом, упакованным в u32: выборка без
    /// проверок границ (за краем рамка даёт ровно 0, как и прежняя ветка «вне картинки»).
    pad: Arc<std::sync::OnceLock<StampPad>>,
    /// Последняя смягчённая копия (ключ — жёсткость в тысячных) для нынешнего штриха.
    soft: Arc<std::sync::Mutex<Option<(u16, Arc<Stamp>)>>>,
    /// Можно ли смягчать картинку жёсткостью: у `Stamp::disc` жёсткость уже в самом круге.
    softenable: bool,
}

/// Картинка отпечатка, подготовленная для горячего цикла.
#[derive(Debug)]
struct StampPad {
    /// Ширина с рамкой.
    w2: usize,
    /// Альфа с рамкой в 1 тексель.
    alpha: Vec<u8>,
    /// Цвет с рамкой (0x00RRGGBB), если отпечаток цветной.
    color: Option<Vec<u32>>,
    /// Наибольшее расстояние непрозрачного текселя от центра картинки, в текселях.
    radius: f32,
}

impl StampPad {
    fn new(st: &Stamp) -> Self {
        let (w, h) = (st.width, st.height);
        if w == 0 || h == 0 || st.alpha.len() < w * h {
            return Self { w2: w + 2, alpha: Vec::new(), color: None, radius: 0.0 };
        }
        let w2 = w + 2;
        // 4 запасных байта в хвосте: векторная выборка (AVX2) читает 4 байта разом с начала
        // текселя и с начала нижнего текселя; на последнем столбце это задевает хвост буфера.
        let mut alpha = vec![0u8; w2 * (h + 2) + 4];
        for y in 0..h {
            alpha[(y + 1) * w2 + 1..(y + 1) * w2 + 1 + w].copy_from_slice(&st.alpha[y * w..(y + 1) * w]);
        }
        let color = st.color.as_ref().filter(|c| c.len() >= w * h).map(|c| {
            let mut out = vec![0u32; w2 * (h + 2)];
            for y in 0..h {
                for x in 0..w {
                    let v = c[y * w + x];
                    out[(y + 1) * w2 + 1 + x] = ((v[0] as u32) << 16) | ((v[1] as u32) << 8) | v[2] as u32;
                }
            }
            out
        });
        let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
        let mut radius = 0.0f32;
        for y in 0..h {
            for x in 0..w {
                if st.alpha[y * w + x] != 0 {
                    let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                    radius = radius.max(dx * dx + dy * dy);
                }
            }
        }
        Self { w2, alpha, color, radius: radius.sqrt() }
    }
}

impl Stamp {
    /// Отпечаток из готовых байтов: `alpha` (0..=255, построчно) и необязательный цвет точки.
    pub fn new(width: usize, height: usize, alpha: Vec<u8>, color: Option<Vec<[u8; 3]>>) -> Self {
        Self {
            width,
            height,
            alpha,
            color,
            pad: Arc::new(std::sync::OnceLock::new()),
            soft: Arc::new(std::sync::Mutex::new(None)),
            softenable: true,
        }
    }

    #[inline]
    fn pad(&self) -> &StampPad {
        self.pad.get_or_init(|| StampPad::new(self))
    }

    /// Смягчённая жёсткостью копия картинки: 1.0 — сама картинка без изменений, 0 — самый
    /// мягкий край. Формула повторяет `c3_sampled_mask` из PhotoCraft: размытие с радиусом
    /// `0.6 + boost·6.4` текселя, спад к краю квадрата и степень `2.2 − 1.2·жёсткость`.
    /// Готовится один раз на пару «отпечаток + жёсткость» и дальше одинаково выбирается CPU и GPU.
    pub fn softened(self: &Arc<Self>, hardness: f32) -> Arc<Stamp> {
        let h = hardness.clamp(0.0, 1.0);
        if !self.softenable || h >= 0.999 {
            return self.clone();
        }
        let key = (h * 1000.0).round() as u16;
        {
            let cache = self.soft.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((k, s)) = cache.as_ref() {
                if *k == key {
                    return s.clone();
                }
            }
        }
        let made = Arc::new(self.soften(h));
        *self.soft.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, made.clone()));
        made
    }

    fn soften(&self, hardness: f32) -> Stamp {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 || self.alpha.len() < w * h {
            return Stamp::new(w, h, self.alpha.clone(), self.color.clone());
        }
        let hrd = hardness.clamp(0.0, 0.999);
        let boost = ((1.0 - hrd) * 5.0).clamp(0.0, 1.0);
        let reach = 0.6 + boost * 6.4;
        let dx = reach.min(0.125 * w as f32);
        let dy = reach.min(0.125 * h as f32);
        let power = 2.2 - 1.2 * hrd;
        let tail = (-2.5f32).exp();
        let inv_tail = 1.0 / (1.0 - tail);
        let table = |n: usize, off: f32| -> Vec<(usize, usize, f32)> {
            let last = n as f32 - 1.0;
            (0..n)
                .map(|i| {
                    let p = (i as f32 + off).clamp(0.0, last);
                    let i0 = p.floor() as usize;
                    (i0, (i0 + 1).min(n - 1), p - i0 as f32)
                })
                .collect()
        };
        let minus_x = table(w, -dx);
        let plus_x = table(w, dx);
        let minus_y = table(h, -dy);
        let plus_y = table(h, dy);
        // Горизонтальные сдвиги -dx/+dx и середины строк: 2 выборки на точку вместо 9.
        let mut mid = vec![0.0f32; w * h];
        let mut left = vec![0.0f32; w * h];
        let mut right = vec![0.0f32; w * h];
        let a = &self.alpha;
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let src = &a[row..row + w];
                let (l0, l1, lf) = minus_x[x];
                let (r0, r1, rf) = plus_x[x];
                mid[row + x] = src[x] as f32;
                left[row + x] = src[l0] as f32 + (src[l1] as f32 - src[l0] as f32) * lf;
                right[row + x] = src[r0] as f32 + (src[r1] as f32 - src[r0] as f32) * rf;
            }
        }
        // Спад к краю зависит от max(|2u−1|, |2v−1|) и убывает с расстоянием — берём минимум
        // из двух одномерных таблиц, без exp на каждую точку.
        let falloff = |d: f32| -> f32 {
            let t = ((d - hrd) / (1.0 - hrd)).clamp(0.0, 1.0);
            ((-2.5 * t * t).exp() - tail) * inv_tail
        };
        let fx_fall: Vec<f32> = (0..w).map(|x| falloff(((2.0 * (x as f32 + 0.5) / w as f32 - 1.0).abs()))).collect();
        let fy_fall: Vec<f32> = (0..h).map(|y| falloff(((2.0 * (y as f32 + 0.5) / h as f32 - 1.0).abs()))).collect();
        // Степень по таблице на 4096 долей (линейная доводка между узлами): ошибка порядка 1e-6,
        // заведомо меньше шага 1/255, а powf на каждую точку 512×512 заметно тормозил старт мазка.
        const POW_N: usize = 4096;
        let pow_lut: Vec<f32> = (0..=POW_N + 1)
            .map(|k| (k.min(POW_N) as f32 / POW_N as f32).powf(power))
            .collect();
        let inv255 = 1.0 / 255.0;
        let mut out = vec![0u8; w * h];
        for y in 0..h {
            let (m0, m1, mf) = minus_y[y];
            let (p0, p1, pf) = plus_y[y];
            let (r0, r1, r2, r3) = (m0 * w, m1 * w, p0 * w, p1 * w);
            let row = y * w;
            let fall_y = fy_fall[y];
            for x in 0..w {
                let i = row + x;
                let base = mid[i] * inv255;
                let lerp = |a0: f32, a1: f32, t: f32| a0 + (a1 - a0) * t;
                let up_m = lerp(mid[r0 + x], mid[r1 + x], mf);
                let dn_m = lerp(mid[r2 + x], mid[r3 + x], pf);
                let up_l = lerp(left[r0 + x], left[r1 + x], mf);
                let up_r = lerp(right[r0 + x], right[r1 + x], mf);
                let dn_l = lerp(left[r2 + x], left[r3 + x], pf);
                let dn_r = lerp(right[r2 + x], right[r3 + x], pf);
                let sum = 0.28 * mid[i]
                    + 0.11 * (left[i] + right[i] + up_m + dn_m)
                    + 0.07 * (up_l + up_r + dn_l + dn_r);
                let blur = sum * inv255;
                let clamped = base + (blur - base) * boost;
                let clamped = clamped.min(base).clamp(0.0, 1.0);
                let pv = clamped * POW_N as f32;
                let pi = pv as usize;
                let p0 = pow_lut[pi];
                let p1 = pow_lut[(pi + 1).min(POW_N)];
                let powered = p0 + (p1 - p0) * (pv - pi as f32);
                let val = powered * fx_fall[x].min(fall_y);
                out[i] = (val.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
        Stamp::new(w, h, out, self.color.clone())
    }

    /// Радиус содержимого в текселях (для отсечения пустых углов квадрата).
    fn content_radius(&self) -> f32 {
        self.pad().radius
    }

    /// Значение в точке (u, v) картинки (в её пикселях, центр пикселя — +0,5), билинейно; за
    /// краем — 0.
    #[inline]
    fn sample(&self, p: &StampPad, u: f32, v: f32) -> f32 {
        let (w, h) = (self.width as f32, self.height as f32);
        let (x, y) = (u - 0.5, v - 0.5);
        if x < -1.0 || y < -1.0 || x >= w || y >= h || p.alpha.is_empty() {
            return 0.0;
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        // рамка в 1 тексель: индексы всегда внутри буфера, за краем — нули
        let i = ((y0 + 1.0) as usize * p.w2) + (x0 + 1.0) as usize;
        let a00 = p.alpha[i] as f32;
        let a10 = p.alpha[i + 1] as f32;
        let a01 = p.alpha[i + p.w2] as f32;
        let a11 = p.alpha[i + p.w2 + 1] as f32;
        let top = a00 + (a10 - a00) * fx;
        let bottom = a01 + (a11 - a01) * fx;
        (top + (bottom - top) * fy) * (1.0 / 255.0)
    }

    /// Цвет в точке (u, v), 0..=1, билинейно с весом по прозрачности (тёмная кайма у края не
    /// появляется); белый, если отпечаток не цветной.
    #[inline]
    fn sample_color(&self, p: &StampPad, u: f32, v: f32) -> [f32; 3] {
        let Some(col) = &p.color else { return [1.0; 3] };
        let (w, h) = (self.width as f32, self.height as f32);
        if w <= 0.0 || h <= 0.0 {
            return [1.0; 3];
        }
        let (x, y) = (u - 0.5, v - 0.5);
        let nearest = || {
            let ix = x.clamp(0.0, w - 1.0) as usize;
            let iy = y.clamp(0.0, h - 1.0) as usize;
            self.color.as_ref().map_or([255; 3], |c| c[iy * self.width + ix])
        };
        if x < -1.0 || y < -1.0 || x >= w || y >= h {
            let v = nearest();
            return [v[0] as f32 / 255.0, v[1] as f32 / 255.0, v[2] as f32 / 255.0];
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let i = ((y0 + 1.0) as usize * p.w2) + (x0 + 1.0) as usize;
        // четыре текселя без цикла по массиву весов: тот же порядок слагаемых, что и раньше
        let w00 = (1.0 - fx) * (1.0 - fy);
        let w10 = fx * (1.0 - fy);
        let w01 = (1.0 - fx) * fy;
        let w11 = fx * fy;
        let a00 = p.alpha[i] as f32 * w00;
        let a10 = p.alpha[i + 1] as f32 * w10;
        let a01 = p.alpha[i + p.w2] as f32 * w01;
        let a11 = p.alpha[i + p.w2 + 1] as f32 * w11;
        let c00 = col[i];
        let c10 = col[i + 1];
        let c01 = col[i + p.w2];
        let c11 = col[i + p.w2 + 1];
        let mut acc = [0.0f32; 4];
        acc[0] = ((c00 >> 16) & 0xff) as f32 * a00;
        acc[1] = ((c00 >> 8) & 0xff) as f32 * a00;
        acc[2] = (c00 & 0xff) as f32 * a00;
        acc[3] = a00;
        acc[0] += ((c10 >> 16) & 0xff) as f32 * a10;
        acc[1] += ((c10 >> 8) & 0xff) as f32 * a10;
        acc[2] += (c10 & 0xff) as f32 * a10;
        acc[3] += a10;
        acc[0] += ((c01 >> 16) & 0xff) as f32 * a01;
        acc[1] += ((c01 >> 8) & 0xff) as f32 * a01;
        acc[2] += (c01 & 0xff) as f32 * a01;
        acc[3] += a01;
        acc[0] += ((c11 >> 16) & 0xff) as f32 * a11;
        acc[1] += ((c11 >> 8) & 0xff) as f32 * a11;
        acc[2] += (c11 & 0xff) as f32 * a11;
        acc[3] += a11;
        if acc[3] <= 0.0 {
            let v = nearest();
            return [v[0] as f32 / 255.0, v[1] as f32 / 255.0, v[2] as f32 / 255.0];
        }
        [acc[0] / acc[3] * (1.0 / 255.0), acc[1] / acc[3] * (1.0 / 255.0), acc[2] / acc[3] * (1.0 / 255.0)]
    }

    /// Круг 128×128 с краем по жёсткости (1 — резкий, 0 — мягкий от центра): для сплюснутой
    /// круглой кисти, у которой нет картинки.
    pub fn disc(hardness: f32) -> Self {
        let n = 128usize;
        let h = hardness.clamp(0.0, 1.0);
        let alpha = (0..n * n)
            .map(|i| {
                let (x, y) = ((i % n) as f32 + 0.5 - 64.0, (i / n) as f32 + 0.5 - 64.0);
                let d = (x * x + y * y).sqrt() / 64.0;
                // внутри h — полная краска, к краю — плавно (с запасом в 1 px на сглаживание)
                let edge = (1.0 - h).max(1.0 / 64.0);
                let t = ((1.0 - d) / edge).clamp(0.0, 1.0);
                (t * t * (3.0 - 2.0 * t) * 255.0 + 0.5) as u8
            })
            .collect();
        Self {
            width: n,
            height: n,
            alpha,
            color: None,
            pad: Arc::new(std::sync::OnceLock::new()),
            soft: Arc::new(std::sync::Mutex::new(None)),
            // край круга уже задан жёсткостью в альфе — второй раз не смягчаем
            softenable: false,
        }
    }

    /// Отпечаток из RGBA: у картинки с прозрачностью краска — непрозрачное, у непрозрачной —
    /// тёмное (чёрное на белом, как у кистей GIMP и Photoshop).
    pub fn from_rgba(w: usize, h: usize, rgba: &[u8]) -> Self {
        let px = rgba.as_chunks::<4>().0;
        let opaque = px.iter().all(|p| p[3] == 255);
        let alpha = px
            .iter()
            .map(|p| if opaque { 255 - ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8 } else { p[3] })
            .collect();
        Self::new(w, h, alpha, None)
    }

    /// Цветной отпечаток (ARGB) из RGBA: краска — прозрачность, цвет — свой у каждой точки.
    pub fn from_rgba_color(w: usize, h: usize, rgba: &[u8]) -> Self {
        let px = rgba.as_chunks::<4>().0;
        Self::new(
            w,
            h,
            px.iter().map(|p| p[3]).collect(),
            Some(px.iter().map(|p| [p[0], p[1], p[2]]).collect()),
        )
    }
}

impl Shape {
    fn opacity(&self) -> f32 {
        match self {
            Shape::Sai(_, o) | Shape::Binary(_, o) => *o,
            Shape::Stamp(..) => 1.0,
        }
    }
    fn outer(&self) -> f32 {
        match self {
            Shape::Sai(d, _) => d.outer(),
            Shape::Binary(r, _) => *r,
            // углы повёрнутого квадрата
            Shape::Stamp(s) => s.r * std::f32::consts::SQRT_2,
        }
    }
    /// Форма для маски штриха у самой жёсткой ступени от 20 px.
    fn mask(&self) -> Option<(f32, f32, f32)> {
        match self {
            Shape::Sai(d, _) => d.mask,
            Shape::Binary(..) | Shape::Stamp(..) => None,
        }
    }
    fn coverage(&self, dist: f32) -> f32 {
        match self {
            Shape::Sai(d, _) => d.coverage(dist),
            Shape::Binary(r, _) => (dist <= *r) as u8 as f32,
            // у картинки покрытие зависит не от расстояния: обход — весь квадрат, без «плоской» середины
            Shape::Stamp(..) => 1.0,
        }
    }

    /// Радиус на холсте, за которым покрытие строго нулевое (круг вписан в квадрат отпечатка);
    /// `None` — отсекать нельзя (не доказано, что край нулевой).
    fn clip_r(&self) -> Option<f32> {
        match self {
            Shape::Stamp(s) => Some(s.clip_r),
            _ => {
                let reach = self.outer() + 1.0;
                (self.coverage(reach - 1.0) <= 0.0).then_some(reach)
            }
        }
    }

    /// Покрытие точки со смещением (cx, cy) от центра отпечатка; `d2` — квадрат расстояния.
    fn coverage_at(&self, cx: f32, cy: f32, d2: f32) -> f32 {
        match self {
            Shape::Stamp(s) => {
                let (u, v) = s.uv(cx, cy);
                s.st.sample(s.st.pad(), u, v)
            }
            _ => self.coverage(d2.sqrt()),
        }
    }
    /// Цвет цветного отпечатка в точке со смещением (cx, cy) от центра; `None` — краска кисти.
    fn color_at(&self, cx: f32, cy: f32) -> Option<[f32; 3]> {
        match self {
            Shape::Stamp(s) if s.st.color.is_some() => {
                let (u, v) = s.uv(cx, cy);
                Some(s.st.sample_color(s.st.pad(), u, v))
            }
            _ => None,
        }
    }
    /// Радиус отпечатка-картинки на холсте (половина большей стороны); 0 — отпечаток не картинка.
    fn form_radius(&self) -> f32 {
        match self {
            Shape::Stamp(s) => s.r,
            _ => 0.0,
        }
    }
    /// Радиус отпечатка для масштаба узора (половина диаметра кисти).
    fn radius(&self) -> f32 {
        match self {
            Shape::Sai(d, _) => d.outer(),
            Shape::Binary(r, _) => *r,
            Shape::Stamp(s) => s.r,
        }
    }
    /// Квадрат радиуса, внутри которого покрытие постоянно (`coverage(0)`): там не нужны ни
    /// корень, ни степень — у большой кисти это почти весь отпечаток.
    fn flat_r2(&self) -> f32 {
        let r = match self {
            Shape::Sai(d, _) => d.inner_radius(),
            Shape::Binary(r, _) => *r,
            Shape::Stamp(..) => return -1.0,
        };
        // чуть меньше, чтобы округление квадрата не задело край
        let r = (r - 1e-3).max(0.0);
        r * r
    }
}
use crate::mix::{Mixer, Sample};
use crate::paper::PaperTexture;
use crate::tip_gpu;
use std::sync::Arc;
use crate::pixel::{Px, ONE};
use crate::tile::{index_of, key_of, ColorMap, Key, MaskMap, Tile, TILE};
use std::collections::{HashMap, HashSet};

/// Форма «пятно» и текстура кисти, как в SAI (docs/29-brush-form-texture.md). Обе текстуры
/// привязаны к холсту, а не к отпечатку.
#[derive(Clone, Debug)]
pub struct Grain {
    /// «渗化» — универсальное «пятно» (`blotmap/渗化`): текстура, сила 0..=1, масштаб %.
    /// Работает поверх любого отпечатка (круг, картинка из `tips`).
    pub blot: Option<(Arc<PaperTexture>, f32, u16)>,
    /// «杂色» — универсальное поле шума: текстура шума, сила 0..=1, масштаб %.
    /// Второй независимый порог той же формулы, что у «пятна».
    pub noise: Option<(Arc<PaperTexture>, f32, u16)>,
    /// Текстура кисти (`brushtex` или бумага слоя): текстура, сила 0..=1, масштаб %, поворот в градусах.
    pub texture: Option<(Arc<PaperTexture>, f32, u16, f32)>,
    /// Текстура — бумага слоя: значения берутся обратными (как в SAI).
    pub paper: bool,
    /// «Affect by MinDens»: сила текстуры зависит от размера и минимальной плотности.
    pub by_min_density: bool,
    /// «翻转浓淡»: значения полей `blotmap` и шума берутся обратными.
    pub blot_flip: bool,
    /// «翻转透明色的浓淡»: `true` — обычный порог (поле убирает покрытие под ноль),
    /// `false` — та же сила как градиент прозрачности: `покрытие ·= 1 - t`.
    pub blot_flip_alpha: bool,
    /// «锐化»: после порогов «пятна»/«шума» поднять контраст покрытия к 0/1.
    pub blot_sharpen: bool,
    /// «翻转浓淡» текстуры: значения `brushtex` берутся обратными.
    pub tex_flip: bool,
    /// Форма «щетина» (`bristle`); вместо «пятна».
    pub bristle: Option<Bristle>,
    /// Отпечаток-картинка; вместо круглого отпечатка.
    pub tip: Option<Tip>,
    /// Процедурное зерно C3 (颗粒): поле шума в координатах холста, работает со всеми
    /// формами отпечатка. `None` — зерно выключено.
    pub proc: Option<crate::grain::ProcGrain>,
}

/// Щетина, как форма вида 3 в SAI 2017: каждый
/// волосок — свой ряд отпечатков. Волосок смещён от точки штриха на (−y, x)·радиус кисти,
/// повёрнутое по направлению штриха (сглаживание — среднее по 16 последним поворотам, как в
/// SAI); диаметр волоска — 0,4·Hair Size·размер (при 50 — 0,2 размера, так ширина
/// полосы совпала с живой SAI: 47 px при размере 50).
#[derive(Clone, Debug)]
pub struct Bristle {
    pub hairs: Arc<Vec<(f32, f32)>>,
    /// Hair Size, 0..=1 (в SAI 0–100, по умолчанию 50).
    pub hair_size: f32,
    /// Hair Min — доля размера волоска при нулевом нажиме.
    pub hair_min: f32,
    /// Randomize, 0..=1 — разброс волосков в начале штриха.
    pub randomize: f32,
    /// Direction: 0 — None, 1 — Auto (по ходу штриха), 2 — Pen Direction (наклона пера у нас нет — как None).
    pub direction: u8,
}

/// Разлёт волосков относительно радиуса кисти.
const HAIR_SPREAD: f32 = 1.13;

/// Диаметр волоска: 0,2·Hair Size·размер (0,1 размера при 50 — как у живой SAI), с Hair Min по нажиму.
fn hair_diameter(b: &Bristle, diameter: f32, pressure: f32) -> f32 {
    (diameter * 0.2 * b.hair_size).max(diameter * 0.002).max(0.3) * (b.hair_min + (1.0 - b.hair_min) * pressure.clamp(0.0, 1.0))
}

/// Волоски этого штриха: смещения с разбросом и сглаженное направление.
struct Hairs {
    offsets: Vec<(f32, f32)>,
    angle: Option<f32>,
    turns: std::collections::VecDeque<f32>,
    prev: Option<(f32, f32)>,
}

/// Коэффициенты порога «пятна» по ступени жёсткости 0..=4 (таблицы образца).
const BLOT_B: [f64; 5] = [1.263157894736842, 2.0, 2.5714285714285716, 4.0, 6.0];
const BLOT_C: [f64; 5] = [0.15789473684210525, 0.2727272727272727, 0.42857142857142855, 0.5, 0.5];
const BLOT_D: [f64; 5] = [0.6666666666666666, 0.7272727272727273, 0.8888888888888888, 1.0, 1.3333333333333333];

/// Номер ступени жёсткости (0 — самая мягкая).
/// Радиальная рампа отпечатка-картинки под порогами «渗化»/«杂色». У круглого отпечатка ветка
/// «пятна» (`dab_make_node`) растягивает край от самого центра, и порогу есть что резать по всей
/// ширине; у картинки край твёрдый (альфа 1 внутри), поэтому к покрытию до порога домножаем
/// такую же рампу: 1 в центре, 0.45 на радиусе `r` отпечатка.
#[inline]
fn form_ramp(d2: f32, r: f32) -> f32 {
    if r <= 0.0 {
        return 1.0;
    }
    let q = (d2.sqrt() / r).min(1.0);
    (1.0 - 0.55 * q * q).max(0.0)
}

fn hardness_index(h: f32) -> usize {
    let mut best = 0;
    for (i, v) in crate::brush::HARDNESS_STEPS.iter().enumerate() {
        if (h - v).abs() < (h - crate::brush::HARDNESS_STEPS[best]).abs() {
            best = i;
        }
    }
    best
}

/// Плитка поля текстуры/пятна/шума: байты 64×64 и 128-битный отпечаток содержимого
/// (ключ видеопамятного кэша таких плиток).
#[derive(Clone)]
struct GrainTile {
    data: Arc<[u8]>,
    hash: u128,
}

fn tile_hash128(data: &[u8]) -> u128 {
    let mut a = 0xcbf2_9ce4_8422_2325u64;
    let mut b = 0x8422_2325_cbf2_9ce5u64;
    for &x in data {
        a ^= x as u64;
        a = a.wrapping_mul(0x100_0000_01b3);
        b = b.wrapping_mul(0x100_0000_01b3) ^ x as u64;
    }
    ((a as u128) << 64) | (b as u128)
}

/// Значения текстуры на плитках, которые задевает отпечаток.
#[derive(Clone)]
struct GrainTiles {
    tx0: i32,
    ty0: i32,
    nx: i32,
    tiles: Vec<Arc<GrainTile>>,
}

impl GrainTiles {
    #[inline]
    fn at(&self, x: i32, y: i32) -> u32 {
        // TILE = 64: деление/остаток — сдвиги и маска (для отрицательных тоже верно).
        let (tx, ty) = ((x >> 6) - self.tx0, (y >> 6) - self.ty0);
        let t = &self.tiles[(ty * self.nx + tx) as usize];
        t.data[(((y & 63) << 6) | (x & 63)) as usize] as u32
    }

    /// Байты поля одной плитки (64×64, построчно) — для векторного построчного прохода.
    /// `key` — ключ плитки холста (уже в плитках, не в точках).
    fn tile_bytes(&self, key: Key) -> Option<&[u8]> {
        let (tx, ty) = (key.0 - self.tx0, key.1 - self.ty0);
        if tx < 0 || ty < 0 || tx >= self.nx {
            return None;
        }
        self.tiles.get((ty * self.nx + tx) as usize).map(|t| &t.data[..])
    }

    /// Плитка холста `key` в виде, пригодном для видеокарты.
    fn gpu_tile(&self, key: Key) -> Option<tip_gpu::GrainTileGpu> {
        let (tx, ty) = (key.0 - self.tx0, key.1 - self.ty0);
        if tx < 0 || ty < 0 || tx >= self.nx || ty >= self.ny() {
            return None;
        }
        let t = self.tiles.get((ty * self.nx + tx) as usize)?;
        Some(tip_gpu::GrainTileGpu { data: t.data.clone(), hash: t.hash })
    }

    fn ny(&self) -> i32 {
        if self.nx <= 0 { 0 } else { self.tiles.len() as i32 / self.nx }
    }

    fn patch_gpu(&self) -> tip_gpu::GrainPatchGpu {
        tip_gpu::GrainPatchGpu {
            tx0: self.tx0,
            ty0: self.ty0,
            nx: self.nx,
            ny: self.ny(),
            tiles: self.tiles.iter().map(|t| tip_gpu::GrainTileGpu { data: t.data.clone(), hash: t.hash }).collect(),
        }
    }
}

/// Выпеченное поле зерна C3 на плитках, которые задевает отпечаток.
#[derive(Clone)]
struct ProcTiles {
    tx0: i32,
    ty0: i32,
    nx: i32,
    tiles: Vec<Arc<[u32]>>,
}

impl ProcTiles {
    /// Два `u32` выпеченного пикселя `(x, y)`: `lo = base | dn<<16`, `hi = cell`.
    #[inline]
    fn at(&self, x: i32, y: i32) -> [u32; 2] {
        let (tx, ty) = (x.div_euclid(TILE) - self.tx0, y.div_euclid(TILE) - self.ty0);
        let t = &self.tiles[(ty * self.nx + tx) as usize];
        let o = ((y.rem_euclid(TILE) * TILE + x.rem_euclid(TILE)) as usize) * 2;
        [t[o], t[o + 1]]
    }
}

/// Процедурное зерно отпечатка: развёрнутые параметры и прямоугольник плиток. Само поле
/// выпекается только при первом обращении с процессора: видеокарта печёт его своим
/// шейдером (`grain_ready`), и на GPU-пути CPU не должно тратить время на `bake_tile`.
#[derive(Clone)]
struct ProcField {
    r: crate::grain::ResolvedGrain,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    tiles: Arc<std::sync::OnceLock<ProcTiles>>,
}

impl ProcField {
    fn new(r: crate::grain::ResolvedGrain, x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { r, x0, y0, x1, y1, tiles: Arc::new(std::sync::OnceLock::new()) }
    }

    fn tiles(&self) -> &ProcTiles {
        self.tiles.get_or_init(|| proc_tiles_global(&self.r, self.x0, self.y0, self.x1, self.y1))
    }
}

/// Общий кэш выпеченных плиток процедурного поля C3. Поле зависит только от `field_key`
/// параметров зерна и ключа плитки, поэтому общий кэш между штрихами безопасен; при
/// переполнении (много разных размеров зерна) сбрасывается целиком.
fn proc_tiles_global(r: &crate::grain::ResolvedGrain, x0: i32, y0: i32, x1: i32, y1: i32) -> ProcTiles {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(u32, u32, i32, i32), Arc<[u32]>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let (fk0, fk1) = r.field_key();
    let (tx0, ty0, tx1, ty1) = (x0.div_euclid(TILE), y0.div_euclid(TILE), x1.div_euclid(TILE), y1.div_euclid(TILE));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let mut missing = Vec::new();
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            if !guard.contains_key(&(fk0, fk1, tx, ty)) {
                missing.push((tx, ty));
            }
        }
    }
    if !missing.is_empty() {
        if guard.len() >= 4096 {
            guard.clear();
        }
        let (scale, warp) = (r.noise_scale, r.warp_amplitude);
        // Последовательно: функция может вызываться из задачи пула (`par`), а вложенный
        // `collect` в том же пуле приводит к взаимной блокировке.
        for (tx, ty) in missing {
            let v = crate::grain::bake_tile(tx, ty, scale, warp);
            guard.insert((fk0, fk1, tx, ty), Arc::<[u32]>::from(v));
        }
    }
    let nx = tx1 - tx0 + 1;
    let mut tiles = Vec::with_capacity((nx * (ty1 - ty0 + 1)) as usize);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            tiles.push(guard[&(fk0, fk1, tx, ty)].clone());
        }
    }
    ProcTiles { tx0, ty0, nx, tiles }
}

/// Форма и текстура одного отпечатка.
#[derive(Clone)]
struct DabGrain {
    /// «渗化»: текстура и коэффициенты `покрытие = край·B - t·A - C`.
    blot: Option<(GrainTiles, [f32; 3])>,
    /// «杂色»: поле шума и те же коэффициенты порога.
    noise: Option<(GrainTiles, [f32; 3])>,
    /// Текстура: значения и сила в 1/256 (как `dab_make_node`: `(int)(сила·256)`).
    tex: Option<(GrainTiles, u32)>,
    /// Процедурное зерно C3: развёрнутые параметры отпечатка и выпеченное поле.
    proc: Option<ProcField>,
    /// Инвертировать значения формы/текстуры («翻转浓淡» в SAI 2).
    blot_flip: bool,
    /// «翻转透明色的浓淡»: `true` — порог убирает покрытие, `false` — добавляет.
    blot_flip_alpha: bool,
    /// «锐化»: поднять контраст покрытия после порогов.
    sharpen: bool,
    tex_flip: bool,
    /// Готовое описание полей для видеокарты (строится один раз при первом спросе).
    gpu: std::sync::OnceLock<Option<Arc<tip_gpu::TipGrainGpu>>>,
}

impl DabGrain {
    /// Есть ли хоть одна реально влияющая на покрытие составляющая зерна.
    fn has_effect(&self) -> bool {
        self.blot.is_some() || self.noise.is_some() || self.tex.is_some() || self.sharpen || self.proc.is_some()
    }

    /// Описание полей «пятна»/«шума»/текстуры для видеокарты (None — полей нет).
    fn gpu_grain(&self) -> Option<Arc<tip_gpu::TipGrainGpu>> {
        if !(self.blot.is_some() || self.noise.is_some() || self.tex.is_some() || self.sharpen) {
            return None;
        }
        self.gpu
            .get_or_init(|| {
                let mut flags = 0u32;
                if self.blot_flip {
                    flags |= 1;
                }
                if self.blot_flip_alpha {
                    flags |= 2;
                }
                if self.sharpen {
                    flags |= 4;
                }
                if self.tex_flip {
                    flags |= 8;
                }
                let blot_coeff = self.blot.as_ref().map(|(_, k)| *k).unwrap_or([0.0; 3]);
                let noise_coeff = self.noise.as_ref().map(|(_, k)| *k).unwrap_or([0.0; 3]);
                let tex_strength = self.tex.as_ref().map(|(_, s)| *s).unwrap_or(0);
                Some(Arc::new(tip_gpu::TipGrainGpu {
                    blot: self.blot.as_ref().map(|(t, _)| t.patch_gpu()),
                    noise: self.noise.as_ref().map(|(t, _)| t.patch_gpu()),
                    tex: self.tex.as_ref().map(|(t, _)| t.patch_gpu()),
                    blot_coeff,
                    noise_coeff,
                    tex_strength,
                    flags,
                }))
            })
            .clone()
    }

    /// Один порог «пятна»/«шума»: `покрытие = край·B ∓ t·A - C`. При `flip_alpha` (обычный вид)
    /// поле убирает покрытие порогом; без него («翻转透明色的浓淡») та же сила действует как
    /// градиент прозрачности: `покрытие ·= 1 - t`.
    #[inline]
    fn threshold(cov: f32, g: f32, [a, b, c]: [f32; 3], flip_alpha: bool) -> f32 {
        if flip_alpha {
            (cov * b - g * a - c).clamp(0.0, 1.0)
        } else {
            // без B: мягкая вуаль `1 - D·сила·g/255` (a = B·D·сила/255)
            cov * (1.0 - g * a / b).clamp(0.0, 1.0)
        }
    }

    /// Покрытие точки (x, y) по покрытию края `cov` (у «пятна»/«шума» — до порога).
    /// `ramp` — радиальная рампа отпечатка-картинки (см. [`form_ramp`]); у круга она не нужна:
    /// там мягкий край от центра строит сам отпечаток в ветке «пятна».
    fn apply(&self, cov: f32, x: i32, y: i32, ramp: f32) -> f32 {
        let mut cov = cov;
        if let Some(p) = &self.proc {
            cov = crate::grain::apply_grain(cov, p.tiles().at(x, y), &p.r);
        }
        let thresholds = self.blot.is_some() || self.noise.is_some();
        if thresholds && ramp != 1.0 {
            cov *= ramp;
        }
        // «渗化», затем «杂色» — два независимых порога одной формулы, каждый со своей силой.
        for pass in [&self.blot, &self.noise].into_iter().flatten() {
            let (t, k) = pass;
            let g = t.at(x, y);
            let g = if self.blot_flip { 255 - g } else { g };
            cov = Self::threshold(cov, g as f32, *k, self.blot_flip_alpha);
        }
        if self.sharpen {
            // «锐化»: линейный контраст ×2 вокруг 0.5 — частичные значения края уходят к 0/1
            cov = ((cov - 0.5) * 2.0 + 0.5).clamp(0.0, 1.0);
        }
        if let Some((t, s)) = &self.tex {
            // 0x4000 - ((t·257/2 + 1)/2), умножить на силу, вычесть с насыщением
            let g = t.at(x, y);
            let g = if self.tex_flip { 255 - g } else { g };
            let v = 0x4000 - ((((g * 257) >> 1) + 1) >> 1);
            let sub = ((v * s) >> 8).min(0xffff);
            let q = ((cov * 16384.0) as u32).saturating_sub(sub);
            cov = q as f32 * (1.0 / 16384.0);
        }
        cov
    }
}

/// Отпечаток обычной кисти, ждущий наложения в покрытие штриха (`flush_dabs`).
#[derive(Clone)]
struct Placed {
    p: InputPoint,
    shape: Shape,
    opacity: f32,
    cap: u32,
    x0: i32,
    x1: i32,
    y0: i32,
    y1: i32,
    /// Радиус, за которым покрытие нулевое: строки обходятся только внутри этого круга.
    clip: Option<f32>,
    flat_cov: f32,
    flat_r2: f32,
    flat_a: u32,
    grain: Option<DabGrain>,
    /// Номер группы наложения: отпечатки одной точки пера (с маской формы) накладываются
    /// вместе, между точками маска штриха успевает вырасти — группы идут по порядку.
    group: u32,
    /// Двойная кисть: вторая форма этого отпечатка (маска для покрытия первой).
    dual: Option<tip_gpu::DualDab>,
}

/// `floor` в i32 без вызова libm: на цели без SSE4.1 `f32::floor` — это вызов функции
/// (~15–25 нс), а в построчных циклах отпечатка он был на каждой строке и съедал больше,
/// чем сам проход по точкам. Здесь — усечение к нулю и поправка на единицу.
#[inline]
fn floor_i(v: f32) -> i32 {
    let t = v as i32;
    if (t as f32) > v {
        t - 1
    } else {
        t
    }
}

/// `ceil` в i32 без вызова libm (см. [`floor_i`]).
#[inline]
fn ceil_i(v: f32) -> i32 {
    let t = v as i32;
    if (t as f32) < v {
        t + 1
    } else {
        t
    }
}

/// Параметры строки для векторного прохода по табличному профилю (`Shape::Sai` без
/// `hard`/`blot`, без зерна). Значения ровно те же, что берёт `paint_row_scalar`.
struct ProfRow {
    px: f32,
    flat_r2: f32,
    flat_a: i32,
    inner: f32,
    edge: f32,
    outer: f32,
    /// `(n − 1) + 0.001` — как в `Dab::coverage`.
    k: f32,
    prof: *const f32,
    /// `n − 1` — предел индекса таблицы.
    pn: i32,
    opacity: f32,
    cap: i32,
    masked: bool,
}

/// Проход по отрезку строки без плоской середины (край отпечатка, мягкие кисти): 8 точек за шаг.
/// Покрытие — по таблице профиля (`vgatherdps`), ограничение маской штриха, плоские точки
/// (`d2 < flat_r2`) берут готовое `flat_a`, накопление — та же целая формула, что в
/// `paint_row_scalar`; порядок и округление всех f32-операций совпадают с ним.
/// Возвращает `(что-то изменилось, есть точки ниже потолка)`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn paint_row_prof_avx2(r: &ProfRow, dst: *mut u16, mptr: *const u16, n: usize, x_from: i32, cy: f32) -> (bool, bool) {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_ps();
    let zero_i = _mm256_setzero_si256();
    let one = _mm256_set1_epi32(ONE as i32);
    let half = _mm256_set1_epi32((ONE / 2) as i32);
    let capv = _mm256_set1_epi32(r.cap);
    let pxv = _mm256_set1_ps(r.px);
    let half_f = _mm256_set1_ps(0.5);
    let cy2 = _mm256_set1_ps(cy * cy);
    let flat_r2 = _mm256_set1_ps(r.flat_r2);
    let flat_a = _mm256_set1_epi32(r.flat_a);
    let inner = _mm256_set1_ps(r.inner);
    let edge = _mm256_set1_ps(r.edge);
    let outer = _mm256_set1_ps(r.outer);
    let kv = _mm256_set1_ps(r.k);
    let opv = _mm256_set1_ps(r.opacity);
    let one_f = _mm256_set1_ps(ONE as f32);
    let inv = _mm256_set1_ps(1.0 / 16384.0);
    let pn = _mm256_set1_epi32(r.pn);
    let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
    let mut ch = zero_i;
    let mut lt = zero_i;
    let mut i = 0usize;
    while i + 8 <= n {
        let xv = _mm256_add_ps(_mm256_cvtepi32_ps(_mm256_add_epi32(_mm256_set1_epi32(x_from + i as i32), lanes)), half_f);
        let cx = _mm256_sub_ps(xv, pxv);
        let d2 = _mm256_add_ps(_mm256_mul_ps(cx, cx), cy2);
        // покрытие: dist = √d²; u = max(min(dist, outer) − inner, 0); idx = (u·k)/edge; prof[idx]
        let dist = _mm256_sqrt_ps(d2);
        let u = _mm256_max_ps(_mm256_sub_ps(_mm256_min_ps(dist, outer), inner), zero);
        let t = _mm256_div_ps(_mm256_mul_ps(u, kv), edge);
        let idx = _mm256_cvttps_epi32(t);
        let idx = _mm256_min_epi32(_mm256_max_epi32(idx, zero_i), pn);
        let mut cov = _mm256_i32gather_ps::<4>(r.prof, idx);
        if r.masked {
            let m = if mptr.is_null() {
                zero
            } else {
                let raw = _mm_loadu_si128(mptr.add(i) as *const __m128i);
                _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepu16_epi32(raw)), inv)
            };
            cov = _mm256_min_ps(cov, m);
        }
        let is_flat = _mm256_castps_si256(_mm256_cmp_ps::<_CMP_LT_OQ>(d2, flat_r2));
        let anon = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(_mm256_mul_ps(cov, opv), one_f), half_f));
        let a = _mm256_blendv_epi8(anon, flat_a, is_flat);
        let old = _mm256_cvtepu16_epi32(_mm_loadu_si128(dst.add(i) as *const __m128i));
        let inc = _mm256_srli_epi32(_mm256_add_epi32(_mm256_mullo_epi32(_mm256_sub_epi32(one, old), a), half), 15);
        let lim = _mm256_max_epi32(capv, old);
        let sum = _mm256_min_epi32(_mm256_add_epi32(old, inc), lim);
        ch = _mm256_or_si256(ch, _mm256_cmpgt_epi32(sum, old));
        lt = _mm256_or_si256(lt, _mm256_cmpgt_epi32(capv, sum));
        let packed = _mm_packus_epi32(_mm256_castsi256_si128(sum), _mm256_extracti128_si256::<1>(sum));
        _mm_storeu_si128(dst.add(i) as *mut __m128i, packed);
        i += 8;
    }
    (_mm256_testz_si256(ch, ch) == 0, _mm256_testz_si256(lt, lt) == 0)
}

/// Параметры строки быстрого прохода «渗化» (AVX2) по плитке: форма отпечатка + один порог
/// «пятна» (без шума, текстуры и зерна C3). Значения и порядок f32-операций — как в `paint_row_scalar`.
struct BlotRow {
    px: f32,
    opacity: f32,
    cap: i32,
    ta: f32,
    tb: f32,
    tc: f32,
    flip: bool,
    flip_alpha: bool,
    sharpen: bool,
}

/// Отпечаток-картинка для быстрого прохода: отображение на холст и альфа с рамкой.
struct BlotStamp<'a> {
    alpha: &'a [u8],
    w: f32,
    h: f32,
    w2: usize,
    cos: f32,
    sin: f32,
    k: f32,
    ky: f32,
    hw: f32,
    hh: f32,
    ramp_r: f32,
}

/// Готовый быстрый проход по одной плитке: поле «пятна» этой плитки уже взято.
struct BlotFast<'a> {
    grain: &'a [u8],
    row: BlotRow,
    /// `(1/edge, выпуклость)` круглого отпечатка в ветке «пятна».
    round: Option<(f32, f32)>,
    stamp: Option<BlotStamp<'a>>,
}

/// Круглый отпечаток в ветке «пятна» + порог «渗化» за один векторный проход, 8 точек за шаг.
/// Побитово совпадает с `paint_row_scalar` (порядок f32-операций и целочисленное накопление те же).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn paint_row_blot_round_avx2(
    r: &BlotRow,
    inv_edge: f32,
    conv: f32,
    dst: *mut u16,
    grain: *const u8,
    n: usize,
    x_from: i32,
    cy: f32,
) -> (bool, bool) {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_ps();
    let zero_i = _mm256_setzero_si256();
    let one = _mm256_set1_epi32(ONE as i32);
    let half = _mm256_set1_epi32((ONE / 2) as i32);
    let capv = _mm256_set1_epi32(r.cap);
    let pxv = _mm256_set1_ps(r.px);
    let half_f = _mm256_set1_ps(0.5);
    let one_f = _mm256_set1_ps(1.0);
    let two = _mm256_set1_ps(2.0);
    let onei = _mm256_set1_ps(ONE as f32);
    let cy2 = _mm256_set1_ps(cy * cy);
    let inv_edge = _mm256_set1_ps(inv_edge);
    let conv = _mm256_set1_ps(conv);
    let opv = _mm256_set1_ps(r.opacity);
    let tb = _mm256_set1_ps(r.tb);
    let ta = _mm256_set1_ps(r.ta);
    let tc = _mm256_set1_ps(r.tc);
    let c255 = _mm256_set1_ps(255.0);
    let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
    let mut ch = zero_i;
    let mut nf = zero_i;
    // Шаг на 8 точек; в теле цикла два шага подряд — два независимых потока данных, чтобы
    // конвейер не простаивал на длинной цепочке sqrt → порог → накопление.
    macro_rules! step8 {
        ($off:expr) => {{
            let i = $off;
            let xv = _mm256_add_ps(_mm256_cvtepi32_ps(_mm256_add_epi32(_mm256_set1_epi32(x_from + i as i32), lanes)), half_f);
            let cx = _mm256_sub_ps(xv, pxv);
            let d2 = _mm256_add_ps(_mm256_mul_ps(cx, cx), cy2);
            // f = max(1 − d/edge, 0); cov = (f³ − f)·a + f
            let dist = _mm256_sqrt_ps(d2);
            let f = _mm256_max_ps(_mm256_sub_ps(one_f, _mm256_mul_ps(dist, inv_edge)), zero);
            let f2 = _mm256_mul_ps(f, f);
            let f3 = _mm256_mul_ps(f2, f);
            let mut cov = _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(f3, f), conv), f);
            // порог «пятна»: поле плитки (байты) → f32
            let gb = _mm256_cvtepu8_epi32(_mm_loadl_epi64(grain.add(i) as *const __m128i));
            let mut g = _mm256_cvtepi32_ps(gb);
            if r.flip {
                g = _mm256_sub_ps(c255, g);
            }
            if r.flip_alpha {
                cov = _mm256_sub_ps(_mm256_sub_ps(_mm256_mul_ps(cov, tb), _mm256_mul_ps(g, ta)), tc);
                cov = _mm256_min_ps(_mm256_max_ps(cov, zero), one_f);
            } else {
                let k = _mm256_sub_ps(one_f, _mm256_div_ps(_mm256_mul_ps(g, ta), tb));
                let k = _mm256_min_ps(_mm256_max_ps(k, zero), one_f);
                cov = _mm256_mul_ps(cov, k);
            }
            if r.sharpen {
                cov = _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(cov, half_f), two), half_f);
                cov = _mm256_min_ps(_mm256_max_ps(cov, zero), one_f);
            }
            // a = (max(cov, 0)·opacity·ONE + 0.5) как u32; накопление — та же целая формула
            let covp = _mm256_max_ps(cov, zero);
            let af = _mm256_add_ps(_mm256_mul_ps(_mm256_mul_ps(covp, opv), onei), half_f);
            let a = _mm256_cvttps_epi32(af);
            let old = _mm256_cvtepu16_epi32(_mm_loadu_si128(dst.add(i) as *const __m128i));
            let inc = _mm256_srli_epi32(_mm256_add_epi32(_mm256_mullo_epi32(_mm256_sub_epi32(one, old), a), half), 15);
            let lim = _mm256_max_epi32(capv, old);
            let sum = _mm256_min_epi32(_mm256_add_epi32(old, inc), lim);
            ch = _mm256_or_si256(ch, _mm256_cmpgt_epi32(sum, old));
            // ниже потолка и сумма всё ещё ниже потолка — (old < cap) && (sum < cap)
            let nfb = _mm256_and_si256(_mm256_cmpgt_epi32(capv, old), _mm256_cmpgt_epi32(capv, sum));
            nf = _mm256_or_si256(nf, nfb);
            let packed = _mm_packus_epi32(_mm256_castsi256_si128(sum), _mm256_extracti128_si256::<1>(sum));
            _mm_storeu_si128(dst.add(i) as *mut __m128i, packed);
        }};
    }
    let mut i = 0usize;
    while i + 16 <= n {
        step8!(i);
        step8!(i + 8);
        i += 16;
    }
    if i + 8 <= n {
        step8!(i);
    }
    (_mm256_testz_si256(ch, ch) == 0, _mm256_testz_si256(nf, nf) == 0)
}

/// Отпечаток-картинка + порог «渗化» за один векторный проход, 8 точек за шаг: билинейная
/// выборка (сбор двух пар текселей `vgatherdd`), радиальная рампа в центре, порог, накопление.
/// Побитово совпадает с `paint_row_scalar`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn paint_row_blot_stamp_avx2(
    r: &BlotRow,
    s: &BlotStamp,
    dst: *mut u16,
    grain: *const u8,
    n: usize,
    x_from: i32,
    cy: f32,
) -> (bool, bool) {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_ps();
    let zero_i = _mm256_setzero_si256();
    let one = _mm256_set1_epi32(ONE as i32);
    let half = _mm256_set1_epi32((ONE / 2) as i32);
    let capv = _mm256_set1_epi32(r.cap);
    let pxv = _mm256_set1_ps(r.px);
    let half_f = _mm256_set1_ps(0.5);
    let one_f = _mm256_set1_ps(1.0);
    let two = _mm256_set1_ps(2.0);
    let onei = _mm256_set1_ps(ONE as f32);
    let cy2 = _mm256_set1_ps(cy * cy);
    let cyf = _mm256_set1_ps(cy);
    let opv = _mm256_set1_ps(r.opacity);
    let tb = _mm256_set1_ps(r.tb);
    let ta = _mm256_set1_ps(r.ta);
    let tc = _mm256_set1_ps(r.tc);
    let c255 = _mm256_set1_ps(255.0);
    let cosv = _mm256_set1_ps(s.cos);
    let sinv = _mm256_set1_ps(s.sin);
    let kv = _mm256_set1_ps(s.k);
    let kyv = _mm256_set1_ps(s.ky);
    let hwv = _mm256_set1_ps(s.hw);
    let hhv = _mm256_set1_ps(s.hh);
    let wv = _mm256_set1_ps(s.w);
    let hv = _mm256_set1_ps(s.h);
    let minus_one = _mm256_set1_ps(-1.0);
    let sign = _mm256_set1_ps(-0.0);
    let inv255 = _mm256_set1_ps(1.0 / 255.0);
    let c055 = _mm256_set1_ps(0.55);
    let rrv = _mm256_set1_ps(s.ramp_r);
    let w2v = _mm256_set1_epi32(s.w2 as i32);
    let one_i = _mm256_set1_epi32(1);
    let ff = _mm256_set1_epi32(0xff);
    let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
    let mut ch = zero_i;
    let mut nf = zero_i;
    macro_rules! step8 {
        ($off:expr) => {{
            let i = $off;
            let xv = _mm256_add_ps(_mm256_cvtepi32_ps(_mm256_add_epi32(_mm256_set1_epi32(x_from + i as i32), lanes)), half_f);
            let cx = _mm256_sub_ps(xv, pxv);
            let d2 = _mm256_add_ps(_mm256_mul_ps(cx, cx), cy2);
            // u = (cx·cos + cy·sin)·k + hw; v = (−cx·sin + cy·cos)·ky + hh
            let negcx = _mm256_xor_ps(cx, sign);
            let u = _mm256_add_ps(_mm256_mul_ps(_mm256_add_ps(_mm256_mul_ps(cx, cosv), _mm256_mul_ps(cyf, sinv)), kv), hwv);
            let v = _mm256_add_ps(_mm256_mul_ps(_mm256_add_ps(_mm256_mul_ps(negcx, sinv), _mm256_mul_ps(cyf, cosv)), kyv), hhv);
            let xs = _mm256_sub_ps(u, half_f);
            let ys = _mm256_sub_ps(v, half_f);
            // за краем картинки покрытие 0 (как в Stamp::sample)
            let valid = _mm256_and_ps(
                _mm256_and_ps(_mm256_cmp_ps::<_CMP_GE_OQ>(xs, minus_one), _mm256_cmp_ps::<_CMP_GE_OQ>(ys, minus_one)),
                _mm256_and_ps(_mm256_cmp_ps::<_CMP_LT_OQ>(xs, wv), _mm256_cmp_ps::<_CMP_LT_OQ>(ys, hv)),
            );
            let valid_i = _mm256_castps_si256(valid);
            let x0f = _mm256_floor_ps(xs);
            let y0f = _mm256_floor_ps(ys);
            let fx = _mm256_sub_ps(xs, x0f);
            let fy = _mm256_sub_ps(ys, y0f);
            let x0i = _mm256_cvttps_epi32(x0f);
            let y0i = _mm256_cvttps_epi32(y0f);
            // i = (y0 + 1)·w2 + (x0 + 1); вне картинки индекс 0 — он в буфере заведомо есть
            let idx = _mm256_add_epi32(
                _mm256_mullo_epi32(_mm256_add_epi32(y0i, one_i), w2v),
                _mm256_add_epi32(x0i, one_i),
            );
            let idx = _mm256_and_si256(idx, valid_i);
            // Скалярные 32-битные чтения вместо `vgatherdd`: на Zen 2 сборка дорогая.
            let mut ix = [0i32; 8];
            _mm256_storeu_si256(ix.as_mut_ptr() as *mut __m256i, idx);
            let lp = s.alpha.as_ptr();
            let rd = |off: i32| -> i32 { std::ptr::read_unaligned(lp.add(off as usize) as *const i32) };
            let top4 = _mm256_setr_epi32(rd(ix[0]), rd(ix[1]), rd(ix[2]), rd(ix[3]), rd(ix[4]), rd(ix[5]), rd(ix[6]), rd(ix[7]));
            let w2i = s.w2 as i32;
            let bot4 = _mm256_setr_epi32(rd(ix[0] + w2i), rd(ix[1] + w2i), rd(ix[2] + w2i), rd(ix[3] + w2i), rd(ix[4] + w2i), rd(ix[5] + w2i), rd(ix[6] + w2i), rd(ix[7] + w2i));
            let a00 = _mm256_cvtepi32_ps(_mm256_and_si256(top4, ff));
            let a10 = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32(top4, 8), ff));
            let a01 = _mm256_cvtepi32_ps(_mm256_and_si256(bot4, ff));
            let a11 = _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32(bot4, 8), ff));
            let top = _mm256_add_ps(a00, _mm256_mul_ps(_mm256_sub_ps(a10, a00), fx));
            let bottom = _mm256_add_ps(a01, _mm256_mul_ps(_mm256_sub_ps(a11, a01), fx));
            let mut cov = _mm256_mul_ps(_mm256_add_ps(top, _mm256_mul_ps(_mm256_sub_ps(bottom, top), fy)), inv255);
            cov = _mm256_and_ps(cov, valid);
            // радиальная рампа отпечатка-картинки (form_ramp)
            if s.ramp_r > 0.0 {
                let dist = _mm256_sqrt_ps(d2);
                let q = _mm256_min_ps(_mm256_div_ps(dist, rrv), one_f);
                let rr = _mm256_max_ps(_mm256_sub_ps(one_f, _mm256_mul_ps(_mm256_mul_ps(c055, q), q)), zero);
                cov = _mm256_mul_ps(cov, rr);
            }
            // порог «пятна»: поле плитки (байты) → f32
            let gb = _mm256_cvtepu8_epi32(_mm_loadl_epi64(grain.add(i) as *const __m128i));
            let mut g = _mm256_cvtepi32_ps(gb);
            if r.flip {
                g = _mm256_sub_ps(c255, g);
            }
            if r.flip_alpha {
                cov = _mm256_sub_ps(_mm256_sub_ps(_mm256_mul_ps(cov, tb), _mm256_mul_ps(g, ta)), tc);
                cov = _mm256_min_ps(_mm256_max_ps(cov, zero), one_f);
            } else {
                let k = _mm256_sub_ps(one_f, _mm256_div_ps(_mm256_mul_ps(g, ta), tb));
                let k = _mm256_min_ps(_mm256_max_ps(k, zero), one_f);
                cov = _mm256_mul_ps(cov, k);
            }
            if r.sharpen {
                cov = _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(cov, half_f), two), half_f);
                cov = _mm256_min_ps(_mm256_max_ps(cov, zero), one_f);
            }
            let covp = _mm256_max_ps(cov, zero);
            let af = _mm256_add_ps(_mm256_mul_ps(_mm256_mul_ps(covp, opv), onei), half_f);
            let a = _mm256_cvttps_epi32(af);
            let old = _mm256_cvtepu16_epi32(_mm_loadu_si128(dst.add(i) as *const __m128i));
            let inc = _mm256_srli_epi32(_mm256_add_epi32(_mm256_mullo_epi32(_mm256_sub_epi32(one, old), a), half), 15);
            let lim = _mm256_max_epi32(capv, old);
            let sum = _mm256_min_epi32(_mm256_add_epi32(old, inc), lim);
            ch = _mm256_or_si256(ch, _mm256_cmpgt_epi32(sum, old));
            let nfb = _mm256_and_si256(_mm256_cmpgt_epi32(capv, old), _mm256_cmpgt_epi32(capv, sum));
            nf = _mm256_or_si256(nf, nfb);
            let packed = _mm_packus_epi32(_mm256_castsi256_si128(sum), _mm256_extracti128_si256::<1>(sum));
            _mm_storeu_si128(dst.add(i) as *mut __m128i, packed);
        }};
    }
    let mut i = 0usize;
    while i + 16 <= n {
        step8!(i);
        step8!(i + 8);
        i += 16;
    }
    if i + 8 <= n {
        step8!(i);
    }
    (_mm256_testz_si256(ch, ch) == 0, _mm256_testz_si256(nf, nf) == 0)
}

impl BlotFast<'_> {
    /// Векторный проход по `m` точкам (кратно 8) одной строки плитки.
    #[cfg(target_arch = "x86_64")]
    unsafe fn paint_avx2(&self, dst: &mut [u16], off: usize, m: usize, x_from: i32, cy: f32) -> (bool, bool) {
        let g = &self.grain[off..off + m];
        let dptr = dst.as_mut_ptr().add(off);
        if let Some((inv_edge, conv)) = self.round {
            paint_row_blot_round_avx2(&self.row, inv_edge, conv, dptr, g.as_ptr(), m, x_from, cy)
        } else if let Some(s) = &self.stamp {
            paint_row_blot_stamp_avx2(&self.row, s, dptr, g.as_ptr(), m, x_from, cy)
        } else {
            (false, false)
        }
    }
}

/// Плоский отрезок строки плитки: покрытие отпечатка в нём постоянно, поэтому
/// `old → min(old + ((ONE − old)·a + ONE/2)/ONE, cap)`. Возвращает
/// `(что-то изменилось, есть точки ниже потолка)`. Побитово совпадает с построчным проходом.
#[inline]
fn paint_flat_segment(dst: &mut [u16], flat_a: u32, cap: u32) -> (bool, bool) {
    #[cfg(target_arch = "x86_64")]
    {
        if dst.len() >= 16 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: поддержка avx2 проверена, срез длиной не меньше 16.
            return unsafe { paint_flat_avx2(dst.as_mut_ptr(), dst.len(), flat_a, cap) };
        }
    }
    let mut changed = false;
    let mut not_full = false;
    for v in dst.iter_mut() {
        let old = *v as u32;
        if old >= cap {
            continue;
        }
        let sum = (old + ((ONE - old) * flat_a + ONE / 2) / ONE).min(cap);
        if sum < cap {
            not_full = true;
        }
        if sum > old {
            *v = sum as u16;
            changed = true;
        }
    }
    (changed, not_full)
}

/// Векторный (AVX2) проход по плоскому отрезку: 16 точек за шаг, чистые целые.
/// Формула та же, что в `paint_flat_segment`: `(ONE − old)·a` — произведение ≤ 2^30,
/// поэтому хватает знакового `mullo_epi32`; `old > cap` не понижается (`lim = max(cap, old)`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn paint_flat_avx2(p: *mut u16, n: usize, flat_a: u32, cap: u32) -> (bool, bool) {
    use std::arch::x86_64::*;
    let one = _mm256_set1_epi32(ONE as i32);
    let a = _mm256_set1_epi32(flat_a as i32);
    let half = _mm256_set1_epi32((ONE / 2) as i32);
    let capv = _mm256_set1_epi32(cap as i32);
    let mut ch = _mm256_setzero_si256();
    let mut lt = _mm256_setzero_si256();
    let step = |old: __m256i| -> (__m256i, __m256i, __m256i) {
        let d = _mm256_sub_epi32(one, old);
        let prod = _mm256_add_epi32(_mm256_mullo_epi32(d, a), half);
        let inc = _mm256_srli_epi32(prod, 15);
        let lim = _mm256_max_epi32(capv, old);
        let sum = _mm256_min_epi32(_mm256_add_epi32(old, inc), lim);
        let gt = _mm256_cmpgt_epi32(sum, old);
        let l = _mm256_cmpgt_epi32(capv, sum);
        (sum, gt, l)
    };
    let mut i = 0usize;
    while i + 16 <= n {
        let raw = _mm256_loadu_si256(p.add(i) as *const __m256i);
        let lo = _mm256_cvtepu16_epi32(_mm256_castsi256_si128(raw));
        let hi = _mm256_cvtepu16_epi32(_mm256_extracti128_si256::<1>(raw));
        let (slo, g0, l0) = step(lo);
        let (shi, g1, l1) = step(hi);
        // packus работает внутри 128-битных половин: [lo0..3, hi0..3 | lo4..7, hi4..7]
        let packed = _mm256_packus_epi32(slo, shi);
        let packed = _mm256_permute4x64_epi64::<0xD8>(packed);
        _mm256_storeu_si256(p.add(i) as *mut __m256i, packed);
        ch = _mm256_or_si256(ch, _mm256_or_si256(g0, g1));
        lt = _mm256_or_si256(lt, _mm256_or_si256(l0, l1));
        i += 16;
    }
    let mut changed = _mm256_testz_si256(ch, ch) == 0;
    let mut not_full = _mm256_testz_si256(lt, lt) == 0;
    while i < n {
        let old = *p.add(i) as u32;
        if old < cap {
            let sum = (old + ((ONE - old) * flat_a + ONE / 2) / ONE).min(cap);
            if sum < cap {
                not_full = true;
            }
            if sum > old {
                *p.add(i) = sum as u16;
                changed = true;
            }
        }
        i += 1;
    }
    (changed, not_full)
}

impl Placed {
    fn new(p: InputPoint, shape: Shape, density: f32, grain: Option<DabGrain>, dual: Option<tip_gpu::DualDab>) -> Self {
        let opacity = shape.opacity();
        let cap = (density * ONE as f32 + 0.5) as u32;
        let reach = shape.outer() + 1.0;
        // За пределами круга `clip` покрытие нулевое — строки обходятся только внутри круга.
        let clip = shape.clip_r();
        let flat_cov = shape.coverage(0.0);
        // с формой или текстурой покрытие меняется от точки к точке
        let flat_r2 = match (&grain, shape.mask()) {
            (Some(_), _) => -1.0,
            // внутри жёсткой формы маска полная — там покрытие постоянно
            (None, Some((inner, _, _))) => {
                let r = (inner - 1e-3).max(0.0).min(shape.flat_r2().sqrt());
                r * r
            }
            (None, None) => shape.flat_r2(),
        };
        Self {
            grain,
            p,
            opacity,
            cap,
            x0: (p.x - reach).floor() as i32,
            x1: (p.x + reach).ceil() as i32,
            y0: (p.y - reach).floor() as i32,
            y1: (p.y + reach).ceil() as i32,
            clip,
            flat_cov,
            flat_r2,
            flat_a: (flat_cov * opacity * ONE as f32 + 0.5) as u32,
            shape,
            group: 0,
            dual,
        }
    }

    /// Включена ли у зерна этого отпечатка хоть одна реальная составляющая — только тогда
    /// её стоит считать на видеокарте (пустой `DabGrain` не должен уводить круг на GPU).
    fn grain_has_effect(&self) -> bool {
        self.grain.as_ref().is_some_and(|g| g.has_effect())
    }

    fn is_plain_analytic(&self) -> bool {
        !self.grain_has_effect() && matches!(self.shape, Shape::Sai(..) | Shape::Binary(..))
    }

    /// Отпечаток для видеокарты: картинка (в том числе с зерном C3, «пятном», «шумом»,
    /// текстурой и «锐化»), либо аналитический круг/двоичное перо, если у них есть зерно,
    /// которое CPU считает заметно медленнее (или включён ручной флаг круга).
    fn gpu_dab(&self) -> Option<tip_gpu::TipDab> {
        let grain_effect = self.grain_has_effect();
        // Все формы поддерживаются видеокартой: аналитические круги и «двоичное» перо
        // рисуются тем же шейдером, что и раньше только при включённом флаге.
        let _ = grain_effect;
        let shape_ok = true;
        let analytic = match &self.shape {
            Shape::Sai(d, _) => {
                let (kind, convex, profile) = d.analytic_edge();
                tip_gpu::AnalyticDab {
                    kind,
                    x: self.p.x,
                    y: self.p.y,
                    inner: d.inner,
                    edge: d.edge,
                    outer: d.outer(),
                    convex,
                    opacity: self.opacity,
                    profile,
                    masked: d.mask.is_some(),
                    group: self.group,
                }
            }
            Shape::Binary(r, opacity) => {
                tip_gpu::AnalyticDab {
                    kind: 4,
                    x: self.p.x,
                    y: self.p.y,
                    inner: 0.0,
                    edge: 0.0,
                    outer: *r,
                    convex: 0.0,
                    opacity: *opacity,
                    profile: &[],
                    masked: false,
                    group: self.group,
                }
            }
            Shape::Stamp(s) => {
                if s.st.color.is_some() {
                    return None;
                }
                let proc = self.grain.as_ref().and_then(|g| g.proc.as_ref().map(|p| p.r));
                let gpu_grain = self.grain.as_ref().and_then(|g| g.gpu_grain());
                return Some(tip_gpu::TipDab {
                    stamp: s.st.clone(),
                    analytic: None,
                    x: self.p.x,
                    y: self.p.y,
                    r: s.r,
                    cos: s.cos,
                    sin: s.sin,
                    ratio: s.ratio,
                    opacity: self.opacity,
                    cap: self.cap,
                    clip_r: s.clip_r,
                    x0: self.x0,
                    y0: self.y0,
                    x1: self.x1,
                    y1: self.y1,
                    grain: proc,
                    gpu_grain,
                    paint: None,
                    dual: self.dual.clone(),
                });
            }
        };
        let proc = self.grain.as_ref().and_then(|g| g.proc.as_ref().map(|p| p.r));
        let gpu_grain = self.grain.as_ref().and_then(|g| g.gpu_grain());
        Some(tip_gpu::TipDab {
            stamp: tip_gpu::empty_stamp(),
            analytic: Some(analytic),
            x: self.p.x,
            y: self.p.y,
            r: 0.0,
            cos: 1.0,
            sin: 0.0,
            ratio: 1.0,
            opacity: self.opacity,
            cap: self.cap,
            clip_r: 0.0,
            x0: self.x0,
            y0: self.y0,
            x1: self.x1,
            y1: self.y1,
            grain: proc,
            gpu_grain,
            paint: None,
            dual: self.dual.clone(),
        })
    }

    /// Накладывает отпечаток на одну плитку покрытия (создаёт её при первом попадании).
    /// Возвращает `true`, если покрытие в плитке действительно изменилось.
    fn paint_tile(&self, key: Key, tile: &mut Option<Tile<u16>>, mask: Option<&Tile<u16>>) -> bool {
        self.paint_tile_full(key, tile, mask).0
    }

    /// То же, но сообщает ещё и «плитка набрана до потолка целиком»: отпечаток накрыл её
    /// полностью и ни одна точка не осталась ниже потолка — повторять по ней перебор незачем.
    fn paint_tile_full(&self, key: Key, tile: &mut Option<Tile<u16>>, mask: Option<&Tile<u16>>) -> (bool, bool) {
        let masked = self.shape.mask().is_some();
        let (tx, ty) = key;
        let (ya, yb) = ((ty * TILE).max(self.y0), (ty * TILE + TILE - 1).min(self.y1));
        let (xa, xb) = ((tx * TILE).max(self.x0), (tx * TILE + TILE - 1).min(self.x1));
        // отпечаток накрывает плитку целиком — только тогда она может стать «набранной»
        let full = ya == ty * TILE && yb == ty * TILE + TILE - 1 && xa == tx * TILE && xb == tx * TILE + TILE - 1;
        if ya > yb || xa > xb {
            return (false, false);
        }
        // Дальше работаем с материализованной плиткой (без `Option` на каждой точке); если
        // отпечаток её так и не задел — вернём `None`, как было.
        let was_none = tile.is_none();
        if was_none {
            *tile = Some(Tile::filled(0));
        }
        self.paint_tile_full_impl(key, tile, mask, masked, ya, yb, xa, xb, full, was_none)
    }

    /// Внутренняя часть [`Self::paint_tile_full`]: плитка уже материализована.
    #[allow(clippy::too_many_arguments)]
    fn paint_tile_full_impl(
        &self,
        key: Key,
        tile: &mut Option<Tile<u16>>,
        mask: Option<&Tile<u16>>,
        masked: bool,
        ya: i32,
        yb: i32,
        xa: i32,
        xb: i32,
        mut full: bool,
        was_none: bool,
    ) -> (bool, bool) {
        let p = self.p;
        let (tx, ty) = key;
        let cap = self.cap;
        let flat_r2 = self.flat_r2;
        let flat_ok = self.flat_cov > 0.0 && flat_r2 > 0.0;
        // Векторный проход по краю возможен для табличного профиля без зерна и при непустой
        // плоской середине (`flat_cov > 0`): тогда плоские точки берут готовое `flat_a`.
        let prof: Option<ProfRow> = if self.grain.is_none() && self.flat_cov > 0.0 {
            match &self.shape {
                Shape::Sai(d, _) => d.table_profile().map(|pr| ProfRow {
                    px: p.x,
                    flat_r2,
                    flat_a: self.flat_a as i32,
                    inner: d.inner,
                    edge: d.edge,
                    outer: d.outer(),
                    k: (pr.len() - 1) as f32 + 0.001,
                    prof: pr.as_ptr(),
                    pn: (pr.len() - 1) as i32,
                    opacity: self.opacity,
                    cap: cap as i32,
                    masked,
                }),
                _ => None,
            }
        } else {
            None
        };
        // Быстрый путь «渗化» (AVX2): форма (круг-пятно или картинка) + один порог «пятна»
        // одним векторным проходом по строке. Маска штриха, «杂色», текстура и зерно C3 —
        // обычный скалярный проход.
        #[cfg(target_arch = "x86_64")]
        let blot_fast = self.blot_fast(key, masked);
        let Some(t) = tile.as_mut() else { return (false, false) };
        let dst = &mut t.0;
        let mut changed = false;
        // Плитка целиком внутри плоского круга (и, значит, внутри круга отсечения): покрытие
        // постоянно во всех 4096 точках — один целочисленный проход по всей плите без
        // построчных корней и границ. Это большая часть плиток крупного отпечатка.
        if full && flat_ok {
            let cxa = (xa as f32 + 0.5 - p.x).abs();
            let cxb = (xb as f32 + 0.5 - p.x).abs();
            let cya = (ya as f32 + 0.5 - p.y).abs();
            let cyb = (yb as f32 + 0.5 - p.y).abs();
            let cx = cxa.max(cxb);
            let cyy = cya.max(cyb);
            if cx * cx + cyy * cyy < flat_r2 {
                let (ch, nf) = paint_flat_segment(&mut dst[0..(TILE * TILE) as usize], self.flat_a, cap);
                if was_none && !ch {
                    *tile = None;
                }
                return (ch, full && !nf);
            }
        }
        for y in ya..=yb {
            let cy = y as f32 + 0.5 - p.y;
            let (mut ra, mut rb) = (xa, xb);
            if let Some(cr) = self.clip {
                let w2 = cr * cr - cy * cy;
                if w2 < 0.0 {
                    full = false;
                    continue;
                }
                let w = w2.sqrt() + 1.0;
                ra = ra.max(floor_i(p.x - 0.5 - w));
                rb = rb.min(ceil_i(p.x - 0.5 + w));
                full &= ra <= xa && rb >= xb;
            }
            if ra > rb {
                continue;
            }
            let row = (y - ty * TILE) * TILE - tx * TILE;
            #[cfg(target_arch = "x86_64")]
            if let Some(bf) = &blot_fast {
                let n = (rb - ra + 1) as usize;
                if n >= 8 {
                    let m = n & !7;
                    let off = (row + ra) as usize;
                    // SAFETY: avx2 проверен в `blot_fast`; `ra..=rb` и `row` внутри плитки,
                    // поле `bf.grain` — вся плитка 64×64.
                    let (ch, nf) = unsafe { bf.paint_avx2(dst, off, m, ra, cy) };
                    changed |= ch;
                    if nf {
                        full = false;
                    }
                    if m == n {
                        continue;
                    }
                    self.paint_row_scalar(dst, mask, masked, row, ra + m as i32, rb, cy, y, &mut full, &mut changed);
                    continue;
                }
            }
            // Плоский внутренний отрезок строки: там `d2 < flat_r2` заведомо (запас 1 px на
            // округление), покрытие постоянно — целочисленный цикл без корня и ветвей.
            let (mut f0, mut f1) = (ra, ra - 1);
            if flat_ok {
                let s2 = flat_r2 - cy * cy;
                if s2 > 0.0 {
                    let s = s2.sqrt() - 1.0;
                    if s > 0.0 {
                        let a0 = ceil_i(p.x - 0.5 - s).max(ra);
                        let a1 = floor_i(p.x - 0.5 + s).min(rb);
                        if a0 <= a1 {
                            f0 = a0;
                            f1 = a1;
                        }
                    }
                }
            }
            if ra < f0 {
                self.paint_span(prof.as_ref(), dst, mask, masked, row, ra, f0 - 1, cy, y, &mut full, &mut changed);
            }
            if f0 <= f1 {
                let i0 = (row + f0) as usize;
                let n = (f1 - f0 + 1) as usize;
                let (ch, nf) = paint_flat_segment(&mut dst[i0..i0 + n], self.flat_a, cap);
                changed |= ch;
                if nf {
                    full = false;
                }
            }
            let tail = (f1 + 1).max(ra);
            if tail <= rb {
                self.paint_span(prof.as_ref(), dst, mask, masked, row, tail, rb, cy, y, &mut full, &mut changed);
            }
        }
        if was_none && !changed {
            *tile = None;
        }
        (changed, full)
    }

    /// Готовит быстрый векторный проход «渗化» для плитки `key`, если сочетание формы и зерна
    /// ему соответствует: без маски штриха, без «杂色»/текстуры/зерна C3; форма — круг в ветке
    /// «пятна» или картинка (не цветная).
    #[cfg(target_arch = "x86_64")]
    fn blot_fast(&self, key: Key, masked: bool) -> Option<BlotFast<'_>> {
        #[cfg(test)]
        if FORCE_SCALAR_BLOT.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        if masked || !std::arch::is_x86_feature_detected!("avx2") {
            return None;
        }
        let dg = self.grain.as_ref()?;
        if dg.noise.is_some() || dg.tex.is_some() || dg.proc.is_some() {
            return None;
        }
        let (tiles, k) = dg.blot.as_ref()?;
        let grain = tiles.tile_bytes(key)?;
        if grain.len() != (TILE * TILE) as usize {
            return None;
        }
        let row = BlotRow {
            px: self.p.x,
            opacity: self.opacity,
            cap: self.cap as i32,
            ta: k[0],
            tb: k[1],
            tc: k[2],
            flip: dg.blot_flip,
            flip_alpha: dg.blot_flip_alpha,
            sharpen: dg.sharpen,
        };
        match &self.shape {
            Shape::Sai(d, _) => {
                if d.has_hard_edge() {
                    return None;
                }
                let conv = d.blot_amount()?;
                Some(BlotFast { grain, row, round: Some((1.0 / d.edge, conv)), stamp: None })
            }
            Shape::Stamp(s) => {
                if s.st.color.is_some() {
                    return None;
                }
                let pad = s.st.pad();
                if pad.alpha.is_empty() {
                    return None;
                }
                Some(BlotFast {
                    grain,
                    row,
                    round: None,
                    stamp: Some(BlotStamp {
                        alpha: pad.alpha.as_slice(),
                        w: s.st.width as f32,
                        h: s.st.height as f32,
                        w2: pad.w2,
                        cos: s.cos,
                        sin: s.sin,
                        k: s.k,
                        ky: s.ky,
                        hw: s.hw,
                        hh: s.hh,
                        ramp_r: s.r,
                    }),
                })
            }
            _ => None,
        }
    }

    /// Отрезок строки: сначала векторная часть (кратно 8 точкам, если есть `ProfRow` и AVX2),
    /// остаток — обычным построчным проходом.
    #[allow(clippy::too_many_arguments)]
    fn paint_span(
        &self,
        prof: Option<&ProfRow>,
        dst: &mut [u16],
        mask: Option<&Tile<u16>>,
        masked: bool,
        row: i32,
        x_from: i32,
        x_to: i32,
        cy: f32,
        y: i32,
        full: &mut bool,
        changed: &mut bool,
    ) {
        let mut x = x_from;
        #[cfg(target_arch = "x86_64")]
        if prof.is_some() {
            let n = (x_to - x_from + 1) as usize;
            if n >= 8 && std::arch::is_x86_feature_detected!("avx2") {
                let pr = prof.unwrap();
                let m = n & !7;
                let off = (row + x_from) as usize;
                let mptr = match mask {
                    Some(t) => t.0[off..].as_ptr(),
                    None => std::ptr::null(),
                };
                // SAFETY: avx2 проверен; off + m ≤ TILE*TILE (отрезок внутри плитки).
                let (ch, nf) = unsafe { paint_row_prof_avx2(pr, dst[off..].as_mut_ptr(), mptr, m, x_from, cy) };
                *changed |= ch;
                if nf {
                    *full = false;
                }
                x += m as i32;
            }
        }
        let _ = prof;
        if x <= x_to {
            // Хвост короче восьми точек тоже считаем векторно: копируем его в буфер на 8 точек
            // (лишние — со значением 65535, для которого сумма не меняется и флаг «не полон»
            // не поднимается), прогоняем тот же проход и возвращаем посчитанные точки.
            #[cfg(target_arch = "x86_64")]
            if let Some(pr) = prof {
                if std::arch::is_x86_feature_detected!("avx2") {
                    let r = (x_to - x + 1) as usize;
                    if r > 0 && r < 8 {
                        let off = (row + x) as usize;
                        let mut tmp = [u16::MAX; 8];
                        tmp[..r].copy_from_slice(&dst[off..off + r]);
                        let mut mt = [0u16; 8];
                        let mp = match mask {
                            Some(t) => {
                                mt[..r].copy_from_slice(&t.0[off..off + r]);
                                mt.as_ptr()
                            }
                            None => std::ptr::null(),
                        };
                        // SAFETY: avx2 проверен; tmp/mt — по 8 элементов, off + r внутри плитки.
                        let (ch, nf) = unsafe { paint_row_prof_avx2(pr, tmp.as_mut_ptr(), mp, 8, x, cy) };
                        dst[off..off + r].copy_from_slice(&tmp[..r]);
                        *changed |= ch;
                        if nf {
                            *full = false;
                        }
                        return;
                    }
                }
            }
            self.paint_row_scalar(dst, mask, masked, row, x, x_to, cy, y, full, changed);
        }
    }

    /// Обычный (краевой / с маской / с зерном) проход по отрезку строки плитки.
    #[allow(clippy::too_many_arguments)]
    fn paint_row_scalar(
        &self,
        dst: &mut [u16],
        mask: Option<&Tile<u16>>,
        masked: bool,
        row: i32,
        x_from: i32,
        x_to: i32,
        cy: f32,
        y: i32,
        full: &mut bool,
        changed: &mut bool,
    ) {
        let p = self.p;
        for x in x_from..=x_to {
            let i = (row + x) as usize;
            let old = dst[i] as u32;
            if old >= self.cap {
                continue; // уже набрано до плотности этого отпечатка — не изменится
            }
            // Центр пикселя — в (x + 0.5, y + 0.5).
            let cx = x as f32 + 0.5 - p.x;
            let d2 = cx * cx + cy * cy;
            let a = if d2 < self.flat_r2 {
                if self.flat_cov <= 0.0 {
                    *full = false;
                    continue;
                }
                self.flat_a
            } else {
                let mut cov = self.shape.coverage_at(cx, cy, d2);
                if masked {
                    // не больше маски штриха (в 1/16384)
                    let m = mask.map_or(0, |t| t.0[i]) as f32 / 16384.0;
                    cov = cov.min(m);
                }
                if let Some(g) = &self.grain {
                    let fr = self.shape.form_radius();
                    cov = g.apply(cov, x, y, if fr > 0.0 { form_ramp(d2, fr) } else { 1.0 });
                }
                if cov <= 0.0 {
                    *full = false;
                    continue;
                }
                (cov * self.opacity * ONE as f32 + 0.5) as u32
            };
            // Наложение «поверх», но не выше плотности этого отпечатка и не ниже уже набранного.
            let sum = (old + ((ONE - old) * a + ONE / 2) / ONE).min(self.cap);
            if sum < self.cap {
                *full = false;
            }
            if sum > old {
                dst[i] = sum as u16;
                *changed = true;
            }
        }
    }

    /// Накладывает отпечаток на карту `stroke.a` по формуле C3 V1:
    /// `a = prev + (ceiling - prev) * (coverage * flow)`, `ceiling` — плотность отпечатка,
    /// `flow = 1` (как у кисти C3 по умолчанию). Это отдельная карта от `mask`: у C3 потолок
    /// краски и поток отпечатка раздельные, поэтому при неполной плотности/нажиме альфа растёт
    /// плавнее и не перескакивает к 1.
    fn paint_wet_tile(&self, key: Key, tile: &mut Option<Tile<u16>>, mask: Option<&Tile<u16>>) -> bool {
        self.paint_wet_tile_full(key, tile, mask).0
    }

    /// То же, но сообщает ещё и «плитка набрана до потолка»: если отпечаток накрыл её целиком
    /// и ни одна точка не осталась ниже потолка, повторять по ней перебор больше не нужно.
    fn paint_wet_tile_full(&self, key: Key, tile: &mut Option<Tile<u16>>, mask: Option<&Tile<u16>>) -> (bool, bool) {
        let masked = self.shape.mask().is_some();
        let p = self.p;
        let (tx, ty) = key;
        let (ya, yb) = ((ty * TILE).max(self.y0), (ty * TILE + TILE - 1).min(self.y1));
        let (xa, xb) = ((tx * TILE).max(self.x0), (tx * TILE + TILE - 1).min(self.x1));
        // отпечаток накрывает плитку целиком — только тогда она может стать «набранной»
        let mut full = ya == ty * TILE && yb == ty * TILE + TILE - 1 && xa == tx * TILE && xb == tx * TILE + TILE - 1;
        let mut changed = false;
        for y in ya..=yb {
            let cy = y as f32 + 0.5 - p.y;
            let (mut ra, mut rb) = (xa, xb);
            if let Some(cr) = self.clip {
                let w2 = cr * cr - cy * cy;
                if w2 < 0.0 {
                    full = false;
                    continue;
                }
                let w = w2.sqrt() + 1.0;
                ra = ra.max((p.x - 0.5 - w).floor() as i32);
                rb = rb.min((p.x - 0.5 + w).ceil() as i32);
                full &= ra <= xa && rb >= xb;
            }
            let row = (y - ty * TILE) * TILE - tx * TILE;
            for x in ra..=rb {
                let i = (row + x) as usize;
                let old = tile.as_ref().map_or(0, |t| t.0[i] as u32);
                if old >= self.cap {
                    continue;
                }
                let cx = x as f32 + 0.5 - p.x;
                let d2 = cx * cx + cy * cy;
                let a = if d2 < self.flat_r2 {
                    if self.flat_cov <= 0.0 {
                        full = false;
                        continue;
                    }
                    ONE
                } else {
                    let mut cov = self.shape.coverage_at(cx, cy, d2);
                    if masked {
                        let m = mask.map_or(0, |t| t.0[(row + x) as usize]) as f32 / 16384.0;
                        cov = cov.min(m);
                    }
                    if let Some(g) = &self.grain {
                        let fr = self.shape.form_radius();
                        cov = g.apply(cov, x, y, if fr > 0.0 { form_ramp(d2, fr) } else { 1.0 });
                    }
                    if cov <= 0.0 {
                        full = false;
                        continue;
                    }
                    (cov * ONE as f32 + 0.5) as u32
                };
                // C3: прирост только в оставшийся до потолка запас, а не (1 - old) на весь диапазон
                let grow = (((self.cap - old) as u64 * a as u64 + ONE as u64 / 2) / ONE as u64) as u32;
                let nv = (old + grow).min(self.cap);
                if nv > old {
                    tile.get_or_insert_with(|| Tile::filled(0)).0[i] = nv as u16;
                    changed = true;
                }
                if nv < self.cap {
                    full = false;
                }
            }
        }
        (changed, full)
    }
}

/// Отпечаток смешивающей кисти, ждущий своей пачки.
struct Pending {
    x: f32,
    y: f32,
    pressure: f32,
    shape: Shape,
    grain: Option<DabGrain>,
    /// Своя краска отпечатка (кисть-разброс с цветом у каждой формы), с предумножением.
    color: Option<[f64; 4]>,
    /// Непрозрачность этого отпечатка в смешивающем штрихе. У `Sai` она уже в `Shape`, а у
    /// картинки решается как у круглого отпечатка того же диаметра и шага — тогда шаг и диаметр
    /// дают ту же плотность, что у круглой кисти, и отпечатки не липнут пачкой в одно пятно.
    opacity: f32,
    /// Щетина ставит много мелких отпечатков волосков: их выгоднее считать на видеокарте
    /// даже при малом радиусе, иначе вся пачка уходит на CPU.
    force_gpu: bool,
    /// Двойная кисть: вторая форма отпечатка (маска покрытия).
    dual: Option<tip_gpu::DualDab>,
}

impl Pending {
    /// Отпечаток для видеокарты — те же условия, что и у `Placed::gpu_dab`.
    fn gpu_dab(&self) -> Option<tip_gpu::TipDab> {
        // Мелкие аналитические отпечатки CPU считает быстрее, чем успевает окупиться
        // видеопамятный путь (накладные расходы на обмен с GPU заметнее выигрыша).
        if matches!(self.shape, Shape::Sai(..) | Shape::Binary(..))
            && self.shape.outer() < 300.0
            && !self.force_gpu
            && self.grain.is_none()
            && self.color.is_none()
            && self.dual.is_none()
        {
            return None;
        }
        let reach = self.shape.outer() + 1.0;
        let (x0, y0, x1, y1) = (
            (self.x - reach).floor() as i32,
            (self.y - reach).floor() as i32,
            (self.x + reach).ceil() as i32,
            (self.y + reach).ceil() as i32,
        );
        // Зерно (пятно/шум/текстура/резкость/процедурное/щетина) теперь общее для обоих
        // путей: видеокарта выпекает его теми же шейдерами, что и у обычного штриха.
        let proc = self.grain.as_ref().and_then(|g| g.proc.as_ref().map(|p| p.r));
        let gpu_grain = self.grain.as_ref().and_then(|g| g.gpu_grain());
        let paint = self.color.map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32]);
        let analytic = match &self.shape {
            Shape::Sai(d, opacity) => {
                let (kind, convex, profile) = d.analytic_edge();
                tip_gpu::AnalyticDab {
                    kind,
                    x: self.x,
                    y: self.y,
                    inner: d.inner,
                    edge: d.edge,
                    outer: d.outer(),
                    convex,
                    opacity: *opacity,
                    profile,
                    masked: d.mask.is_some(),
                    group: 0,
                }
            }
            Shape::Binary(r, opacity) => tip_gpu::AnalyticDab {
                kind: 4,
                x: self.x,
                y: self.y,
                inner: 0.0,
                edge: 0.0,
                outer: *r,
                convex: 0.0,
                opacity: *opacity,
                profile: &[],
                masked: false,
                group: 0,
            },
            Shape::Stamp(s) => {
                // Цветной кончик — это отдельная текстура цвета на пиксель: пока CPU.
                if s.st.color.is_some() {
                    return None;
                }
                return Some(tip_gpu::TipDab {
                    stamp: s.st.clone(),
                    analytic: None,
                    x: self.x,
                    y: self.y,
                    r: s.r,
                    cos: s.cos,
                    sin: s.sin,
                    ratio: s.ratio,
                    opacity: self.opacity,
                    cap: ONE,
                    clip_r: s.clip_r,
                    x0,
                    y0,
                    x1,
                    y1,
                    grain: proc,
                    gpu_grain,
                    paint,
                    dual: self.dual.clone(),
                });
            }
        };
        Some(tip_gpu::TipDab {
            stamp: tip_gpu::empty_stamp(),
            analytic: Some(analytic),
            x: self.x,
            y: self.y,
            r: 0.0,
            cos: 1.0,
            sin: 0.0,
            ratio: 1.0,
            opacity: self.opacity,
            cap: ONE,
            clip_r: 0.0,
            x0,
            y0,
            x1,
            y1,
            grain: proc,
            gpu_grain,
            paint,
            dual: self.dual.clone(),
        })
    }
}


#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputPoint {
    pub x: f32,
    pub y: f32,
    /// Давление пера 0..=1.
    pub pressure: f32,
}

pub struct Stroke {
    pub params: BrushParams,
    pub mask: MaskMap,
    /// Узор, взятый пипеткой с холста (режим «Узор»): отпечатки кладут цвет и альфу образца
    /// вместо сплошного цвета кисти.
    pub pattern: Option<ColorPattern>,
    /// Центр, с которого начат узор этого штриха, и его диаметр в точках холста.
    pattern_origin: Option<(f32, f32, f32)>,
    /// Двойная кисть: вторая форма маскирует покрытие первой.
    dual: Option<crate::dual::DualParams>,
    /// Симметрия: отпечатки повторяются отражёнными (по умолчанию выключена).
    pub mirror: Mirror,
    last: Option<InputPoint>,
    /// Двоичное перо: последняя поставленная точка (в координатах «−0,5»), как поле +0x1c0 SAI.
    bin_prev: Option<(f64, f64)>,
    /// Щетина: волоски штриха.
    hairs: Option<Hairs>,
    /// Путь, пройденный после последнего отпечатка.
    carry: f32,
    /// Пройденный путь для независимого шага второй кисти (`DualBrush::spacing`).
    dual_walk: f32,
    dual_last: Option<(f32, f32)>,
    /// Диаметр последнего поставленного отпечатка после динамики: шаг следующих отпечатков
    /// меряется по нему, а не по номинальному размеру кисти.
    size_now: f32,
    pub dab_count: usize,
    /// Плитки, изменённые с прошлого вызова [`Stroke::take_touched`].
    touched: HashSet<Key>,
    /// Смешивающая кисть: отпечатки, ещё не нарисованные, и краска на кисти.
    pending: Vec<Pending>,
    /// Отпечатки обычной кисти, ещё не наложенные в покрытие.
    queued: Vec<Placed>,
    mixer: Option<Mixer>,
    /// Растушёвка: запас под отпечатком (сторона `2r+1`, с предумножением) и прошлая точка.
    smudge: Option<SmudgeState>,
    /// «小p» (PhotoCraft mix v1): запас переносимой краски и рабочие буферы.
    xiaop: Option<XiaopState>,
    /// Форма «пятно» и текстура кисти.
    grain: Option<Grain>,
    /// Значения текстур по плиткам холста: «渗化», текстура и «杂色».
    grain_cache: [HashMap<Key, Arc<GrainTile>>; 3],
    /// Акварель: уменьшенная копия слоя по плиткам ((уровень, плитка) → её точки уровня), пока
    /// плитка не изменилась. Уровень — в ключе: размер кисти меняется с нажимом, а с ним и уровень.
    level_cache: HashMap<(u32, Key), Box<[[f64; 4]]>>,
    /// Самая жёсткая ступень от 20 px: максимум «жёстких» форм отпечатков (0..=16384).
    hard_mask: MaskMap,
    /// Отпечатки обычной кисти, чью «жёсткую» форму ещё надо положить в `hard_mask`.
    /// Кладутся пачкой в начале `flush_dabs` (параллельно по плиткам): по одному отпечатку
    /// на потоке интерфейса это ~1,5 мс на отпечаток у большой кисти.
    pending_mask: Vec<MaskDab>,
    /// Счётчик групп наложения: растёт на каждый `flush`/точку пера с маской формы.
    flush_gen: u32,
    /// Плитки `mask`, набранные до потолка отпечатка целиком: следующий отпечаток их не изменит,
    /// и перебирать 4096 точек на каждый отпечаток незачем (большая кисть задевает сотни плиток,
    /// а внутренние набираются за первые отпечатки).
    mask_full: HashMap<Key, u16>,
    /// Альфа краски смешивающих кистей (0..=16384): `stroke.a` из C3, считаем на `emit`, потому
    /// что `paint_mixed` кладёт краску мимо `Stroke::mask`.
    wet_cov: MaskMap,
    /// Плитки `wet_cov`, уже набранные до потолка этой плотности: отпечаток их не меняет, и
    /// перебирать 4096 точек на каждый отпечаток незачем (большая кисть задевает сотни плиток,
    /// а набираются они за первые два-три отпечатка).
    wet_full: HashMap<Key, u16>,
    /// Краска пачки до «влажного края»: живой предпросмотр нельзя накладывать на уже
    /// подкрашенную плитку (край копился бы кадр за кадром), поэтому край каждый кадр
    /// считается заново от этой копии.
    pigment: HashMap<Key, Tile<Px>>,
    /// «Влажный край» уже пересобран на отпускании пера (повторно не трогаем).
    wet_done: bool,
    /// Направление последнего отрезка штриха, радианы (для отпечатка «по направлению»).
    heading: Option<f32>,
    /// Динамика кисти (`dynamics.rs`): связи «вход → кривая → выход».
    pub dynamics: Vec<crate::dynamics::Dynamic>,
    /// Своя динамика из плагина (вызывается на каждый отпечаток).
    pub dyn_hook: Option<crate::dynamics::DynHook>,
    /// Положение пера для динамики: наклон 0..1, направление наклона (радианы), поворот (доля
    /// оборота). Ставит программа перед точками (`set_pen`).
    pub pen: [f32; 3],
    /// Путь от начала штриха до текущего отпечатка, px; скорость — путь за событие ввода.
    travel: f32,
    at: f32,
    speed: f32,
    /// В мазке есть отпечаток с маской формы: такие кладутся по одной (маска формы
    /// зависит от уже накопленного покрытия).
    masked_dabs: bool,
    /// Зерно случайностей мазка (кисть-разброс): у каждого мазка своё.
    pub seed: u64,
    /// Кисть-разброс с цветом у каждой формы: основной и фоновый цвета.
    pub shape_colors: Option<([u8; 3], [u8; 3])>,
    /// Большая пачка смешивающей кисти, разложенная на части с бюджетом кадра: укладка краски и
    /// «влажный край» дорисовываются следующими вызовами `paint_mixed` (см. [`MixPartial`]).
    mix_partial: Option<MixPartial>,
    /// Покрытие `stroke.a` новых отпечатков, пока предыдущая пачка ещё дорисовывается. Пока перо
    /// не поднято, кромка пачки считается по покрытию на момент её создания — иначе покрытие
    /// «из будущего» сдвигало бы кромку задним числом.
    cov_queue: Vec<Placed>,
    /// Размер холста (ширина, высота), если известен: плитки вне холста не держим в видеопамяти.
    bounds: Option<(i32, i32)>,
    /// Смешивающий штрих целиком в видеопамяти (если ускоритель поддерживает).
    vram: Option<VramStroke>,
    /// Отпечатки, чьё покрытие штриха отложено в видеопамять (для отката на CPU).
    gpu_mask_pending: Vec<Placed>,
    gpu_mask_sent: usize,
    mask_deferred: bool,
    /// Отпечатки, чьё `wet_cov` отложено в видеопамять (для отката на CPU).
    gpu_wet_pending: Vec<Placed>,
    gpu_wet_sent: usize,
    gpu_wet_active: bool,
    /// Обычный (несмешивающий, без влажного края) штрих целиком в видеопамяти: покрытие
    /// копится в `cov` без возврата на процессор, показ идёт из `view`.
    plain: Option<PlainVram>,
    /// Этот штрих уже откатился с видеопамяти на процессор — второй раз не пробуем.
    plain_disabled: bool,
    /// Влажный штрих сейчас показывает `view` из видеопамяти без возврата плиток на CPU.
    wet_preview: bool,
    /// Смешивающий штрих без влажного края показывает готовую краску прямо из
    /// видеопамяти (`paint`), не выгружая плитки на CPU каждый кадр.
    mixed_live: bool,
    /// Фактические границы отпечатков (в координатах плитки 0..63) в видеопамятном
    /// предпросмотре: по ним во время штриха расширяются только реально задетые соседи.
    live_bbox: HashMap<Key, [i32; 4]>,
}

/// Состояние обычного штриха в видеопамяти.
struct PlainVram {
    uploaded: HashSet<Key>,
    viewed: HashSet<Key>,
    dabs_sent: usize,
    hard_sent: usize,
}

/// Состояние видеопамятного смешивающего штриха на стороне процессора.
struct VramStroke {
    /// Плитки, уже залитые в слябы (краска и основа на момент до штриха).
    uploaded: HashSet<Key>,
    /// Все плитки, которые есть в слотах видеопамяти (включая окно запаса «小p»).
    slotted: HashSet<Key>,
    /// Плитки, в слябе `view` у которых лежит актуальный показ с влажным краем.
    viewed: HashSet<Key>,
    /// Вид плитки до штриха на момент заливки (для `originals` при первом попадании).
    base_tiles: HashMap<Key, Option<Tile<Px>>>,
    /// Плитки `wet_cov`, изменившиеся после последней заливки в видеопамять.
    cov_dirty: Vec<Key>,
    cov_dirty_set: HashSet<Key>,
    /// Уменьшенная копия слоя для «акварели» на видеокарте: клетки незагруженных плиток (Q20).
    /// Загруженные плитки шейдер пересчитывает сам, поэтому кэш живёт до конца штриха.
    blur_cache: HashMap<(u32, Key), Box<[u32]>>,
    /// Радиус окна запаса «小p», для которого уже залито окно (`None` — ещё не было).
    xiaop_r: Option<i32>,
    /// Ключи плиток отложенных залпов (для одного общего ожидания GPU в конце кадра).
    pending_keys: Vec<Vec<Key>>,
}

static T_PREP_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_PAINT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_POST_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_MASK_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_ABS_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_DABS_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static JOB_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FLUSH_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DABS_SUM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PX_FLAT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PX_SCALAR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ROW_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_PNT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PAIRS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Только для тестов: заставить «渗化» считать обычным скалярным путём (эталон сверки AVX2).
#[cfg(test)]
static FORCE_SCALAR_BLOT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static T_GRAIN_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_PTS_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_FLUSH_ALL_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static T_SHAPE_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn split_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PAINT_FLUSH_SPLIT").is_some())
}

impl Drop for Stroke {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering as O;
        if split_on() {
            let f = |a: &std::sync::atomic::AtomicU64| a.load(O::Relaxed) as f64 / 1e6;
            eprintln!(
                "FLUSH_SPLIT: flushes {} dabs {} | pts {:.1} shape {:.1} flushall {:.1} | prep {:.1} paint {:.1} post {:.1} grain {:.1} ms | jobs {} mask {:.1} dabs {:.1} ms | flat_px {} scalar_px {} rows {} | absorb {:.1} pnt {:.1} pairs {}",
                FLUSH_N.load(O::Relaxed), DABS_SUM.load(O::Relaxed), f(&T_PTS_NS), f(&T_SHAPE_NS), f(&T_FLUSH_ALL_NS), f(&T_PREP_NS), f(&T_PAINT_NS), f(&T_POST_NS), f(&T_GRAIN_NS), JOB_N.load(O::Relaxed), f(&T_MASK_NS), f(&T_DABS_NS),
                PX_FLAT.load(O::Relaxed), PX_SCALAR.load(O::Relaxed), ROW_N.load(O::Relaxed), f(&T_ABS_NS), f(&T_PNT_NS), PAIRS.load(O::Relaxed)
            );
        }
        if self.vram.is_some() {
            if let Some(g) = crate::tip_gpu::get() {
                g.vram_end();
            }
        }
    }
}

/// Исход попытки видеопамятного пути.
enum VramResult {
    Done(Vec<Key>),
    /// Не вышло (непригодная пачка или сбой) — состояние сведено обратно на процессор.
    Fallback(Vec<Key>),
}

/// Пачка смешивающей кисти, которую не успели дорисовать за бюджет кадра. Плитки внутри одной
/// пачки независимы (краска каждой считается по своим отпечаткам), поэтому пауза между частями
/// не меняет ни одного пикселя — меняется только распределение работы по кадрам.
struct MixPartial {
    batch: Vec<Pending>,
    paint: [f64; 4],
    marker: Option<[f64; 3]>,
    /// Плитки пачки: после укладки их краска (без кромки) ложится в `pigment`.
    keys: Vec<Key>,
    /// Что ещё не уложено.
    lay_todo: Vec<Key>,
    /// Что ещё не получило кромку.
    preview_todo: Vec<Key>,
    /// Краска уложена (для пачки «только размытие» — сразу).
    lay_done: bool,
    /// Краска без кромки сохранена в `pigment`.
    saved: bool,
    /// Сколько плиток можно уложить/подкрасить за один вызов (`None` — пачка целиком).
    slice: Option<usize>,
}

impl Stroke {
    pub fn new(mut params: BrushParams) -> Self {
        // Разделы с переключателем: выключенный не участвует в штрихе, но его значения
        // остаются в настройках кисти (их хранит сама кисть, а не штрих).
        if params.scatter.is_some_and(|s| !s.on) {
            params.scatter = None;
        }
        if params.wet.is_some_and(|w| !w.active()) {
            params.wet = None;
        }
        if params.mix.is_some_and(|m| !m.on) {
            params.mix = None;
        }
        Self {
            params,
            bounds: None,
            gpu_mask_pending: Vec::new(),
            gpu_mask_sent: 0,
            mask_deferred: false,
            gpu_wet_pending: Vec::new(),
            gpu_wet_sent: 0,
            gpu_wet_active: true,
            plain: None,
            plain_disabled: false,
            wet_preview: false,
            mixed_live: false,
            live_bbox: HashMap::new(),
            mask: MaskMap::new(),
            last: None,
            bin_prev: None,
            hairs: None,
            carry: 0.0,
            dual_walk: 0.0,
            dual_last: None,
            size_now: params.size.max(0.05),
            dab_count: 0,
            touched: HashSet::new(),
            pending: Vec::new(),
            queued: Vec::new(),
            mixer: None,
            smudge: None,
            xiaop: None,
            grain: None,
            grain_cache: Default::default(),
            level_cache: HashMap::new(),
            hard_mask: MaskMap::new(),
            pending_mask: Vec::new(),
            flush_gen: 0,
            mask_full: HashMap::new(),
            wet_cov: MaskMap::new(),
            wet_full: HashMap::new(),
            pigment: HashMap::new(),
            wet_done: false,
            heading: None,
            dynamics: Vec::new(),
            dyn_hook: None,
            pen: [0.0; 3],
            travel: 0.0,
            at: 0.0,
            speed: 0.0,
            masked_dabs: false,
            pattern: None,
            pattern_origin: None,
            dual: None,
            mirror: Mirror::default(),
            seed: 0,
            shape_colors: None,
            mix_partial: None,
            cov_queue: Vec::new(),
            vram: None,
        }
    }

    /// Форма «пятно» и текстура кисти для этого штриха.
    pub fn set_grain(&mut self, grain: Option<Grain>) {
        self.grain = grain.filter(|g| {
            g.blot.is_some() || g.noise.is_some() || g.texture.is_some() || g.bristle.is_some() || g.tip.is_some() || g.proc.is_some() || g.blot_sharpen
        });
        self.hairs = None;
        self.grain_cache = Default::default();
    }

    /// Включить узор, снятый с холста (None — сплошной цвет кисти).
    pub fn set_pattern(&mut self, pattern: Option<ColorPattern>) {
        self.pattern = pattern;
        self.pattern_origin = None;
    }

    /// Включить вторую кисть (двойная кисть). `None` — обычная одиночная кисть.
    pub fn set_dual(&mut self, dual: Option<crate::dual::DualParams>) {
        self.dual = dual.filter(|d| d.is_active());
    }

    /// Передать узор (или его отсутствие) на видеокарту перед GPU-проходом.
    fn sync_gpu_pattern(&self, gpu: &dyn crate::tip_gpu::TipGpu) {
        match self.pattern.as_ref().filter(|_| self.pattern_paints()) {
            Some(p) => {
                let (ox, oy, dia) = self.pattern_origin.unwrap_or_else(|| {
                    let q = self.last.unwrap_or(InputPoint { x: 0.0, y: 0.0, pressure: 1.0 });
                    (q.x, q.y, self.params.size.max(1.0))
                });
                gpu.set_pattern(Some(p), [ox, oy], dia.max(1.0));
            }
            None => gpu.set_pattern(None, [0.0, 0.0], 1.0),
        }
    }

    /// Нужен ли отпечатку порог «пятна»/«шума»: тогда круглый отпечаток берёт мягкий край
    /// (`dab_make_node`, ветка «пятна») — порог режет именно его.
    fn blot_on(&self) -> bool {
        self.grain.as_ref().is_some_and(|g| g.blot.is_some() || g.noise.is_some())
    }

    /// Плитки текстуры `which` (0 — «渗化», 1 — текстура, 2 — «杂色») под прямоугольником
    /// отпечатка. `angle` — поворот текстуры кисти в градусах (у полей порога его не бывает).
    fn grain_tiles(&mut self, which: usize, angle: f32, x0: i32, y0: i32, x1: i32, y1: i32) -> Option<GrainTiles> {
        let g = self.grain.as_ref()?;
        let (tex, scale) = match which {
            0 => {
                let (t, _, s) = g.blot.as_ref()?;
                (t, s)
            }
            1 => {
                let (t, _, s, _) = g.texture.as_ref()?;
                (t, s)
            }
            _ => {
                let (t, _, s) = g.noise.as_ref()?;
                (t, s)
            }
        };
        let angle = if which == 1 { angle } else { 0.0 };
        let invert = which == 1 && g.paper;
        let (tx0, ty0, tx1, ty1) = (x0.div_euclid(TILE), y0.div_euclid(TILE), x1.div_euclid(TILE), y1.div_euclid(TILE));
        let make = |tx: i32, ty: i32| -> Arc<GrainTile> {
            let mut v = if angle.abs() > 0.01 {
                crate::paper::sample_rot(tex, *scale, angle, tx * TILE, ty * TILE, TILE as usize, TILE as usize)
            } else {
                crate::paper::sample(tex, *scale, tx * TILE, ty * TILE, TILE as usize, TILE as usize)
            };
            if invert {
                // бумага слоя: каждые 4 байта как одно 32-битное число с обратным знаком
                for c in v.as_chunks_mut::<4>().0 {
                    *c = u32::from_le_bytes(*c).wrapping_neg().to_le_bytes();
                }
            }
            let hash = tile_hash128(&v);
            Arc::new(GrainTile { data: v.into(), hash })
        };
        // Недостающие плитки считаем параллельно: выборка одной плитки ~12 мкс,
        // а большой отпечаток задевает десятки новых плиток за отпечаток.
        let mut missing = Vec::new();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                if !self.grain_cache[which].contains_key(&(tx, ty)) {
                    missing.push((tx, ty));
                }
            }
        }
        if !missing.is_empty() {
            let made = if missing.len() >= 2 {
                crate::par::collect(missing.len(), |i| {
                    let (tx, ty) = missing[i];
                    (tx, ty, make(tx, ty))
                })
            } else {
                let (tx, ty) = missing[0];
                vec![(tx, ty, make(tx, ty))]
            };
            for (tx, ty, v) in made {
                self.grain_cache[which].insert((tx, ty), v);
            }
        }
        let nx = tx1 - tx0 + 1;
        let mut tiles = Vec::with_capacity((nx * (ty1 - ty0 + 1)) as usize);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                tiles.push(self.grain_cache[which][&(tx, ty)].clone());
            }
        }
        Some(GrainTiles { tx0, ty0, nx, tiles })
    }

    /// Форма и текстура отпечатка в точке `p` диаметром `diameter`.
    fn dab_grain(&mut self, p: InputPoint, diameter: f32, reach: f32) -> Option<DabGrain> {
        if !split_on() {
            return self.dab_grain_inner(p, diameter, reach);
        }
        let t0 = std::time::Instant::now();
        let r = self.dab_grain_inner(p, diameter, reach);
        T_GRAIN_NS.fetch_add(t0.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        r
    }

    fn dab_grain_inner(&mut self, p: InputPoint, diameter: f32, reach: f32) -> Option<DabGrain> {
        let g = self.grain.clone()?;
        let (x0, x1) = ((p.x - reach).floor() as i32, (p.x + reach).ceil() as i32);
        let (y0, y1) = ((p.y - reach).floor() as i32, (p.y + reach).ceil() as i32);
        let blot_field = |which: usize, st: &mut Self, present: bool| -> Option<(GrainTiles, [f32; 3])> {
            if !present {
                return None;
            }
            // коэффициенты порога те же, что у «пятна» SAI: зависят от ступени жёсткости кисти
            let h = hardness_index(st.params.hardness);
            let (b, c) = (BLOT_B[h], BLOT_C[h]);
            let strength = match which {
                0 => g.blot.as_ref()?.1,
                _ => g.noise.as_ref()?.1,
            };
            let a = b * BLOT_D[h] * strength as f64 / 255.0;
            Some((st.grain_tiles(which, 0.0, x0, y0, x1, y1)?, [a as f32, b as f32, c as f32]))
        };
        let blot = blot_field(0, self, g.blot.is_some());
        let noise = blot_field(2, self, g.noise.is_some());
        let tex = match &g.texture {
            Some((_, strength, _, angle)) => {
                // как в SAI
                let mut s = *strength as f64;
                if g.by_min_density {
                    let p = if self.params.density_by_pressure { p.pressure.clamp(0.0, 1.0) } else { 1.0 };
                    let q = 1.0 - p as f64;
                    s *= (self.params.min_density as f64 * 32.0 * q * q + 1.0) * (diameter as f64).clamp(1.0, 5.0) * 0.2;
                }
                let s = ((s.min(255.0) * 256.0) as i64 as u32) & 0xffff;
                Some((self.grain_tiles(1, *angle, x0, y0, x1, y1)?, s))
            }
            None => None,
        };
        let proc = if let Some(pg) = &g.proc {
            // Разброс потока — по номеру отпечатка; у одного отпечатка все его отражения
            // получают свой номер (`dab_count` уже увеличен в `emit`) и свой случай.
            let unit = crate::dynamics::hash01(self.dab_count as u64 * 4 + 3);
            let r = pg.resolve(p.pressure, self.heading.unwrap_or(0.0), self.pen, unit);
            if r.active() {
                Some(ProcField::new(r, x0, y0, x1, y1))
            } else {
                None
            }
        } else {
            None
        };
        Some(DabGrain {
            blot,
            noise,
            tex,
            proc,
            blot_flip: g.blot_flip,
            blot_flip_alpha: g.blot_flip_alpha,
            sharpen: g.blot_sharpen,
            tex_flip: g.tex_flip,
            gpu: std::sync::OnceLock::new(),
        })
    }

    /// Краска смешивается с холстом: штрих рисуется прямо в слой ([`Stroke::paint_mixed`]).
    pub fn is_mixing(&self) -> bool {
        // Узор без видеокарты (или с цветными формами) идёт через CPU-ветку `paint_mixed`,
        // где отпечатки кладутся в `pending`; на GPU обычный узорный мазок — не смешивающий.
        let cpu_pattern = self.pattern_paints() && (crate::tip_gpu::get().is_none() || self.colored_shapes());
        (self.params.mix.is_some() || self.colored_shapes() || cpu_pattern) && !self.params.erase
    }

    /// Смешивающий штрих можно вести пачкой точек за кадр: fused GPU-путь не зависит
    /// от поточечного сброса, а остальные условия совпадают с его ветвью.
    fn grain_blocks_fused(&self) -> bool {
        self.grain.as_ref().is_some_and(|g| {
            g.blot.is_some() || g.noise.is_some() || g.texture.is_some() || g.proc.is_some() || g.blot_sharpen
        })
    }

    fn mix_gpu_path(&self) -> bool {
        let Some(mix) = self.params.mix else { return false };
        self.is_mixing()
            && !self.wet_active()
            && self.params.wet.filter(|w| w.active()).is_none()
            && !mix.blur
            && !mix.blur_only
            && !mix.smudge
            && mix.mode != crate::mix::MixMode::Xiaop
            && !self.grain_blocks_fused()
            && Self::vram_enabled()
            && crate::tip_gpu::get().is_some()
            && self.vram.as_ref().map_or(true, |v| v.viewed.is_empty())
    }


    /// «Влажный край» включён и даёт эффект для этого штриха (C3: ластик и перо эффектов — нет).
    pub fn wet_active(&self) -> bool {
        let wet = self.params.wet.filter(|w| w.active());
        wet.is_some() && !self.params.erase && self.params.effect.is_none() && !self.params.mix.is_some_and(|m| m.marker)
    }

    /// Покрытие силуэта мазка в плитке — для предпросмотра «влажного края» на видеокарте.
    /// C3 V1 берёт `stroke.a` — накопленную альфу краски (с потолком плотности и потоком
    /// отпечатка), а не геометрическое покрытие.
    fn wet_map(&self) -> &MaskMap {
        &self.wet_cov
    }

    pub fn wet_cov_tile(&self, key: Key) -> Option<&Tile<u16>> {
        self.wet_map().tiles.get(&key)
    }

    /// Вся карта покрытия мазка — окно соседей C3 V1 берётся по ней (`read_rect`).
    pub fn wet_cov(&self) -> &MaskMap {
        self.wet_map()
    }

    /// Плитки, у которых уже есть покрытие силуэта мазка.
    pub fn wet_cov_keys(&self) -> impl Iterator<Item = &Key> {
        self.wet_map().tiles.keys()
    }

    /// Кисть-разброс кладёт каждую форму своим цветом; цветной отпечаток — своими цветами.
    fn colored_shapes(&self) -> bool {
        self.jitter_shapes() || self.colored_tip()
    }

    /// Отпечатки кладут узор с холста: любая красящая кисть (не ластик, не перо эффектов).
    fn pattern_paints(&self) -> bool {
        self.pattern.is_some()
            && !self.params.erase
            && self.params.effect.is_none()
            && !self.params.mix.as_ref().is_some_and(|m| m.smudge || m.blur_only)
    }

    /// Кисть-разброс с цветом у каждой формы.
    fn jitter_shapes(&self) -> bool {
        self.shape_colors.is_some() && self.params.scatter.is_some_and(|s| s.each_shape && s.has_color_jitter())
    }

    /// Отпечаток-картинка в цвете (без смешивания с холстом и не у ластика).
    fn colored_tip(&self) -> bool {
        self.params.mix.is_none()
            && !self.params.binary
            && self.grain.as_ref().and_then(|g| g.tip.as_ref()).is_some_and(|t| t.stamp.color.is_some() || t.more.iter().any(|s| s.color.is_some()))
    }

    /// Последняя принятая точка траектории.
    pub fn last_point(&self) -> Option<InputPoint> {
        self.last
    }

    /// Отдаёт и забывает список плиток, затронутых новыми отпечатками.
    pub fn take_touched(&mut self) -> HashSet<Key> {
        std::mem::take(&mut self.touched)
    }

    /// Отпечаток по модели образца (docs/13-thin-brushes.md).
    fn sai_dab_sized(&self, pressure: f32, diameter: f32) -> Dab {
        self.sai_dab_with(pressure, diameter, None)
    }

    /// Отпечаток диаметра `diameter`; `softness` — своя мягкость вместо мягкости кисти.
    fn sai_dab_with(&self, pressure: f32, diameter: f32, softness: Option<f32>) -> Dab {
        let density = self.params.density;
        let factor = if density > 0.0 { self.params.density_at(pressure) / density } else { 0.0 };
        let softness = softness.unwrap_or(1.0 - self.params.hardness.clamp(0.0, 1.0));
        let mut dab = Dab::new(DabInput {
            diameter,
            softness,
            density,
            density_factor: factor,
            density_scale: 1.0 - self.params.sharpness.clamp(0.0, 1.0),
            flat: !self.params.linework && softness <= 0.0,
            ver1: self.params.ver1_density,
            amplify: self.params.amplify,
            amplify_by_pressure: self.params.mix.is_some_and(|m| m.blur),
            blot: self.blot_on(),
            taper: match self.params.mix {
                Some(m) if m.blur && m.blur_by_pressure && m.blur_pressure > 0.0 => (1.0 - pressure / m.blur_pressure).max(0.0),
                _ => 0.0,
            },
        });
        dab.fix_off = self.params.density_fix_off;
        dab
    }

    /// Шаг, по которому считается непрозрачность отпечатка. `diameter` — настоящий диаметр
    /// отпечатка после динамики (не номинальный размер кисти): шаг всегда доля реальной величины,
    /// иначе при «нажим/путь меняет размер» отпечатки шли бы с фиксированным шагом.
    fn step_at(&self, pressure: f32, diameter: f32) -> f32 {
        let d = diameter.max(0.05);
        // «减少扁平画笔的波纹»: у плоского пера шаг — доля его настоящей толщины, а не
        // фиксированные 0,5 диаметра: при толщине 20 % и 80 % гребни должны быть разными.
        let tip_ratio = self.grain.as_ref().and_then(|g| g.tip.as_ref()).filter(|t| t.ratio < 0.99).map(|t| t.ratio.clamp(0.01, 1.0));
        let bristle = self.grain.as_ref().is_some_and(|g| g.bristle.is_some());
        let ripple = if self.params.flat_ripple {
            match (tip_ratio, bristle) {
                (Some(r), _) => r,
                (None, true) => 0.5,
                _ => 1.0,
            }
        } else {
            1.0
        };
        if self.params.binary {
            // точки двоичного пера ставятся на пересечения с сеткой — путь проходится мелко
            return 0.25 * ripple;
        }
        if let Some(b) = self.grain.as_ref().and_then(|g| g.bristle.as_ref()) {
            // щетина: шаг по толщине волоска
            return (hair_diameter(b, d, pressure) * 0.25).max(0.25) * ripple;
        }
        let step = if self.params.spacing > 0.0 {
            (self.params.spacing * d.max(1.0)).max(0.05)
        } else if self.grain.as_ref().is_some_and(|g| g.tip.is_some()) {
            // отпечаток-картинка без своего шага — шаг как у круглой кисти того же диаметра:
            // иначе при смешивании отпечатки ложатся реже круга, кисть хуже подхватывает краску
            // с холста и мазок темнеет медленнее / рассыпается на отдельные фигуры.
            let dab = self.sai_dab_sized(pressure, d);
            (step_factor(dab.step_diameter, 1.0 - self.params.hardness.clamp(0.0, 1.0)) * dab.step_size).max(0.05)
        } else {
            let dab = self.sai_dab_sized(pressure, d);
            (step_factor(dab.step_diameter, 1.0 - self.params.hardness.clamp(0.0, 1.0)) * dab.step_size).max(0.05)
        };
        step * ripple
    }

    pub fn add_point(&mut self, p: InputPoint) {
        let timing = std::env::var_os("PAINT_VRAM_TIME").is_some();
        let t0 = std::time::Instant::now();
        self.add_point_one(p);
        let t1 = std::time::Instant::now();
        self.flush_dabs();
        if timing {
            eprintln!("add_point: one {:.2} ms, flush {:.2} ms", (t1 - t0).as_secs_f64() * 1000.0, t1.elapsed().as_secs_f64() * 1000.0);
        }
    }

    /// Несколько точек за один раз: отпечатки копятся и кладутся в маску одной пачкой.
    /// Для обычных кистей это то же, что `add_point` по очереди (порядок отпечатков в плитке
    /// сохраняется), но без потока на каждую точку; кисти с маской формы кладутся по одной.
    pub fn add_points(&mut self, points: &[InputPoint]) {
        let t0 = if split_on() { Some(std::time::Instant::now()) } else { None };
        for p in points {
            self.add_point_one(*p);
            if self.masked_dabs {
                // Граница группы: отпечатки этой точки лягут вместе, со своей маской, до
                // отпечатков следующей. Красим одной пачкой в конце — залп пула на всю пачку
                // точек, а не на каждую точку.
                self.flush_gen = self.flush_gen.wrapping_add(1);
            }
        }
        if let Some(t0) = t0 {
            T_PTS_NS.fetch_add(t0.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        let t1 = if split_on() { Some(std::time::Instant::now()) } else { None };
        self.flush_dabs();
        if let Some(t1) = t1 {
            T_FLUSH_ALL_NS.fetch_add(t1.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn add_point_one(&mut self, p: InputPoint) {
        let Some(prev) = self.last else {
            self.dab(p);
            self.last = Some(p);
            return;
        };
        let (dx, dy) = (p.x - prev.x, p.y - prev.y);
        let len = (dx * dx + dy * dy).sqrt();
        if len > 0.0 {
            self.heading = Some(dy.atan2(dx));
            // скорость сглаживается: события ввода приходят неровно
            self.speed = if self.speed == 0.0 { len } else { self.speed * 0.6 + len * 0.4 };
        }
        let base = self.travel;
        self.travel += len;
        if len <= 0.0 {
            // перо стоит на месте: отпечатков нет, но нажим новой точки запоминается
            self.last = Some(p);
            return;
        }
        // Двоичное перо, как SAI 2017 (сверено вживую): путь проходится до точки на 1 px раньше
        // текущей, остаток — вместе со следующим отрезком; так последний пиксель штриха (у точки
        // отрыва) не ставится, как у SAI.
        let end = if self.params.binary { len - 1.0 } else { len };
        if end <= 0.0 {
            return;
        }
        let mut pos = 0.0;
        let mut pressure = prev.pressure;
        loop {
            // шаг мог уменьшиться (нажим упал) — тогда следующий отпечаток сразу
            let need = (self.step_at(pressure, self.size_now) - self.carry).max(0.0);
            if pos + need > end {
                self.carry += end - pos;
                break;
            }
            pos += need;
            self.at = base + pos;
            let t = pos / len;
            pressure = prev.pressure + (p.pressure - prev.pressure) * t;
            self.dab(InputPoint { x: prev.x + dx * t, y: prev.y + dy * t, pressure });
            self.carry = 0.0;
        }
        self.last = Some(if end < len {
            let t = end / len;
            InputPoint { x: prev.x + dx * t, y: prev.y + dy * t, pressure: prev.pressure + (p.pressure - prev.pressure) * t }
        } else {
            p
        });
    }

    /// Двоичное перо SAI 2017: от прошлой точки к текущей берутся пересечения
    /// с ближайшими линиями сетки x = round(x) и y = round(y); ставится то, что ближе к текущей
    /// точке (если пересечение одно — только не дальше 1 px). Отпечаток — в целом пикселе:
    /// размер округляется, у нечётного центр в середине пикселя.
    fn binary_point(&mut self, x: f64, y: f64, diameter: f32) -> Option<(f32, f32, f32)> {
        // cvtsd2si: к ближайшему, половины — к чётному
        let rnd = |v: f64| v.round_ties_even();
        let (x, y) = (x - 0.5, y - 0.5);
        let at = match self.bin_prev {
            None => (x, y),
            Some((px, py)) => {
                let (dx, dy) = (x - px, y - py);
                let a = (dx != 0.0).then(|| (rnd(x), dy / dx * (rnd(x) - px) + py));
                let b = (dy != 0.0).then(|| (dx / dy * (rnd(y) - py) + px, rnd(y)));
                let d = |q: (f64, f64)| (q.0 - x).hypot(q.1 - y);
                match (a, b) {
                    (Some(a), Some(b)) => {
                        if d(b) < d(a) {
                            b
                        } else {
                            a
                        }
                    }
                    (Some(q), None) | (None, Some(q)) if d(q) <= 1.000001 => q,
                    _ => return None,
                }
            }
        };
        self.bin_prev = Some(at);
        let size = (diameter as f64).round_ties_even().max(1.0);
        let half = if size as i64 % 2 == 1 { 0.5 } else { 0.0 };
        Some(((rnd(at.0) + half) as f32, (rnd(at.1) + half) as f32, (size / 2.0) as f32))
    }

    /// Отпечатки волосков щетины вместо одного круглого.
    fn bristle_dab(&mut self, p: InputPoint, b: &Bristle, diameter: f32, density: f32) {
        let hairs = self.hairs.get_or_insert_with(|| {
            // разброс — свой генератор (у SAI — rand(), повторить точно нельзя)
            let mut seed = 0x2545_f491u32 ^ (p.x.to_bits() ^ p.y.to_bits().rotate_left(7));
            let mut rnd = move || {
                seed = seed.wrapping_mul(214_013).wrapping_add(2_531_011);
                ((seed >> 16) & 0x7fff) as f32 / 32767.0 - 0.5
            };
            let k = b.randomize;
            let offsets = b
                .hairs
                .iter()
                .map(|&(x, y)| {
                    let (u, v) = (-y, x);
                    let ju = if u < 1.0 { rnd() * (1.0 - u).max(0.0).sqrt() } else { 0.0 };
                    let jv = if v < 1.0 { rnd() * (1.0 - v).max(0.0).sqrt() } else { 0.0 };
                    (u + ju * k, v + jv * k)
                })
                .collect();
            Hairs { offsets, angle: None, turns: Default::default(), prev: None }
        });
        if b.direction == 1 {
            let prev = hairs.prev.replace((p.x, p.y));
            let Some((px, py)) = prev else { return };
            let (dx, dy) = (p.x - px, p.y - py);
            if dx.hypot(dy) > 1e-3 {
                let raw = dy.atan2(dx);
                match hairs.angle {
                    None => hairs.angle = Some(raw),
                    Some(a) => {
                        let mut d = raw - a;
                        while d > std::f32::consts::PI {
                            d -= std::f32::consts::TAU;
                        }
                        while d < -std::f32::consts::PI {
                            d += std::f32::consts::TAU;
                        }
                        let n = hairs.turns.len().min(15);
                        let avg = (d + hairs.turns.iter().rev().take(n).sum::<f32>()) / (n + 1) as f32;
                        hairs.turns.push_back(avg);
                        if hairs.turns.len() > 16 {
                            hairs.turns.pop_front();
                        }
                        hairs.angle = Some(a + avg);
                    }
                }
            }
            if hairs.angle.is_none() {
                return;
            }
        }
        let angle = if b.direction == 1 { hairs.angle.unwrap_or(0.0) } else { 0.0 };
        let (sn, cs) = angle.sin_cos();
        // разлёт волосков: по ширине полосы живой SAI (47 px у размера 50 с Bristle.bmp)
        let radius = diameter / 2.0 * HAIR_SPREAD;
        let hair_d = hair_diameter(b, diameter, p.pressure);
        let offsets = hairs.offsets.clone();
        // волоски у SAI рисуются своим жёстким отпечатком, мягкость кисти на них не влияет
        let hard = |s: &Self| s.sai_dab_with(p.pressure, hair_d, Some(0.0));
        // Форма волоска одна на весь пучок: считаем её и непрозрачность шага один раз,
        // а не дважды на каждый волосок (у щетины их сотни на точку).
        let dab = hard(self);
        let o = dab.opacity(self.step_at(p.pressure, hair_d));
        let with_grain = self.grain.as_ref().is_some_and(|g| g.texture.is_some() || g.proc.is_some());
        for (u, v) in offsets {
            let (ox, oy) = (u * radius, v * radius);
            let hp = InputPoint { x: p.x + ox * cs - oy * sn, y: p.y + ox * sn + oy * cs, ..p };
            let shape = Shape::Sai(dab.clone(), o);
            self.emit(hp, shape, density, hair_d, with_grain, None, 1.0);
        }
    }

    /// Отпечаток — в маску штриха и в очередь; при симметрии — и его отражения (как один штрих,
    /// пересекающий сам себя: у оси покрытие не удваивается).
    fn emit(&mut self, p: InputPoint, shape: Shape, density: f32, diameter: f32, with_grain: bool, color: Option<[f64; 4]>, opacity: f32) {
        let masked = shape.mask().is_some();
        if masked {
            self.masked_dabs = true;
        }
        // Жёсткая маска нужна только «мокрой» кисти и кисти с маской формы; обычной кисти
        // она не читается, а растрировать её на каждый отпечаток — половина работы впустую.
        let need_hard = masked || self.wet_active();
        // цветной отпечаток: плотность — в краске (у не цветных картинок набора — цвет мазка)
        let color = match color {
            None if self.colored_tip() => {
                let c = self.shape_colors.map_or([0; 3], |(fg, _)| fg);
                let k = density as f64;
                Some([c[0] as f64 / 255.0 * k, c[1] as f64 / 255.0 * k, c[2] as f64 / 255.0 * k, k])
            }
            c => c,
        };
        // Без симметрии и бесшовного переноса `Mirror::images` каждый раз выделял бы
        // вектор из одной точки — на щетине это тысячи лишних аллокаций за кадр.
        let plain = self.mirror.x.is_none() && self.mirror.y.is_none() && self.mirror.radial.is_none() && self.mirror.wrap.is_none();
        if plain {
            self.emit_at(p, &shape, density, diameter, with_grain, color, opacity, need_hard);
        } else {
            let reach = shape.outer() + 1.0;
            for q in self.mirror.images(p, reach) {
                self.emit_at(q, &shape, density, diameter, with_grain, color, opacity, need_hard);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_at(&mut self, q: InputPoint, shape: &Shape, density: f32, diameter: f32, with_grain: bool, color: Option<[f64; 4]>, opacity: f32, need_hard: bool) {
        if self.pattern.is_some() && self.pattern_origin.is_none() {
            self.pattern_origin = Some((q.x, q.y, diameter.max(1.0)));
        }
        let dual_dab = if let Some(d) = self.dual.clone().filter(|d| d.is_active()) {
            let spacing = if d.spacing.is_finite() && d.spacing > 0.0 { d.spacing } else { 0.25 };
            let active = if self.dab_count == 0 {
                true
            } else {
                let dist = self.dual_last.map_or(0.0, |(lx, ly)| ((q.x - lx).powi(2) + (q.y - ly).powi(2)).sqrt());
                self.dual_walk += dist;
                let step = (diameter * d.size_ratio * spacing).max(0.5);
                if self.dual_walk + 1e-4 >= step {
                    self.dual_walk = (self.dual_walk - step).max(0.0);
                    true
                } else {
                    false
                }
            };
            self.dual_last = Some((q.x, q.y));
            Some(d.make_dab_active(q.x, q.y, diameter, self.heading.unwrap_or(0.0), self.dab_count as u64 + 1, active))
        } else {
            None
        };
        if need_hard {
            // Смешивающие кисти на видеопамяти читают форму отпечатка прямо в шейдере и
            // `hard_mask` не используют: не считаем маску на процессоре для каждой точки,
            // а откладываем её на случай отката на CPU.
            let defer_mix_mask = self.mix_gpu_path();
            if self.wet_active() || (self.is_mixing() && !defer_mix_mask) {
                // этим путям маска нужна прямо сейчас (краска/вода читают её на месте)
                add_to_hard_mask(&mut self.hard_mask, q.x, q.y, shape, self.bounds);
            } else if let Some((inner, edge, a)) = shape.mask() {
                // обычной кисти маска нужна только при наложении покрытия — копим и
                // кладём пачкой в `flush_dabs` (порядок максимумов не важен)
                let reach = inner + edge + 1.0;
                self.pending_mask.push(MaskDab {
                    x: q.x,
                    y: q.y,
                    inner,
                    edge,
                    a,
                    reach,
                    x0: (q.x - reach).floor() as i32,
                    x1: (q.x + reach).ceil() as i32,
                    y0: (q.y - reach).floor() as i32,
                    y1: (q.y + reach).ceil() as i32,
                    group: self.flush_gen,
                });
            }
        }
        self.dab_count += 1;
        let grain = if with_grain { self.dab_grain(q, diameter, shape.outer() + 1.0) } else { None };
        if self.wet_active() {
            // C3 V1 `stroke.a`: отдельная карта с потолком плотности и потоком отпечатка.
            let placed = Placed::new(q, shape.clone(), density, grain.clone(), dual_dab.clone());
            let gpu_ok = placed.gpu_dab().is_some() && crate::tip_gpu::get().is_some() && Self::vram_enabled();
            let mut deferred = false;
            if self.is_mixing() && gpu_ok && self.gpu_wet_active {
                self.gpu_wet_pending.push(placed.clone());
                deferred = true;
            } else if !self.is_mixing() && gpu_ok && !self.colored_tip() {
                // не смешивающая кисть читает только `mask`; `wet_cov` ей не нужен
                deferred = true;
            }
            if !deferred {
                if !self.gpu_wet_pending.is_empty() {
                    self.materialize_wet_cov_cpu();
                }
                if self.mix_partial.is_some() {
                    // прошлая пачка ещё дорисовывается — её кромка должна видеть покрытие на
                    // момент её создания, поэтому новое копим и применим после
                    self.cov_queue.push(placed);
                } else {
                    let tw = std::time::Instant::now();
                    let cov_keys = add_to_wet_cov(&mut self.wet_cov, &self.hard_mask, &placed, &mut self.wet_full, self.bounds);
                    if std::env::var_os("PAINT_VRAM_TIME").is_some() { eprintln!("  wet_cov {:.2} ms (keys {})", tw.elapsed().as_secs_f64() * 1000.0, cov_keys.len()); }
                    if let Some(vr) = self.vram.as_mut() {
                        for k in cov_keys {
                            if vr.cov_dirty_set.insert(k) {
                                vr.cov_dirty.push(k);
                            }
                        }
                    }
                }
            }
        }
        if self.is_mixing() {
            self.pending.push(Pending { x: q.x, y: q.y, pressure: q.pressure, shape: shape.clone(), grain, color, opacity, force_gpu: self.pattern.is_some() || dual_dab.is_some() || self.grain.as_ref().is_some_and(|g| g.bristle.is_some()), dual: dual_dab });
        } else {
            if std::env::var_os("PAINT_STROKE_DEBUG").is_some() && self.grain.as_ref().is_some_and(|g| g.bristle.is_some()) {
                static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    eprintln!("bristle non-mix: mix={} erase={} colored={} q=({:.1},{:.1})", self.params.mix.is_some(), self.params.erase, self.colored_shapes(), q.x, q.y);
                }
            }
            let mut pl = Placed::new(q, shape.clone(), density, grain, dual_dab);
            pl.group = self.flush_gen;
            self.queued.push(pl);
        }
    }

    fn dab(&mut self, p: InputPoint) {
        let fx = if self.dynamics.is_empty() && self.dyn_hook.is_none() {
            crate::dynamics::DynEffect::default()
        } else {
            let n = self.dab_count as u64;
            let inputs = crate::dynamics::DynInputs {
                pressure: p.pressure,
                speed: self.speed,
                heading: self.heading.unwrap_or(0.0),
                distance: self.at,
                random: [crate::dynamics::hash01(n * 2), crate::dynamics::hash01(n * 2 + 1)],
                tilt: self.pen[0],
                tilt_heading: self.pen[1],
                rotation: self.pen[2],
            };
            let fx = crate::dynamics::apply(&self.dynamics, &inputs);
            match self.dyn_hook.as_mut() {
                Some(h) => crate::dynamics::combine(fx, h(&inputs)),
                None => fx,
            }
        };
        let diameter = {
            // «Нажим меняет размер» выключен — давление не должно менять размер и через
            // динамику «нажим → размер»: иначе переключатель P выглядит неработающим.
            let mut size = fx.size;
            if !self.params.size_by_pressure {
                let mut by_pressure = 1.0f32;
                for d in &self.dynamics {
                    if d.input == crate::dynamics::DynInput::Pressure && d.output == crate::dynamics::DynOutput::Size {
                        by_pressure *= d.value(p.pressure);
                    }
                }
                if by_pressure > 1e-6 {
                    size = (size / by_pressure).clamp(0.0, 32.0);
                }
            }
            self.params.diameter_at(p.pressure) * size
        };
        // шаг до следующего отпечатка — по настоящему размеру этого, а не по номиналу кисти
        if diameter > 0.05 {
            self.size_now = diameter;
        }
        let density = (self.params.density_at(p.pressure) * fx.density).min(1.0);
        if density <= 0.0 || diameter <= 0.05 {
            return;
        }
        if let Some(sc) = self.params.scatter {
            return self.scatter_dab(p, &sc, diameter, density, fx.angle);
        }
        // разброс — поперёк мазка
        let p = if fx.scatter != 0.0 {
            let h = self.heading.unwrap_or(0.0);
            let off = fx.scatter * diameter;
            InputPoint { x: p.x - h.sin() * off, y: p.y + h.cos() * off, ..p }
        } else {
            p
        };
        if !self.params.binary {
            if let Some(b) = self.grain.as_ref().and_then(|g| g.bristle.clone()) {
                return self.bristle_dab(p, &b, diameter, density);
            }
        }
        let tip = if self.params.binary { None } else { self.grain.as_ref().and_then(|g| g.tip.clone()) };
        let (p, shape, opacity) = if self.params.binary {
            let Some((cx, cy, r)) = self.binary_point(p.x as f64, p.y as f64, diameter) else { return };
            (InputPoint { x: cx, y: cy, ..p }, Shape::Binary(r, 1.0), 1.0)
        } else if let Some(t) = tip {
            let n = self.dab_count as u64;
            let angle = t.angle + fx.angle + tip_angle_jitter(n, t.angle_jitter) + if t.follow { self.heading.unwrap_or(0.0) } else { 0.0 };
            // Та же непрозрачность, что у круглого отпечатка этого диаметра и шага: плотность
            // мазка не зависит от того, картинка это или круг, и от величины шага.
            let opacity = if self.is_mixing() {
                self.sai_dab_sized(p.pressure, diameter).opacity(self.step_at(p.pressure, diameter))
            } else {
                1.0
            };
            let ts = if split_on() { Some(std::time::Instant::now()) } else { None };
            let sh = Shape::Stamp(StampShape::new(t.pick(self.dab_count as u64), self.params.hardness, (diameter / 2.0).max(0.5), angle.cos(), angle.sin(), (t.ratio * fx.ratio).clamp(0.01, 1.0)));
            if let Some(ts) = ts {
                T_SHAPE_NS.fetch_add(ts.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            }
            (p, sh, opacity)
        } else {
            let d = self.sai_dab_sized(p.pressure, diameter);
            let o = d.opacity(self.step_at(p.pressure, diameter));
            (p, Shape::Sai(d, o), 1.0)
        };
        // маска штриха — сразу: у образца её строят по окну отпечатков вокруг пачки, включая
        // следующие, так что все известные отпечатки уже в ней
        let with_grain = self.grain.is_some();
        self.emit(p, shape, density, diameter, with_grain, None, opacity);
    }

    /// Кисть-разброс: несколько форм на шаг со своими сдвигом, размером, углом, толщиной и
    /// (если надо) цветом (`scatter.rs`).
    fn scatter_dab(&mut self, p: InputPoint, sc: &crate::scatter::ScatterParams, diameter: f32, density: f32, turn: f32) {
        let heading = self.heading.unwrap_or(0.0);
        let base = if sc.absolute_size { self.params.size } else { diameter };
        let shapes = sc.shapes(self.seed, self.dab_count as u64, base, heading);
        let colors = if self.jitter_shapes() { self.shape_colors } else { None };
        let tip = self.grain.as_ref().and_then(|g| g.tip.clone());
        let with_grain = self.grain.as_ref().is_some_and(|g| g.texture.is_some() || g.blot.is_some() || g.noise.is_some() || g.proc.is_some() || g.blot_sharpen);
        for f in shapes {
            let d = base * sc.scaling.clamp(0.01, 10.0) * f.size;
            if d <= 0.05 {
                continue;
            }
            let (mut x, mut y) = (p.x + f.dx, p.y + f.dy);
            if sc.int_position {
                (x, y) = (x.floor() + 0.5, y.floor() + 0.5);
            }
            let q = InputPoint { x, y, ..p };
            let (shape, opacity) = match &tip {
                Some(t) => {
                    // «随笔画» из базового поворота и «角度控制» россыпи оба умеют вести угол
                    // за направлением мазка: если россыпь направление не добавляет, берём его из t.follow
                    let n = self.dab_count as u64;
                    let follow_turn = if t.follow && sc.angle_control == crate::scatter::AngleControl::None { heading } else { 0.0 };
                    let a = t.angle + f.angle + turn + follow_turn + tip_angle_jitter(n, t.angle_jitter);
                    let opacity = if self.is_mixing() {
                        self.sai_dab_sized(p.pressure, d).opacity(self.step_at(p.pressure, d))
                    } else {
                        1.0
                    };
                    (Shape::Stamp(StampShape::new(t.pick(n), self.params.hardness, (d / 2.0).max(0.5), a.cos(), a.sin(), (t.ratio * f.ratio).clamp(0.01, 1.0))), opacity)
                }
                None => {
                    let dab = self.sai_dab_sized(p.pressure, d);
                    let o = dab.opacity(self.step_at(p.pressure, d));
                    (Shape::Sai(dab, o), 1.0)
                }
            };
            let color = colors.map(|(fg, bg)| {
                let c = sc.color_with_input(fg, bg, f.color_seed, p.pressure, heading, self.pen);
                let k = density as f64;
                [c[0] as f64 / 255.0 * k, c[1] as f64 / 255.0 * k, c[2] as f64 / 255.0 * k, k]
            });
            self.emit(q, shape, density, d, with_grain, color, opacity);
        }
    }

    /// Кладёт отложенные отпечатки в покрытие штриха. Каждая плитка получает свои отпечатки в
    /// прежнем порядке, поэтому результат тот же, что при поштучном наложении; плитки
    /// независимы и считаются параллельно, если работы много.
    fn materialize_wet_cov_cpu(&mut self) {
        if self.gpu_wet_pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.gpu_wet_pending);
        self.gpu_wet_sent = 0;
        self.gpu_wet_active = false;
        for placed in pending {
            let cov_keys = add_to_wet_cov(&mut self.wet_cov, &self.hard_mask, &placed, &mut self.wet_full, self.bounds);
            if let Some(vr) = self.vram.as_mut() {
                for k in cov_keys {
                    if vr.cov_dirty_set.insert(k) {
                        vr.cov_dirty.push(k);
                    }
                }
            }
        }
    }

    pub(crate) fn ensure_cpu_mask(&mut self) {
        if self.mask_deferred || !self.gpu_mask_pending.is_empty() {
            self.mask_deferred = false;
            let pending = std::mem::take(&mut self.gpu_mask_pending);
            self.queued.extend(pending);
            self.flush_dabs_with(false);
        }
    }

    pub(crate) fn materialize_cpu_wet(&mut self) {
        self.apply_pending_mask();
        self.materialize_wet_cov_cpu();
        self.ensure_cpu_mask();
    }

    /// Кладёт в `hard_mask` отложенные формы отпечатков (см. [`MaskDab`]).
    fn apply_pending_mask(&mut self) {
        if self.pending_mask.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_mask);
        apply_hard_masks(&mut self.hard_mask, &pending, self.bounds);
    }

    fn flush_dabs(&mut self) {
        self.flush_dabs_with(true);
    }

    fn flush_dabs_with(&mut self, allow_defer: bool) {
        let t_split0 = std::time::Instant::now();
        let plain_ok = !self.plain_disabled
            && self.params.mix.is_none()
            && !self.wet_active()
            && !self.is_mixing()
            && !self.colored_tip()
            && self.bounds.is_some()
            && Self::vram_enabled()
            && !self.queued.is_empty()
            && self.queued.iter().all(|d| d.gpu_dab().is_some())
            && (crate::tip_gpu::live_preview() || self.plain.is_some())
            && crate::tip_gpu::get().is_some();
        if allow_defer && self.plain.is_some() && !plain_ok && !self.queued.is_empty() {
            if crate::debug_timing() {
                eprintln!("plain fallback: dabs={} gpu_ok={} all_dabs", self.queued.len(), self.queued.iter().filter(|d| d.gpu_dab().is_some()).count());
            }
            // Посреди мазка попался отпечаток, которого нет в видеопамятном пути: целиком
            // возвращаемся на CPU (вся накопленная палитра отпечатков уходит в маску разом).
            if self.vram.take().is_some() {
                if let Some(g) = crate::tip_gpu::get() {
                    g.vram_end();
                }
            }
            self.plain = None;
            self.plain_disabled = true;
            let pending = std::mem::take(&mut self.gpu_mask_pending);
            let new = std::mem::take(&mut self.queued);
            let mut all = pending;
            all.extend(new);
            self.queued = all;
            self.mask_deferred = false;
            self.flush_dabs_with(false);
            return;
        }
        // Пустой вызов при активном видеопамятном штрихе не должен забирать формы
        // отложенных отпечатков из `pending_mask` — они уйдут в шейдер вместе с ними.
        if self.plain.is_some() && self.queued.is_empty() {
            return;
        }
        if allow_defer
            && ((plain_ok)
                || (self.params.mix.is_none()
                    && self.wet_active()
                    && !self.colored_tip()
                    && self.bounds.is_some()
                    && Self::vram_enabled()
                    && crate::tip_gpu::get().is_some()
                    && self.queued.iter().all(|d| d.gpu_dab().is_some())
                    && !self.queued.is_empty()))
        {
            if self.wet_active() {
                self.apply_pending_mask();
            }
            let dabs = std::mem::take(&mut self.queued);
            self.flush_gen = self.flush_gen.wrapping_add(1);
            self.mask_deferred = true;
            self.gpu_mask_pending.extend(dabs);
            return;
        }
        // Формы отпечатков этой пачки кладутся в `hard_mask` здесь же (внутри заданий по
        // плиткам), а не отдельным залпом до покраски: так на точку пера приходится один
        // залп пула, а не два.
        if self.queued.is_empty() && self.mix_gpu_path() {
            self.flush_gen = self.flush_gen.wrapping_add(1);
            return;
        }
        let pending = std::mem::take(&mut self.pending_mask);
        let dabs = std::mem::take(&mut self.queued);
        self.flush_gen = self.flush_gen.wrapping_add(1);
        if dabs.is_empty() {
            if !pending.is_empty() {
                apply_hard_masks(&mut self.hard_mask, &pending, self.bounds);
            }
            return;
        }

        // плитка → номера отпечатков, задевающих её, по порядку
        let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
        let mut work = 0usize;
        for (n, d) in dabs.iter().enumerate() {
            for ty in d.y0.div_euclid(TILE)..=d.y1.div_euclid(TILE) {
                for tx in d.x0.div_euclid(TILE)..=d.x1.div_euclid(TILE) {
                    if !self.tile_in_bounds((tx, ty)) {
                        continue;
                    }
                    per_tile.entry((tx, ty)).or_default().push(n);
                }
            }
            work += ((d.x1 - d.x0 + 1) * (d.y1 - d.y0 + 1)) as usize;
        }
        // Плитки, уже набранные до потолка всех своих отпечатков, перебирать незачем: у большой
        // кисти внутренние плитки набираются первыми, а отпечатков по ним сотни.
        let skip = mask_skip();
        let mut skipped = 0usize;
        let use_local_mask = !pending.is_empty();
        // (ключ, плитка из `mask` (None — не трогать/скипнута), номера отпечатков, была ли
        //  запись, полна ли, нужный потолок, прежняя маска плитки, новая маска плитки)
        let mut jobs: Vec<(Key, Option<Tile<u16>>, Vec<usize>, bool, bool, u32, Option<Tile<u16>>, Option<Tile<u16>>)> = Vec::with_capacity(per_tile.len());
        for (k, list) in per_tile {
            let need = list.iter().map(|&n| dabs[n].cap).max().unwrap_or(0);
            if skip && self.mask_full.get(&k).is_some_and(|&v| u32::from(v) >= need) {
                // не красим, но новую форму в `hard_mask` кладём (плитка в `mask` остаётся)
                skipped += 1;
                let mbase = if use_local_mask { self.hard_mask.tiles.remove(&k) } else { None };
                jobs.push((k, None, Vec::new(), false, true, need, mbase, None));
                continue;
            }
            let mbase = if use_local_mask { self.hard_mask.tiles.remove(&k) } else { None };
            jobs.push((k, self.mask.tiles.remove(&k), list, false, true, need, mbase, None));
        }
        // Аналитические круглые отпечатки без зерна быстрее считает процессор (AVX2),
        // видеокарта окупается только когда кадр всё равно ведётся в видеопамяти (live_preview).
        let gpu_mask_ok = crate::tip_gpu::live_preview() || !dabs.iter().any(|d| d.is_plain_analytic());
        if gpu_mask_ok {
        if let Some(accel) = tip_gpu::get() {
            if let Some(gpu_dabs) = dabs.iter().map(Placed::gpu_dab).collect::<Option<Vec<_>>>() {
                let hard_dabs: Vec<tip_gpu::HardDab> = pending
                    .iter()
                    .map(|d| tip_gpu::HardDab {
                        x: d.x,
                        y: d.y,
                        inner: d.inner,
                        edge: d.edge,
                        a: d.a,
                        x0: d.x0,
                        y0: d.y0,
                        x1: d.x1,
                        y1: d.y1,
                        group: d.group,
                    })
                    .collect();
                let mut gpu_jobs: Vec<tip_gpu::MaskJob> = Vec::new();
                let mut gpu_idx: Vec<usize> = Vec::new();
                for (i, (key, tile, list, _, _, need, mbase, _)) in jobs.iter_mut().enumerate() {
                    // Полностью набранная плитка без новой жёсткой маскиGPU не нужна.
                    if list.is_empty() && mbase.is_none() {
                        continue;
                    }
                    gpu_idx.push(i);
                    gpu_jobs.push(tip_gpu::MaskJob {
                        key: *key,
                        tile: tile.take(),
                        dabs: list.clone(),
                        hit: false,
                        hard: mbase.take(),
                        hard_hit: false,
                        cap: *need,
                        full: list.is_empty(),
                    });
                }
                if accel.mask(&gpu_dabs, &hard_dabs, &mut gpu_jobs) {
                    for job in gpu_jobs {
                        if let Some(t) = job.tile {
                            self.mask.tiles.insert(job.key, t);
                        }
                        if job.hit {
                            self.touched.insert(job.key);
                        }
                        if let Some(m) = job.hard {
                            self.hard_mask.tiles.insert(job.key, m);
                        }
                        if job.full {
                            self.mask_full.insert(job.key, job.cap.min(u32::from(u16::MAX)) as u16);
                        }
                    }
                    return;
                }
                for (job, &i) in gpu_jobs.into_iter().zip(gpu_idx.iter()) {
                    let (_, tile, _, _, _, _, mbase, _) = &mut jobs[i];
                    *tile = job.tile;
                    *mbase = job.hard;
                }
            }
        }
        }
        let hard_mask = &self.hard_mask;
        let t_split1 = std::time::Instant::now();
        // Плитки независимы: покрытие каждой считается своим потоком пула.
        let paint = |job: &mut (Key, Option<Tile<u16>>, Vec<usize>, bool, bool, u32, Option<Tile<u16>>, Option<Tile<u16>>)| {
            let tm0 = std::time::Instant::now();
            let (key, tile, list, hit, full, _, mbase, mrow) = job;
            let mut h = false;
            let mut f = true;
            let tm1 = std::time::Instant::now();
            if use_local_mask {
                let mut m = mbase.take();
                let mut pi = 0usize;
                for &n in list.iter() {
                    // маска штриха на момент этой группы: максимум форм всех отпечатков,
                    // выпущенных к этому flush'у (в одной группе — все её отпечатки)
                    let g = dabs[n].group;
                    let ta = std::time::Instant::now();
                    while pi < pending.len() && pending[pi].group <= g {
                        absorb_mask(&mut m, &pending[pi], *key);
                        pi += 1;
                    }
                    let ta2 = std::time::Instant::now();
                    let (changed, tile_full) = dabs[n].paint_tile_full(*key, tile, m.as_ref());
                    if split_on() {
                        T_ABS_NS.fetch_add(ta2.duration_since(ta).as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                        T_PNT_NS.fetch_add(ta2.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                        PAIRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    h |= changed;
                    f &= tile_full;
                }
                if list.is_empty() {
                    // плитка пропущена (набрана до потолка), но маску пачки ей обновить надо
                    for d in pending.iter() {
                        absorb_mask(&mut m, d, *key);
                    }
                }
                *mrow = m;
            } else {
                for &n in list.iter() {
                    let (changed, tile_full) = dabs[n].paint_tile_full(*key, tile, hard_mask.tiles.get(key));
                    h |= changed;
                    f &= tile_full;
                }
            }
            *hit = h;
            *full = f;
            if split_on() {
                T_MASK_NS.fetch_add(tm1.duration_since(tm0).as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                T_DABS_NS.fetch_add(tm1.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                JOB_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let threads = crate::threads();
        let dbg = crate::debug_timing();
        let t0 = std::time::Instant::now();
        if dbg {
            eprintln!("flush_dabs: dabs={} tiles={} skipped={} work={} threads={}", dabs.len(), jobs.len(), skipped, work, threads);
        }
        if work < 200_000 || jobs.len() < 2 {
            jobs.iter_mut().for_each(paint);
        } else {
            crate::par::for_each(&mut jobs, paint);
        }
        if dbg {
            eprintln!("flush_dabs: paint {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);
        }
        let t_split2 = std::time::Instant::now();
        for (key, tile, _, hit, full, need, _, mrow) in jobs {
            if let Some(t) = tile {
                self.mask.tiles.insert(key, t);
            }
            if let Some(m) = mrow {
                self.hard_mask.tiles.insert(key, m);
            }
            if hit {
                self.touched.insert(key);
            }
            if full {
                self.mask_full.insert(key, need.min(u32::from(u16::MAX)) as u16);
            }
        }
        if split_on() {
            T_PREP_NS.fetch_add(t_split1.duration_since(t_split0).as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            T_PAINT_NS.fetch_add(t_split2.duration_since(t_split1).as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            T_POST_NS.fetch_add(t_split2.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
            FLUSH_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            DABS_SUM.fetch_add(dabs.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Рисует накопленные отпечатки смешивающей кисти прямо в пиксели слоя `pixels`, пачками
    /// (`mix.rs`). Пока перо не поднято (`finish == false`), неполная пачка ждёт. Перед первой
    /// правкой плитки её прежний вид кладётся в `originals` (для отмены). Возвращает плитки,
    /// которые изменились.
    pub fn paint_mixed(
        &mut self,
        pixels: &mut ColorMap,
        rgb: [u8; 3],
        preserve_opacity: bool,
        sel: &crate::selection::Selection,
        originals: &mut HashMap<Key, Option<Tile<Px>>>,
        finish: bool,
        _bg: Option<[u8; 3]>,
    ) -> Vec<Key> {
        // Узор без видеокарты (или цветной кончик, который GPU-путь не берёт): кладём
        // образец через покрытие отпечатков на процессоре. На GPU узор идёт через
        // обычные проходы (покрытие/влажный край/смешивание), поэтому все параметры кисти
        // продолжают работать.
        if self.pattern_paints() && (crate::tip_gpu::get().is_none() || self.colored_shapes()) {
            let batch = std::mem::take(&mut self.pending);
            let mut changed = HashSet::new();
            lay_batch(pixels, &batch, &self.hard_mask, [0.0; 4], None, preserve_opacity, sel, originals, &mut changed, true, self.pattern.as_ref());
            if finish {
                self.wet_finish(pixels, originals, &mut changed, sel);
            }
            let keys: Vec<Key> = changed.into_iter().collect();
            self.touched.extend(keys.iter().copied());
            return keys;
        }
        let Some(mix) = self.params.mix else {
            // кисть-разброс с цветом у каждой формы: формы кладутся по очереди своей краской
            let mut early: Vec<Key> = Vec::new();
            self.vram_try_start(sel);
            if self.vram.is_some() {
                match self.paint_colored_vram(pixels, preserve_opacity, originals, finish) {
                    VramResult::Done(keys) => return keys,
                    VramResult::Fallback(keys) => early = keys,
                }
            }
            let batch = std::mem::take(&mut self.pending);
            let mut changed = HashSet::new();
            let t_lay = std::time::Instant::now();
            lay_batch(pixels, &batch, &self.hard_mask, [0.0; 4], None, preserve_opacity, sel, originals, &mut changed, true, None);
            if crate::debug_timing() {
                eprintln!("lay_batch(цветной) n={} {:.2} ms", batch.len(), t_lay.elapsed().as_secs_f64() * 1000.0);
            }
            if finish {
                self.wet_finish(pixels, originals, &mut changed, sel);
            }
            changed.extend(early);
            let keys: Vec<Key> = changed.into_iter().collect();
            self.touched.extend(keys.iter().copied());
            let _ = rgb;
            return keys;
        };
        if mix.smudge {
            return self.paint_smudge(pixels, rgb, preserve_opacity, sel, originals);
        }
        if mix.mode == crate::mix::MixMode::Xiaop && !mix.blur_only {
            let mut early: Vec<Key> = Vec::new();
            self.vram_try_start(sel);
            if self.vram.is_some() {
                match self.paint_mix_xiaop_vram(pixels, rgb, preserve_opacity, sel, originals, finish) {
                    VramResult::Done(keys) => return keys,
                    VramResult::Fallback(keys) => early = keys,
                }
            }
            let mut out = self.paint_mix_xiaop(pixels, rgb, preserve_opacity, sel, originals, finish);
            if !early.is_empty() {
                let mut set: HashSet<Key> = out.into_iter().collect();
                set.extend(early);
                self.touched.extend(set.iter().copied());
                out = set.into_iter().collect();
            }
            return out;
        }
        let softness = 1.0 - self.params.hardness.clamp(0.0, 1.0);
        let mut changed = HashSet::new();
        let wet_now = self.params.wet.filter(|w| w.active());
        let _t_total = crate::prof::T::new(crate::prof::TOTAL);
        crate::prof::bump_calls();
        // Видеопамятный путь: средний цвет, укладка краски и живой влажный край считаются
        // на видеокарте, пока ускоритель это умеет и пачка пригодна.
        let mut early: Vec<Key> = Vec::new();
        self.vram_try_start(sel);
        if self.vram.is_some() {
            if self.mixer.is_none() {
                self.mixer = Some(Mixer::new(mix, rgb));
            }
            match self.paint_mixed_vram(pixels, rgb, preserve_opacity, sel, originals, finish) {
                VramResult::Done(keys) => return keys,
                VramResult::Fallback(keys) => early = keys,
            }
        }
        let _ = &mut early;
        if self.vram.is_none() {
            self.materialize_cpu_wet();
        }
        let mixer = self.mixer.get_or_insert_with(|| Mixer::new(mix, rgb));
        loop {
            // 1) остаток прошлой пачки: укладка → краска без кромки → кромка
            if let Some(mut part) = self.mix_partial.take() {
                if !part.lay_done {
                    {
                        let _t = crate::prof::T::new(crate::prof::LAY);
                        lay_keys(pixels, &part.batch, &self.hard_mask, part.paint, part.marker, preserve_opacity, sel, originals, &mut changed, false, &mut part.lay_todo, part.slice, None);
                    }
                    if !part.lay_todo.is_empty() {
                        self.mix_partial = Some(part);
                        break;
                    }
                    part.lay_done = true;
                }
                if !part.saved {
                    let _t = crate::prof::T::new(crate::prof::PIGMENT);
                    for k in &part.keys {
                        if let Some(t) = pixels.tiles.get(k) {
                            self.pigment.insert(*k, t.clone());
                        }
                    }
                    part.saved = true;
                }
                if let Some(w) = wet_now {
                    let _t = crate::prof::T::new(crate::prof::PREVIEW);
                    preview_keys(pixels, &mut part.preview_todo, &self.wet_cov, &w, sel, originals, &mut changed, part.slice);
                    if !part.preview_todo.is_empty() {
                        self.mix_partial = Some(part);
                        break;
                    }
                }
                continue;
            }
            // покрытие отпечатков, накопившихся за время дорисовки прошлой пачки — в том же
            // порядке, в каком они пришли
            if !self.cov_queue.is_empty() {
                let _t = crate::prof::T::new(crate::prof::COV);
                for placed in std::mem::take(&mut self.cov_queue) {
                    let tw = std::time::Instant::now();
                    let cov_keys = add_to_wet_cov(&mut self.wet_cov, &self.hard_mask, &placed, &mut self.wet_full, self.bounds);
                    if std::env::var_os("PAINT_VRAM_TIME").is_some() { eprintln!("  wet_cov {:.2} ms (keys {})", tw.elapsed().as_secs_f64() * 1000.0, cov_keys.len()); }
                    if let Some(vr) = self.vram.as_mut() {
                        for k in cov_keys {
                            if vr.cov_dirty_set.insert(k) {
                                vr.cov_dirty.push(k);
                            }
                        }
                    }
                }
            }
            let want = crate::mix::batch_dabs(softness).min(mixer.batch + 2);
            if self.pending.is_empty() || (!finish && self.pending.len() < want) {
                break;
            }
            let n = mixer.next_batch(softness).min(self.pending.len());
            let batch: Vec<Pending> = self.pending.drain(..n).collect();
            let t_batch = std::time::Instant::now();
            let mask = &self.hard_mask;
            let _t_sample = crate::prof::T::new(crate::prof::SAMPLE);
            // Средний цвет холста под пачкой — по всем пикселям, которых она касается.
            // Полосы строк — параллельно; сумма целая (точка — доли 2^-15), поэтому порядок
            // сложения не важен и итог тот же, что при обходе по очереди.
            let tiles = &*pixels;
            // Размытие берёт из этой же полосы и вес (доля отпечатков в точке): раньше покрытие
            // каждого отпечатка считалось дважды — для среднего цвета и для весов размытия.
            let mut shared: Option<(Bands<(bool, f64)>, (i32, i32, i32, i32))> = None;
            let sample = if mix.blur && blur_shared() {
                let (grid, parts) = Bands::run(&batch, (false, -1.0f64), |ya, yb, part: &mut [(bool, f64)]| -> ([u64; 4], u32, (i32, i32, i32, i32)) {
                    let gw = part.len() / (yb - ya).max(1) as usize;
                    let gx0 = batch_bounds(&batch).0;
                    let (mut sum, mut count) = ([0u64; 4], 0u32);
                    let mut r = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
                    for d in &batch {
                        let o = d.shape.opacity();
                        for_rows(d, mask, ya..yb, i32::MIN..i32::MAX, |y, ra, rb, covs| {
                            let row = (y - ya) as usize * gw;
                            let mut cached: (Key, Option<&Tile<Px>>) = ((i32::MIN, 0), None);
                            for x in ra..=rb {
                                let cov = covs[(x - ra) as usize];
                                if cov <= 0.0 {
                                    continue;
                                }
                                let cell = &mut part[row + (x - gx0) as usize];
                                if !cell.0 {
                                    cell.0 = true;
                                    let key = key_of(x, y);
                                    if cached.0 != key {
                                        cached = (key, tiles.tiles.get(&key));
                                    }
                                    let px = cached.1.map_or([0; 4], |t| t.0[(y.rem_euclid(TILE) * TILE + x.rem_euclid(TILE)) as usize]);
                                    for c in 0..4 {
                                        sum[c] += px[c] as u64;
                                    }
                                    count += 1;
                                }
                                if cell.1 < 0.0 {
                                    cell.1 = 0.0;
                                }
                                cell.1 += (1.0 - cell.1) * (cov * o) as f64;
                                r = (r.0.min(x), r.1.min(y), r.2.max(x), r.3.max(y));
                            }
                        });
                    }
                    (sum, count, r)
                });
                let k = 1.0 / ONE as f64;
                let mut sample = Sample::default();
                let mut bounds = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
                for (sum, count, r) in parts {
                    for (acc, v) in sample.sum.iter_mut().zip(sum) {
                        *acc += v as f64 * k;
                    }
                    sample.count += count;
                    bounds = (bounds.0.min(r.0), bounds.1.min(r.1), bounds.2.max(r.2), bounds.3.max(r.3));
                }
                shared = Some((grid, bounds));
                sample
            } else {
                let (_, parts) = Bands::run(&batch, false, |ya, yb, part: &mut [bool]| -> ([u64; 4], u32) {
                    let gw = part.len() / (yb - ya).max(1) as usize;
                    let gx0 = batch_bounds(&batch).0;
                    let (mut sum, mut count) = ([0u64; 4], 0u32);
                    for d in &batch {
                        for_rows(d, mask, ya..yb, i32::MIN..i32::MAX, |y, ra, rb, covs| {
                            let row = (y - ya) as usize * gw;
                            let mut cached: (Key, Option<&Tile<Px>>) = ((i32::MIN, 0), None);
                            for x in ra..=rb {
                                if covs[(x - ra) as usize] <= 0.0 {
                                    continue;
                                }
                                let first = &mut part[row + (x - gx0) as usize];
                                if *first {
                                    continue;
                                }
                                *first = true;
                                let key = key_of(x, y);
                                if cached.0 != key {
                                    cached = (key, tiles.tiles.get(&key));
                                }
                                let px = cached.1.map_or([0; 4], |t| t.0[(y.rem_euclid(TILE) * TILE + x.rem_euclid(TILE)) as usize]);
                                for c in 0..4 {
                                    sum[c] += px[c] as u64;
                                }
                                count += 1;
                            }
                        });
                    }
                    (sum, count)
                });
                let k = 1.0 / ONE as f64;
                let mut sample = Sample::default();
                for (sum, count) in parts {
                    for (acc, v) in sample.sum.iter_mut().zip(sum) {
                        *acc += v as f64 * k;
                    }
                    sample.count += count;
                }
                sample
            };
            drop(_t_sample);
            let paint = mixer.paint(sample, n, batch[0].pressure);
            let t_avg = t_batch.elapsed().as_secs_f64() * 1000.0;
            if crate::debug_timing() {
                eprintln!("mix batch n={} avg {:.2} ms", n, t_avg);
            }
            let mut local: HashSet<Key> = HashSet::new();
            // Край считается от краски пачки, а не от прошлого кадра: возвращаем плитки к
            // состоянию «до края», иначе кромка темнела бы кадр за кадром.
            let keys: Vec<Key> = if wet_now.is_some() { batch_tiles(&batch) } else { Vec::new() };
            // Кромка видит соседей на d пикселей — соседние плитки тоже пересобираются. Значит и
            // возвращать к «краске без края» надо их же: иначе сосед терял бы краску от кадра к
            // кадру (по швам 64 px появлялись бы всё более светлые полосы вплоть до белых).
            let list: Vec<Key> = if wet_now.is_some() {
                crate::wetedge::with_neighbours(keys.iter().copied().collect(), &self.wet_cov)
            } else {
                Vec::new()
            };
            {
                let _t = crate::prof::T::new(crate::prof::RESTORE);
                for k in &list {
                    if let Some(p) = self.pigment.get(k) {
                        pixels.tiles.insert(*k, p.clone());
                    }
                }
            }
            if mix.blur {
                // «Размытие»: ширина 50 % — 0,88 размера отпечатка (сверено с живой SAI 2026,
                // paint-brush/tests/blur_tool_live.rs); у Акварели — как было
                let k = if mix.blur_only { (mix.blur_width / 0.5).clamp(0.02, 2.0) * 0.88 } else { 1.0 };
                let size = self.params.diameter_at(batch[0].pressure) * k;
                {
                    let _t = crate::prof::T::new(crate::prof::BLUR);
                    water_blur(pixels, &batch, mask, size, sel, originals, &mut local, &mut self.level_cache, shared.as_ref().map(|(g, b)| (g, *b)));
                }
            }
            let marker = (mix.marker && !preserve_opacity).then(|| rgb.map(|c| c as f64 / 255.0));
            // Акварель при нажиме не выше порога размытия только размывает — краску не кладёт
            // (по сверке с живой SAI: мазки 0,5 и 0,3 сошлись с 12,9 и 8,9 до 2,1 и 1,4 уровня).
            let only_blur = mix.blur_only || (mix.blur && mix.blur_by_pressure && batch[0].pressure <= mix.blur_pressure + 1e-6);
            // снимок покрытия не нужен: новые отпечатки копятся в `cov_queue` до конца пачки
            // большую пачку режем на части; размытие идёт целиком (кэш уровня — по плиткам)
            let (_, _, bw, bh) = batch_bounds(&batch);
            let slice = if finish || mix.blur { None } else { mix_slice(bw.saturating_mul(bh)) };
            let part = MixPartial {
                lay_todo: if only_blur { Vec::new() } else { batch_tiles(&batch) },
                lay_done: only_blur,
                preview_todo: if wet_now.is_some() { list.clone() } else { Vec::new() },
                batch,
                paint,
                marker,
                keys,
                saved: false,
                slice,
            };
            if mix.blur {
                // изменённые плитки пересчитаются в копии при следующей пачке
                for key in part.keys.iter().chain(local.iter()) {
                    for level in 0..=3 {
                        self.level_cache.remove(&(level, *key));
                    }
                }
            }
            changed.extend(local.iter().copied());
            // укладка и кромка этой пачки — общей частью (может продолжиться следующим вызовом)
            self.mix_partial = Some(part);
        }
        if finish {
            let _t = crate::prof::T::new(crate::prof::FINISH);
            self.wet_finish(pixels, originals, &mut changed, sel);
            self.pigment.clear();
        }
        changed.extend(early.drain(..));
        let keys: Vec<Key> = changed.into_iter().collect();
        self.touched.extend(keys.iter().copied());
        keys
    }

    /// Размер холста, чтобы не заводить в видеопамяти плитки за его пределами.
    pub fn set_bounds(&mut self, w: i32, h: i32) {
        if w > 0 && h > 0 {
            self.bounds = Some((w, h));
        }
    }

    /// Можно ли вести этот штрих целиком в видеопамяти (условия вне зависимости от пачек).
    fn vram_can_start(&self, sel: &crate::selection::Selection) -> bool {
        let Some(mix) = self.params.mix else { return false };
        if mix.smudge || mix.marker {
            return false;
        }
        if self.params.erase || self.params.effect.is_some() {
            return false;
        }
        if !sel.mask.tiles.is_empty() {
            return false;
        }
        // «小p» ведёт свой запас в видеопамяти; начатое на процессоре состояние не переносим
        if self.xiaop.is_some() {
            return false;
        }
        self.mix_partial.is_none() && self.pigment.is_empty() && self.cov_queue.is_empty()
    }

    /// Цветные формы разброса (`mix == None`): те же слоты видеопамяти, но без выборки
    /// среднего цвета — только укладка своей краской каждого отпечатка.
    fn colored_vram_ok(&self) -> bool {
        self.params.mix.is_none() && self.jitter_shapes() && !self.pattern_paints() && !self.params.erase && self.params.effect.is_some() == false && !self.wet_active()
    }

    fn vram_try_start(&mut self, sel: &crate::selection::Selection) -> bool {
        if self.vram.is_some() || !Self::vram_enabled() || self.pending.is_empty() {
            return false;
        }
        let can = if self.params.mix.is_some() {
            self.vram_can_start(sel)
        } else {
            self.colored_vram_ok() && sel.mask.tiles.is_empty() && self.mix_partial.is_none() && self.pigment.is_empty() && self.cov_queue.is_empty() && self.xiaop.is_none()
        };
        if !can {
            return false;
        }
        let Some(g) = crate::tip_gpu::get() else { return false };
        let est = batch_tiles(&self.pending).len().next_power_of_two().clamp(256, 1024) as u32;
        if !g.vram_begin(est) {
            return false;
        }
        // покрытие, накопленное до старта видеопути, тоже нужно залить на видеокарту
        let cov_dirty: Vec<Key> = self.wet_cov.tiles.keys().copied().collect();
        let cov_dirty_set: HashSet<Key> = cov_dirty.iter().copied().collect();
        self.vram = Some(VramStroke {
            uploaded: HashSet::new(),
            slotted: HashSet::new(),
            viewed: HashSet::new(),
            base_tiles: HashMap::new(),
            cov_dirty,
            cov_dirty_set,
            blur_cache: HashMap::new(),
            xiaop_r: None,
            pending_keys: Vec::new(),
        });
        true
    }

    /// Залить в видеопамять плитки `keys`, которых там ещё нет; вид до штриха — в `base_tiles`.
    fn vram_ensure_slots(&mut self, pixels: &ColorMap, gpu: &dyn crate::tip_gpu::TipGpu, keys: &[Key]) -> bool {
        let Some(vr) = self.vram.as_mut() else { return false };
        let new_keys: Vec<Key> = keys.iter().copied().filter(|k| !vr.slotted.contains(k)).collect();
        if new_keys.is_empty() {
            return true;
        }
        let base_store: Vec<Option<Tile<Px>>> = new_keys.iter().map(|k| pixels.tiles.get(k).cloned()).collect();
        let wet_on = self.params.wet.is_some_and(|w| w.active());
        let ok;
        if wet_on {
            let ps: Vec<Option<&Tile<Px>>> = base_store.iter().map(|t| t.as_ref()).collect();
            ok = gpu.vram_put(&new_keys, &ps, &ps);
        } else {
            // без влажного края основа (`base`) на видеокарте не читается — не тратим
            // пропускную способность на её заливку
            let ps: Vec<Option<&Tile<Px>>> = base_store.iter().map(|t| t.as_ref()).collect();
            let none: Vec<Option<&Tile<Px>>> = vec![None; new_keys.len()];
            ok = gpu.vram_put(&new_keys, &ps, &none);
        }
        if !ok {
            return false;
        }
        for (k, t) in new_keys.iter().zip(base_store.into_iter()) {
            vr.slotted.insert(*k);
            vr.base_tiles.entry(*k).or_insert(t);
        }
        true
    }

    /// Пересекается ли плитка с холстом.
    fn tile_in_bounds(&self, k: Key) -> bool {
        match self.bounds {
            Some((w, h)) => k.0 * TILE < w && (k.0 + 1) * TILE > 0 && k.1 * TILE < h && (k.1 + 1) * TILE > 0,
            None => true,
        }
    }

    /// Переключатель видеопамятного пути (`PAINT_TIP_RESIDENT=0` выключает).
    fn vram_enabled() -> bool {
        match std::env::var("PAINT_TIP_RESIDENT") {
            Ok(v) => !(v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false")),
            Err(_) => true,
        }
    }

    /// Свести видеопамятный штрих обратно на процессор: показ — в `pixels`, чистая краска —
    /// в `pigment`, чтобы обычный путь продолжил штрих с того же места. Возвращает плитки,
    /// которые успели измениться в видеопамяти.
    fn vram_sync_to_cpu(&mut self, pixels: &mut ColorMap, originals: &HashMap<Key, Option<Tile<Px>>>, gpu: &dyn crate::tip_gpu::TipGpu) -> Vec<Key> {
        self.mixed_live = false;
        let Some(vr) = self.vram.take() else { return Vec::new() };
        let keys: Vec<Key> = vr.uploaded.iter().copied().collect();
        let flags: Vec<bool> = keys.iter().map(|k| vr.viewed.contains(k)).collect();
        gpu.vram_flush(&keys, &flags, &mut pixels.tiles);
        let okeys: Vec<Key> = originals.keys().copied().filter(|k| vr.uploaded.contains(k)).collect();
        let oflags = vec![false; okeys.len()];
        let mut pure = HashMap::new();
        gpu.vram_flush(&okeys, &oflags, &mut pure);
        for (k, t) in pure {
            self.pigment.insert(k, t);
        }
        gpu.vram_end();
        okeys
    }

    /// Вернуть недоделанную пачку в начало очереди и (если надо) состояние миксера.
    fn vram_restore_batch(&mut self, batch: Vec<Pending>, mixer: Option<Mixer>) {
        for d in batch.into_iter().rev() {
            self.pending.insert(0, d);
        }
        if let Some(m) = mixer {
            self.mixer = Some(m);
        }
    }

    /// Накопить новые отпечатки `wet_cov` прямо в видеопамяти. Возвращает ключи плиток,
    /// затронутых новыми отпечатками; `None` — откат на процессор.
    fn gpu_apply_wet_cov(&mut self, gpu: &dyn crate::tip_gpu::TipGpu) -> Option<Vec<Key>> {
        if self.gpu_wet_sent >= self.gpu_wet_pending.len() {
            return Some(Vec::new());
        }
        let start = self.gpu_wet_sent;
        let pending = &self.gpu_wet_pending[start..];
        let mut dabs: Vec<tip_gpu::TipDab> = Vec::with_capacity(pending.len());
        for p in pending {
            dabs.push(p.gpu_dab()?);
        }
        let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
        for (idx, p) in pending.iter().enumerate() {
            for ty in p.y0.div_euclid(TILE)..=p.y1.div_euclid(TILE) {
                for tx in p.x0.div_euclid(TILE)..=p.x1.div_euclid(TILE) {
                    let k = (tx, ty);
                    if !self.tile_in_bounds(k) {
                        continue;
                    }
                    per_tile.entry(k).or_default().push(idx);
                }
            }
        }
        let mut keys: Vec<Key> = per_tile.keys().copied().collect();
        keys.sort_unstable();
        let jobs: Vec<tip_gpu::VramCovJob> = keys
            .iter()
            .map(|k| tip_gpu::VramCovJob { key: *k, dabs: per_tile[k].clone() })
            .collect();
        if !gpu.vram_cov_add(&dabs, &jobs, 0) {
            return None;
        }
        self.gpu_wet_sent = self.gpu_wet_pending.len();
        Some(keys)
    }
    /// Идёт ли сейчас штрих, показывающий `view` напрямую из видеопамяти.
    pub fn plain_vram_active(&self) -> bool {
        self.plain.is_some() || self.wet_preview
    }

    /// Смешивающий штрих без влажного края показывает `paint` прямо из видеопамяти.
    pub fn mixed_live_active(&self) -> bool {
        self.mixed_live
    }

    /// Все плитки, залитые в видеопамять текущего смешивающего штриха (актуальная
    /// краска для GPU-показа без возврата на CPU).
    pub fn mixed_live_keys(&self) -> Vec<Key> {
        let Some(vr) = self.vram.as_ref() else { return Vec::new() };
        let mut out: Vec<Key> = vr.uploaded.iter().copied().filter(|k| self.tile_in_bounds(*k)).collect();
        out.sort_unstable();
        out
    }

    /// Фактические границы отпечатков в плитке (0..63 по x/y) для видеопамятного
    /// предпросмотра: расширять соседей пространственных коррекций нужно только от них.
    pub fn live_tile_bbox(&self, key: Key) -> Option<[i32; 4]> {
        self.live_bbox.get(&key).copied()
    }

    /// Уже показанные из видеопамяти плитки текущего штриха (для досинхронизации GPU-показа,
    /// если он включился посреди штриха).
    pub fn live_preview_keys(&self) -> Vec<Key> {
        let mut set: HashSet<Key> = HashSet::new();
        if let Some(pl) = self.plain.as_ref() {
            set.extend(pl.viewed.iter().copied());
        }
        if self.wet_preview {
            if let Some(v) = self.vram.as_ref() {
                set.extend(v.viewed.iter().copied());
            }
        }
        if self.mixed_live {
            if let Some(v) = self.vram.as_ref() {
                set.extend(v.uploaded.iter().copied().filter(|k| self.tile_in_bounds(*k)));
            }
        }
        let mut out: Vec<Key> = set.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// Штрих отменён (например, пересоздан предпросмотр прямой линии): освободить
    /// видеопамять предпросмотра, не возвращая её содержимое в слой.
    pub(crate) fn cancel_vram(&mut self) {
        if self.plain.take().is_some() || self.vram.take().is_some() {
            if let Some(g) = crate::tip_gpu::get() {
                g.vram_drop_pending();
                g.vram_end();
            }
        }
        self.wet_preview = false;
        self.mixed_live = false;
    }

    /// Выгрузить уже посчитанные `view`-плитки обычного/влажного штриха на процессор (откат
    /// показа на CPU посреди мазка); видеопамять остаётся жива, штрих можно продолжать.
    pub(crate) fn flush_plain_preview(&mut self, pixels: &mut ColorMap, _preserve: bool) -> Vec<Key> {
        let Some(gpu) = crate::tip_gpu::get() else { return Vec::new() };
        if let Some(pl) = self.plain.as_ref() {
            let mut all: Vec<Key> = pl.viewed.iter().copied().collect();
            all.sort_unstable();
            if !all.is_empty() {
                let flags = vec![true; all.len()];
                if !gpu.vram_flush(&all, &flags, &mut pixels.tiles) {
                    return Vec::new();
                }
                self.touched.extend(all.iter().copied());
            }
            return all;
        }
        if self.wet_preview {
            gpu.vram_drop_pending();
            let mut all: Vec<Key> = self.vram.as_ref().map(|v| v.viewed.iter().copied().collect()).unwrap_or_default();
            all.sort_unstable();
            if !all.is_empty() {
                let flags = vec![true; all.len()];
                if !gpu.vram_flush(&all, &flags, &mut pixels.tiles) {
                    return Vec::new();
                }
                self.touched.extend(all.iter().copied());
            }
            self.wet_preview = false;
            return all;
        }
        Vec::new()
    }

    /// Выгрузить готовую краску смешивающего живого штриха (`paint`) на процессор, если
    /// GPU-показ сняли посреди мазка. Отложенные отметки не трогаем: финал заберёт их сам.
    pub(crate) fn flush_mixed_preview(&mut self, pixels: &mut ColorMap) -> Vec<Key> {
        if !self.mixed_live {
            return Vec::new();
        }
        self.mixed_live = false;
        let Some(vr) = self.vram.as_ref() else { return Vec::new() };
        let mut all: Vec<Key> = vr.uploaded.iter().copied().filter(|k| self.tile_in_bounds(*k)).collect();
        all.sort_unstable();
        if all.is_empty() {
            return Vec::new();
        }
        let Some(gpu) = crate::tip_gpu::get() else { return Vec::new() };
        let flags = vec![false; all.len()];
        if !gpu.vram_flush(&all, &flags, &mut pixels.tiles) {
            return Vec::new();
        }
        self.touched.extend(all.iter().copied());
        all
    }

    fn plain_vram_bail(&mut self, gpu: &dyn crate::tip_gpu::TipGpu) -> Option<Vec<Key>> {
        self.plain_disabled = true;
        if self.plain.take().is_some() || self.vram.take().is_some() {
            gpu.vram_end();
        }
        self.materialize_cpu_wet();
        None
    }

    /// Обычный (несмешивающий, без влажного края) штрих в видеопамяти: покрытие копится в
    /// `cov` (с жёсткой маской в старших 16 битах слова), итоговые пиксели считает `wet_plain`
    /// с нулевым влажным краем, на процессор они возвращаются только при `finish` (или когда
    /// показ из видеопамяти выключен). `None` — этот путь не подходит, нужен CPU.
    pub(crate) fn paint_plain_vram(
        &mut self,
        pixels: &mut ColorMap,
        rgb: [u8; 3],
        preserve: bool,
        originals: &mut HashMap<Key, Option<Tile<Px>>>,
        finish: bool,
    ) -> Option<Vec<Key>> {
        if self.plain_disabled || self.params.mix.is_some() || self.wet_active() || self.is_mixing() || self.colored_tip() || !Self::vram_enabled() {
            return None;
        }
        let Some(gpu) = crate::tip_gpu::get() else { return None };
        self.sync_gpu_pattern(&*gpu);
        let pattern_mode = self.pattern_paints();
        let preview_on = crate::tip_gpu::live_preview();
        if self.plain.is_none() {
            let keep_finish = pattern_mode && !self.gpu_mask_pending.is_empty();
            if !preview_on || (finish && !keep_finish) || self.bounds.is_none() || (self.gpu_mask_pending.is_empty() && !self.mask_deferred) {
                return None;
            }
            let est = match self.bounds {
                Some((w, h)) => {
                    let tw = (w.max(0) as u32).div_ceil(TILE as u32) + 1;
                    let th = (h.max(0) as u32).div_ceil(TILE as u32) + 1;
                    (tw * th).clamp(256, 4096)
                }
                None => 1024,
            };
            if !gpu.vram_begin(est) {
                return None;
            }
            self.vram = Some(VramStroke {
                uploaded: HashSet::new(),
                slotted: HashSet::new(),
                viewed: HashSet::new(),
                base_tiles: HashMap::new(),
                cov_dirty: Vec::new(),
                cov_dirty_set: HashSet::new(),
                blur_cache: HashMap::new(),
                xiaop_r: None,
                pending_keys: Vec::new(),
            });
            self.plain = Some(PlainVram { uploaded: HashSet::new(), viewed: HashSet::new(), dabs_sent: 0, hard_sent: 0 });
        }
        let start = self.plain.as_ref().unwrap().dabs_sent;
        let total = self.gpu_mask_pending.len();
        let mut keys: Vec<Key> = Vec::new();
        if start < total {
            let mut dabs: Vec<tip_gpu::TipDab> = Vec::with_capacity(total - start);
            for p in &self.gpu_mask_pending[start..] {
                match p.gpu_dab() {
                    Some(d) => dabs.push(d),
                    None => return self.plain_vram_bail(&*gpu),
                }
            }
            let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
            let mut bb: HashMap<Key, [i32; 4]> = HashMap::new();
            for (idx, p) in self.gpu_mask_pending[start..].iter().enumerate() {
                for ty in p.y0.div_euclid(TILE)..=p.y1.div_euclid(TILE) {
                    for tx in p.x0.div_euclid(TILE)..=p.x1.div_euclid(TILE) {
                        let k = (tx, ty);
                        if !self.tile_in_bounds(k) {
                            continue;
                        }
                        per_tile.entry(k).or_default().push(idx);
                        let ox = tx * TILE;
                        let oy = ty * TILE;
                        let x0 = (p.x0 - ox).clamp(0, TILE - 1);
                        let x1 = (p.x1 - ox).clamp(0, TILE - 1);
                        let y0 = (p.y0 - oy).clamp(0, TILE - 1);
                        let y1 = (p.y1 - oy).clamp(0, TILE - 1);
                        if x0 <= x1 && y0 <= y1 {
                            let e = bb.entry(k).or_insert([TILE - 1, 0, TILE - 1, 0]);
                            e[0] = e[0].min(x0);
                            e[1] = e[1].max(x1);
                            e[2] = e[2].min(y0);
                            e[3] = e[3].max(y1);
                        }
                    }
                }
            }
            for (k, b) in bb {
                let e = self.live_bbox.entry(k).or_insert([TILE - 1, 0, TILE - 1, 0]);
                e[0] = e[0].min(b[0]);
                e[1] = e[1].max(b[1]);
                e[2] = e[2].min(b[2]);
                e[3] = e[3].max(b[3]);
            }
            keys = per_tile.keys().copied().collect();
            keys.sort_unstable();
            if keys.is_empty() {
                let pl = self.plain.as_mut().unwrap();
                pl.dabs_sent = total;
                pl.hard_sent = self.pending_mask.len();
            } else {
                let new_keys: Vec<Key> = {
                    let pl = self.plain.as_ref().unwrap();
                    keys.iter().copied().filter(|k| !pl.uploaded.contains(k)).collect()
                };
                if !new_keys.is_empty() {
                    let mut bases: Vec<Option<Tile<Px>>> = Vec::with_capacity(new_keys.len());
                    for k in &new_keys {
                        let orig = originals.entry(*k).or_insert_with(|| pixels.tiles.get(k).cloned()).clone();
                        bases.push(orig);
                    }
                    let ps: Vec<Option<&Tile<Px>>> = bases.iter().map(|b| b.as_ref()).collect();
                    let uploaded = if pattern_mode {
                        // Узорный штрих считается прямо в `paint`, начиная с исходной основы.
                        gpu.vram_put(&new_keys, &ps, &ps)
                    } else {
                        let none: Vec<Option<&Tile<Px>>> = vec![None; new_keys.len()];
                        gpu.vram_put(&new_keys, &none, &ps)
                    };
                    if !uploaded {
                        return self.plain_vram_bail(&*gpu);
                    }
                    let pl = self.plain.as_mut().unwrap();
                    for k in &new_keys {
                        pl.uploaded.insert(*k);
                    }
                }
                if pattern_mode {
                    let mut jobs: Vec<tip_gpu::VramJob> = keys
                        .iter()
                        .map(|k| tip_gpu::VramJob { key: *k, dabs: per_tile[k].clone(), hit: false })
                        .collect();
                    if !gpu.vram_pattern_lay(&dabs, &mut jobs, preserve) {
                        return self.plain_vram_bail(&*gpu);
                    }
                    let pl = self.plain.as_mut().unwrap();
                    pl.dabs_sent = total;
                    pl.hard_sent = self.pending_mask.len();
                } else {
                let hs = self.plain.as_ref().unwrap().hard_sent;
                let hard: Vec<tip_gpu::HardDab> = self.pending_mask[hs..]
                    .iter()
                    .map(|d| tip_gpu::HardDab {
                        x: d.x,
                        y: d.y,
                        inner: d.inner,
                        edge: d.edge,
                        a: d.a,
                        x0: d.x0,
                        y0: d.y0,
                        x1: d.x1,
                        y1: d.y1,
                        group: d.group,
                    })
                    .collect();
                let jobs: Vec<tip_gpu::VramCovJob> = keys
                    .iter()
                    .map(|k| tip_gpu::VramCovJob { key: *k, dabs: per_tile[k].clone() })
                    .collect();
                if !gpu.vram_cov_add_full(&dabs, &jobs, &hard, 2) {
                    return self.plain_vram_bail(&*gpu);
                }
                let pl = self.plain.as_mut().unwrap();
                pl.dabs_sent = total;
                pl.hard_sent = self.pending_mask.len();
                }
            }
        }
        let zero_wet = tip_gpu::VramWet { edge_d: 0, wet01: 0.0, darken: 0.0, saturation: 0.0 };
        if !keys.is_empty() {
            if !pattern_mode && !gpu.vram_wet_plain(&keys, preserve, rgb, zero_wet, self.params.erase, self.params.effect) {
                return self.plain_vram_bail(&*gpu);
            }
            let pl = self.plain.as_mut().unwrap();
            for k in &keys {
                pl.viewed.insert(*k);
            }
        }
        if finish || !preview_on {
            let mut all: Vec<Key> = self.plain.as_ref().unwrap().viewed.iter().copied().collect();
            all.sort_unstable();
            if !all.is_empty() {
                let flags = vec![!pattern_mode; all.len()];
                if !gpu.vram_flush(&all, &flags, &mut pixels.tiles) {
                    return self.plain_vram_bail(&*gpu);
                }
            }
            if finish {
                if self.vram.take().is_some() {
                    gpu.vram_end();
                }
                self.plain = None;
                self.mask_deferred = false;
                self.gpu_mask_pending.clear();
                self.gpu_mask_sent = 0;
                self.pending_mask.clear();
                let mut touched = std::mem::take(&mut self.touched);
                touched.extend(all.iter().copied());
                self.touched = touched;
            }
            return Some(all);
        }
        Some(keys)
    }

    /// Несмешивающая кисть с влажным краем в видеопамяти: покрытие штриха копится в
    /// видеопамяти (или уже набрано в `self.mask`), итоговые плитки считает шейдер
    /// `wet_plain`, на процессор возвращаются только видимые изменения. `None` — откат.
    pub(crate) fn paint_wet_vram(
        &mut self,
        pixels: &mut ColorMap,
        rgb: [u8; 3],
        preserve: bool,
        originals: &mut HashMap<Key, Option<Tile<Px>>>,
        finish: bool,
    ) -> Option<Vec<Key>> {
        let wet = self.params.wet.filter(|w| w.active())?;
        if !Self::vram_enabled() {
            return None;
        }
        let Some(gpu) = crate::tip_gpu::get() else { return None };
        self.sync_gpu_pattern(&*gpu);
        let pattern_mode = self.pattern_paints();
        let dirty_raw = self.take_touched();
        let fail = |st: &mut Self, gpu: &dyn crate::tip_gpu::TipGpu, dirty: HashSet<Key>| -> Option<Vec<Key>> {
            if st.vram.take().is_some() {
                gpu.vram_end();
            }
            st.wet_preview = false;
            st.materialize_cpu_wet();
            st.touched.extend(dirty);
            None
        };
        let deferred = self.mask_deferred || !self.gpu_mask_pending.is_empty();
        let mut just_init = false;
        if self.vram.is_none() {
            let est = match self.bounds {
                Some((w, h)) => {
                    let tw = (w.max(0) as u32).div_ceil(TILE as u32) + 1;
                    let th = (h.max(0) as u32).div_ceil(TILE as u32) + 1;
                    (tw * th).clamp(256, 4096)
                }
                None => 1024,
            };
            if !gpu.vram_begin(est) {
                return fail(self, &*gpu, dirty_raw);
            }
            self.vram = Some(VramStroke {
                uploaded: HashSet::new(),
                slotted: HashSet::new(),
                viewed: HashSet::new(),
                base_tiles: HashMap::new(),
                cov_dirty: Vec::new(),
                cov_dirty_set: HashSet::new(),
                blur_cache: HashMap::new(),
                xiaop_r: None,
                pending_keys: Vec::new(),
            });
            just_init = true;
        }
        if just_init && !self.mask.tiles.is_empty() && !deferred {
            let mut ck: Vec<Key> = self.mask.tiles.keys().copied().filter(|k| self.tile_in_bounds(*k)).collect();
            ck.sort_unstable();
            let cv: Vec<&Tile<u16>> = ck.iter().filter_map(|k| self.mask.tiles.get(k)).collect();
            if !cv.is_empty() && !gpu.vram_put_cov(&ck, &cv) {
                return fail(self, &*gpu, dirty_raw);
            }
        }
        let mut new_dirty: Vec<Key> = Vec::new();
        let mut pattern_lay: Option<(Vec<tip_gpu::TipDab>, Vec<tip_gpu::VramJob>)> = None;
        if deferred {
            let start = self.gpu_mask_sent;
            if start < self.gpu_mask_pending.len() {
                let mut dabs: Vec<tip_gpu::TipDab> = Vec::with_capacity(self.gpu_mask_pending.len() - start);
                let mut ok_convert = true;
                for p in &self.gpu_mask_pending[start..] {
                    match p.gpu_dab() {
                        Some(d) => dabs.push(d),
                        None => {
                            ok_convert = false;
                            break;
                        }
                    }
                }
                if !ok_convert {
                    return fail(self, &*gpu, dirty_raw);
                }
                let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
                let mut bb: HashMap<Key, [i32; 4]> = HashMap::new();
                for (idx, p) in self.gpu_mask_pending[start..].iter().enumerate() {
                    for ty in p.y0.div_euclid(TILE)..=p.y1.div_euclid(TILE) {
                        for tx in p.x0.div_euclid(TILE)..=p.x1.div_euclid(TILE) {
                            let k = (tx, ty);
                            if !self.tile_in_bounds(k) {
                                continue;
                            }
                            per_tile.entry(k).or_default().push(idx);
                            let ox = tx * TILE;
                            let oy = ty * TILE;
                            let x0 = (p.x0 - ox).clamp(0, TILE - 1);
                            let x1 = (p.x1 - ox).clamp(0, TILE - 1);
                            let y0 = (p.y0 - oy).clamp(0, TILE - 1);
                            let y1 = (p.y1 - oy).clamp(0, TILE - 1);
                            if x0 <= x1 && y0 <= y1 {
                                let e = bb.entry(k).or_insert([TILE - 1, 0, TILE - 1, 0]);
                                e[0] = e[0].min(x0);
                                e[1] = e[1].max(x1);
                                e[2] = e[2].min(y0);
                                e[3] = e[3].max(y1);
                            }
                        }
                    }
                }
                for (k, b) in bb {
                    let e = self.live_bbox.entry(k).or_insert([TILE - 1, 0, TILE - 1, 0]);
                    e[0] = e[0].min(b[0]);
                    e[1] = e[1].max(b[1]);
                    e[2] = e[2].min(b[2]);
                    e[3] = e[3].max(b[3]);
                }
                let mut keys: Vec<Key> = per_tile.keys().copied().collect();
                keys.sort_unstable();
                let jobs: Vec<tip_gpu::VramCovJob> = keys
                    .iter()
                    .map(|k| tip_gpu::VramCovJob { key: *k, dabs: per_tile[k].clone() })
                    .collect();
                if !gpu.vram_cov_add(&dabs, &jobs, 1) {
                    return fail(self, &*gpu, dirty_raw);
                }
                if pattern_mode {
                    // Пигмент узора копим по отпечаткам в `v.paint` (слоты чистятся при
                    // загрузке), а `wet_plain` затем только добавляет влажный край.
                    let ljobs: Vec<tip_gpu::VramJob> = keys
                        .iter()
                        .map(|k| tip_gpu::VramJob { key: *k, dabs: per_tile[k].clone(), hit: false })
                        .collect();
                    pattern_lay = Some((dabs, ljobs));
                }
                self.gpu_mask_sent = self.gpu_mask_pending.len();
                new_dirty = keys;
            }
        } else {
            let mut ck: Vec<Key> = if just_init {
                self.mask.tiles.keys().copied().collect()
            } else {
                dirty_raw.iter().copied().collect()
            };
            ck.retain(|k| self.tile_in_bounds(*k));
            ck.sort_unstable();
            ck.dedup();
            let mut covs: Vec<&Tile<u16>> = Vec::new();
            let mut keys2: Vec<Key> = Vec::new();
            for k in ck {
                if let Some(t) = self.mask.tiles.get(&k) {
                    keys2.push(k);
                    covs.push(t);
                }
            }
            if !keys2.is_empty() && !gpu.vram_put_cov(&keys2, &covs) {
                return fail(self, &*gpu, dirty_raw);
            }
        }
        let keys_all: Vec<Key> = if deferred {
            if finish {
                gpu.vram_cov_keys()
            } else if !new_dirty.is_empty() {
                gpu.vram_cov_neighbours(&new_dirty)
            } else {
                return Some(Vec::new());
            }
        } else if finish {
            let mut all: HashSet<Key> = self.mask.tiles.keys().copied().collect();
            all.extend(dirty_raw.iter().copied());
            all.into_iter().collect()
        } else {
            crate::wetedge::with_neighbours(dirty_raw.iter().copied().collect(), &self.mask)
        };
        let keys: Vec<Key> = keys_all.into_iter().filter(|k| self.tile_in_bounds(*k)).collect();
        let new_keys: Vec<Key> = {
            let vr = self.vram.as_ref().unwrap();
            keys.iter().copied().filter(|k| !vr.uploaded.contains(k)).collect()
        };
        if !new_keys.is_empty() {
            for k in &new_keys {
                originals.entry(*k).or_insert_with(|| pixels.tiles.get(k).cloned());
            }
            let ps: Vec<Option<&Tile<Px>>> = new_keys.iter().map(|k| originals.get(k).and_then(|o| o.as_ref())).collect();
            let uploaded = if pattern_mode {
                let none: Vec<Option<&Tile<Px>>> = vec![None; new_keys.len()];
                gpu.vram_put(&new_keys, &none, &ps)
            } else {
                gpu.vram_put(&new_keys, &ps, &ps)
            };
            if !uploaded {
                return fail(self, &*gpu, dirty_raw);
            }
            let vr = self.vram.as_mut().unwrap();
            for k in &new_keys {
                vr.uploaded.insert(*k);
                vr.base_tiles.insert(*k, originals.get(k).cloned().unwrap_or(None));
            }
        }
        if keys.is_empty() {
            if finish {
                self.vram = None;
                gpu.vram_end();
                self.gpu_mask_pending.clear();
                self.gpu_mask_sent = 0;
                self.mask_deferred = false;
                self.gpu_wet_pending.clear();
                self.gpu_wet_sent = 0;
                self.wet_preview = false;
            }
            return Some(Vec::new());
        }
        if let Some((pd, mut pj)) = pattern_lay {
            if !gpu.vram_pattern_lay(&pd, &mut pj, false) {
                return fail(self, &*gpu, dirty_raw);
            }
        }
        let wv = crate::tip_gpu::VramWet {
            edge_d: wet.edge_distance(),
            wet01: wet.wet01(),
            darken: wet.darken,
            saturation: wet.saturation,
        };
        let preview_was = self.wet_preview;
        if !gpu.vram_wet_plain(&keys, preserve, rgb, wv, false, None) {
            return fail(self, &*gpu, dirty_raw);
        }
        if crate::tip_gpu::live_preview() && !finish {
            {
                let vr = self.vram.as_mut().unwrap();
                for k in &keys {
                    vr.viewed.insert(*k);
                }
            }
            self.wet_preview = true;
            gpu.vram_drop_pending();
            return Some(keys);
        }
        if finish && preview_was {
            gpu.vram_drop_pending();
            let flags = vec![true; keys.len()];
            if !keys.is_empty() && !gpu.vram_flush(&keys, &flags, &mut pixels.tiles) {
                return fail(self, &*gpu, dirty_raw);
            }
            self.vram = None;
            gpu.vram_end();
            self.gpu_mask_pending.clear();
            self.gpu_mask_sent = 0;
            self.mask_deferred = false;
            self.gpu_wet_pending.clear();
            self.gpu_wet_sent = 0;
            self.wet_preview = false;
            return Some(keys);
        }
        let mut lay_hits: Vec<Vec<bool>> = Vec::new();
        let mut prev_hits: Vec<Vec<bool>> = Vec::new();
        if !gpu.vram_poll_hits(&mut lay_hits, &mut prev_hits) {
            return fail(self, &*gpu, dirty_raw);
        }
        let hits = lay_hits.pop().unwrap_or_default();
        let mut changed: Vec<Key> = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            if hits.get(i).copied().unwrap_or(false) {
                changed.push(*k);
            }
        }
        {
            let vr = self.vram.as_mut().unwrap();
            for k in &keys {
                vr.viewed.insert(*k);
            }
        }
        if !changed.is_empty() {
            let flags = vec![true; changed.len()];
            if !gpu.vram_flush(&changed, &flags, &mut pixels.tiles) {
                return fail(self, &*gpu, dirty_raw);
            }
        }
        if finish {
            self.vram = None;
            gpu.vram_end();
            self.gpu_mask_pending.clear();
            self.gpu_mask_sent = 0;
            self.mask_deferred = false;
            self.gpu_wet_pending.clear();
            self.gpu_wet_sent = 0;
            self.wet_preview = false;
        }
        Some(changed)
    }
    /// Смешивающий штрих целиком в видеопамяти: за такт — средний цвет пачки, укладка краски
    /// и (если включён) живой влажный край; на процессор плитки возвращаются только в конце
    /// вызова (для показа) или при отказе (тогда продолжает обычный путь).
    /// Цветные формы разброса на видеокарте: каждая плитка лежит в слоте между кадрами,
    /// отпечатки кладутся своей краской (`d.g`), на процессор возвращаются только
    /// реально изменённые плитки — без полной заливки/выгрузки кадра, как в `lay_batch`.
    fn paint_colored_vram(
        &mut self,
        pixels: &mut ColorMap,
        preserve_opacity: bool,
        originals: &mut HashMap<Key, Option<Tile<Px>>>,
        finish: bool,
    ) -> VramResult {
        let Some(gpu) = crate::tip_gpu::get() else {
            self.vram = None;
            return VramResult::Fallback(Vec::new());
        };
        let mut changed: HashSet<Key> = HashSet::new();
        let mut meta: Vec<(Vec<Key>, Vec<Key>)> = Vec::new();
        let batch = std::mem::take(&mut self.pending);
        if !batch.is_empty() {
            let dabs: Option<Vec<tip_gpu::TipDab>> = batch.iter().map(Pending::gpu_dab).collect();
            let Some(dabs) = dabs else {
                self.pending = batch;
                return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, Vec::new(), None);
            };
            let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
            for (idx, d) in batch.iter().enumerate() {
                let reach = d.shape.outer() + 1.0;
                let (x0, x1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
                let (y0, y1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
                for ty in y0.div_euclid(TILE)..=y1.div_euclid(TILE) {
                    for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
                        per_tile.entry((tx, ty)).or_default().push(idx);
                    }
                }
            }
            let mut keys: Vec<Key> = per_tile.keys().copied().collect();
            keys.sort_unstable();
            let new_keys: Vec<Key> = {
                let vr = self.vram.as_ref().unwrap();
                keys.iter().copied().filter(|k| !vr.slotted.contains(k)).collect()
            };
            if !new_keys.is_empty() && !self.vram_ensure_slots(pixels, &*gpu, &new_keys) {
                self.pending = batch;
                return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, Vec::new(), None);
            }
            {
                let vr = self.vram.as_mut().unwrap();
                for k in &keys {
                    vr.uploaded.insert(*k);
                }
            }
            let jobs: Vec<tip_gpu::VramJob> = keys
                .iter()
                .map(|k| tip_gpu::VramJob { key: *k, dabs: per_tile[k].clone(), hit: false })
                .collect();
            let dummy = tip_gpu::VramMix { blend: 0.0, dilution: 0.0, keep: 0.0, brush: [0.0; 4] };
            if !gpu.vram_step(&dabs, &[], &jobs, &[], &[], dummy, None, preserve_opacity, None, true) {
                self.pending = batch;
                return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, Vec::new(), None);
            }
            meta.push((keys, Vec::new()));
        }
        let mut fused_flush = false;
        if !meta.is_empty() {
            let masks: Vec<Vec<bool>> = {
                let vr = self.vram.as_ref().unwrap();
                meta.iter()
                    .map(|(keys, _)| keys.iter().map(|k| vr.uploaded.contains(k) && self.tile_in_bounds(*k)).collect())
                    .collect()
            };
            let mut lay_hits = Vec::new();
            let mut prev_hits = Vec::new();
            match gpu.vram_poll_hits_flush(&masks, &mut pixels.tiles, &mut lay_hits, &mut prev_hits) {
                Some(true) => fused_flush = true,
                Some(false) => return self.vram_fallback_now(pixels, originals, &*gpu, &mut changed),
                None => {
                    if !gpu.vram_poll_hits(&mut lay_hits, &mut prev_hits) {
                        return self.vram_fallback_now(pixels, originals, &*gpu, &mut changed);
                    }
                }
            }
            {
                let vr = self.vram.as_ref().unwrap();
                for ((keys, _), (lh, _)) in meta.iter().zip(lay_hits.iter().zip(prev_hits.iter())) {
                    for (k, hit) in keys.iter().zip(lh.iter()) {
                        if *hit {
                            changed.insert(*k);
                            originals.entry(*k).or_insert_with(|| vr.base_tiles.get(k).cloned().unwrap_or(None));
                        }
                    }
                }
            }
        }
        if finish {
            let flush_keys: Vec<Key> = {
                let vr = self.vram.as_ref().unwrap();
                changed
                    .iter()
                    .copied()
                    .filter(|k| vr.uploaded.contains(k) && self.tile_in_bounds(*k))
                    .collect()
            };
            if !fused_flush && !flush_keys.is_empty() {
                let flags = vec![false; flush_keys.len()];
                if !gpu.vram_flush(&flush_keys, &flags, &mut pixels.tiles) {
                    return self.vram_fallback_now(pixels, originals, &*gpu, &mut changed);
                }
            }
            self.vram = None;
            gpu.vram_end();
            for k in &flush_keys {
                changed.insert(*k);
            }
            self.wet_finish(pixels, originals, &mut changed, &crate::selection::Selection::default());
        }
        let keys: Vec<Key> = changed.into_iter().collect();
        self.touched.extend(keys.iter().copied());
        VramResult::Done(keys)
    }

    fn paint_mixed_vram(
        &mut self,
        pixels: &mut ColorMap,
        _rgb: [u8; 3],
        preserve_opacity: bool,
        sel: &crate::selection::Selection,
        originals: &mut HashMap<Key, Option<Tile<Px>>>,
        finish: bool,
    ) -> VramResult {
        let softness = 1.0 - self.params.hardness.clamp(0.0, 1.0);
        let wet_now = self.params.wet.filter(|w| w.active());
        let Some(mix) = self.params.mix else {
            self.mixed_live = false;
            if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("vram fallback {}", line!()); }
            return VramResult::Fallback(Vec::new());
        };
        crate::prof::bump_calls();
        let Some(gpu) = crate::tip_gpu::get() else {
            self.vram = None;
            self.mixed_live = false;
            return VramResult::Fallback(Vec::new());
        };
        self.sync_gpu_pattern(&*gpu);
        let mut changed: HashSet<Key> = HashSet::new();
        let mut deferred_fin: Vec<Key> = Vec::new();
        if finish && self.vram.as_ref().is_some_and(|vr| !vr.pending_keys.is_empty()) {
            deferred_fin = self.vram_flush_live(pixels, originals);
        }
        let dirty_cov: Vec<Key> = match self.vram.as_mut() {
            Some(vr) => {
                vr.cov_dirty_set.clear();
                std::mem::take(&mut vr.cov_dirty)
            }
            None => Vec::new(),
        };
        if !dirty_cov.is_empty() {
            let mut keys: Vec<Key> = Vec::new();
            let mut tiles: Vec<&Tile<u16>> = Vec::new();
            for k in dirty_cov {
                if !self.tile_in_bounds(k) {
                    continue;
                }
                if let Some(t) = self.wet_cov.tiles.get(&k) {
                    keys.push(k);
                    tiles.push(t);
                }
            }
            if !keys.is_empty() && !gpu.vram_put_cov(&keys, &tiles) {
                return self.vram_bail(pixels, originals, &*gpu, &mut changed, &[], Vec::new(), None);
            }
        }
        // по пачке: плитки наложения и плитки предпросмотра — чтобы разобрать отметки в конце
        let mut meta: Vec<(Vec<Key>, Vec<Key>)> = Vec::new();
        let cov_new_keys: Vec<Key> = if wet_now.is_some() {
            let _t = crate::prof::T::new(crate::prof::PIGMENT);
            match self.gpu_apply_wet_cov(&*gpu) {
                Some(k) => k,
                None => return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, Vec::new(), None),
            }
        } else {
            Vec::new()
        };
        loop {
            let want = {
                let m = self.mixer.as_mut().unwrap();
                crate::mix::batch_dabs(softness).min(m.batch + 2)
            };
            if self.pending.is_empty() || (!finish && self.pending.len() < want) {
                break;
            }
            // Щетина/мелкие пачки: смеситель раскладывает по одному отпечатку за шаг, и
            // раньше это давало сотни залпов GPU на точку. При тех же условиях (без влажного
            // края/размытия/зерна, по 1 отпечатку в пачке) прогоняем всю пачку одним
            // рабочим блоком — выборка/смеситель/наложение по очереди для каждого отпечатка.
            let viewed_empty = self.vram.as_ref().map_or(true, |vr| vr.viewed.is_empty());
            if wet_now.is_none() && !mix.blur && !mix.blur_only && viewed_empty {
                let mut sim = self.mixer.as_ref().unwrap().clone();
                let brush: [f32; 4] = sim.brush_rgba();
                let mut batches: Vec<[u32; 4]> = Vec::new();
                let mut stages: Vec<[f32; 4]> = Vec::new();
                let mut cnt = 0usize;
                let cap = self.pending.len().min(2048);
                while cnt < cap {
                    let remaining = self.pending.len() - cnt;
                    let want = crate::mix::batch_dabs(softness).min(sim.batch + 2);
                    if !finish && remaining < want {
                        break;
                    }
                    let nb = sim.next_batch(softness).min(remaining);
                    if nb == 0 {
                        break;
                    }
                    let bp = self.pending[cnt].pressure;
                    let st = sim.gpu_stage(nb, bp);
                    batches.push([cnt as u32, nb as u32, 0, 0]);
                    stages.push([st[0], st[1], st[2], 0.0]);
                    cnt += nb;
                }
                let mut dabs: Vec<tip_gpu::TipDab> = Vec::new();
                let mut key_set: HashSet<Key> = HashSet::new();
                let mut ok = cnt > 0;
                if ok {
                    for d in &self.pending[..cnt] {
                        if d.grain.as_ref().is_some_and(|g| g.has_effect()) {
                            ok = false;
                            break;
                        }
                        let Some(gd) = d.gpu_dab() else { ok = false; break };
                        let reach = d.shape.outer() + 1.0;
                        let (x0, x1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
                        let (y0, y1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
                        for ty in y0.div_euclid(TILE)..=y1.div_euclid(TILE) {
                            for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
                                if dab_touches_tile(d, (tx, ty)) {
                                    key_set.insert((tx, ty));
                                }
                            }
                        }
                        dabs.push(gd);
                    }
                }
                if ok && cnt > 0 {
                    let batch: Vec<Pending> = self.pending.drain(..cnt).collect();
                    *self.mixer.as_mut().unwrap() = sim;
                    let mut keys: Vec<Key> = key_set.into_iter().collect();
                    keys.sort_unstable();
                    {
                        let _t = crate::prof::T::new(crate::prof::COV);
                        let new_keys: Vec<Key> = {
                            let vr = self.vram.as_ref().unwrap();
                            keys.iter().copied().filter(|k| !vr.slotted.contains(k)).collect()
                        };
                        if !new_keys.is_empty() && !self.vram_ensure_slots(pixels, &*gpu, &new_keys) {
                            return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, batch, None);
                        }
                        let vr = self.vram.as_mut().unwrap();
                        for k in &keys {
                            vr.uploaded.insert(*k);
                        }
                    }
                    let Some(slot_list) = gpu.vram_slots(&keys) else {
                        return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, batch, None);
                    };
                    let mut tiles_meta: Vec<[u32; 4]> = Vec::with_capacity(keys.len());
                    for (ki, k) in keys.iter().enumerate() {
                        let pk = ((k.1 as u32) << 16) | (k.0 as u32 & 0xffff);
                        tiles_meta.push([pk, slot_list[ki], ki as u32, 0]);
                    }
                    let step_ok = {
                        let _t = crate::prof::T::new(crate::prof::SAMPLE);
                        gpu.vram_step_fused(&dabs, &tiles_meta, &keys, &batches, &stages, brush, preserve_opacity)
                    };
                    if !step_ok {
                        if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("fused step FAILED cnt={}", cnt); }
                        return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, batch, None);
                    }
                    meta.push((keys, Vec::new()));
                    continue;
                }
            }
            let n = {
                let m = self.mixer.as_mut().unwrap();
                m.next_batch(softness).min(self.pending.len())
            };
            if self.pending[..n].iter().any(|d| d.gpu_dab().is_none()) {
                if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("mixed bail: gpu_dab none at {}", line!()); }
                return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, Vec::new(), None);
            }
            let batch: Vec<Pending> = self.pending.drain(..n).collect();
            let dabs: Vec<tip_gpu::TipDab> = batch.iter().filter_map(Pending::gpu_dab).collect();
            let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
            for (idx, d) in batch.iter().enumerate() {
                let reach = d.shape.outer() + 1.0;
                let (x0, x1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
                let (y0, y1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
                for ty in y0.div_euclid(TILE)..=y1.div_euclid(TILE) {
                    for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
                        if !dab_touches_tile(d, (tx, ty)) {
                            continue;
                        }
                        per_tile.entry((tx, ty)).or_default().push(idx);
                    }
                }
            }
            let mut keys: Vec<Key> = per_tile.keys().copied().collect();
            keys.sort_unstable();
            {
                let _t = crate::prof::T::new(crate::prof::COV);
                let new_keys: Vec<Key> = {
                    let vr = self.vram.as_ref().unwrap();
                    keys.iter().copied().filter(|k| !vr.slotted.contains(k)).collect()
                };
                if !new_keys.is_empty() && !self.vram_ensure_slots(pixels, &*gpu, &new_keys) {
                    if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("mixed bail: slots {} new of {} at {}", new_keys.len(), keys.len(), line!()); }
                    return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, batch, None);
                }
                let vr = self.vram.as_mut().unwrap();
                for k in &keys {
                    vr.uploaded.insert(*k);
                }
            }
            let only_blur = mix.blur_only || (mix.blur && mix.blur_by_pressure && batch[0].pressure <= mix.blur_pressure + 1e-6);
            let blur = if mix.blur {
                let kk = if mix.blur_only { (mix.blur_width / 0.5).clamp(0.02, 2.0) * 0.88 } else { 1.0 };
                let size = self.params.diameter_at(batch[0].pressure) * kk;
                let vr = self.vram.as_mut().unwrap();
                vram_blur_build(pixels, &batch, size, vr)
            } else {
                None
            };

            let mixpar = {
                let m = self.mixer.as_ref().unwrap();
                let st = m.gpu_stage(n, batch[0].pressure);
                tip_gpu::VramMix { blend: st[0], dilution: st[1], keep: st[2], brush: m.brush_rgba() }
            };
            let sample_jobs: Vec<tip_gpu::VramJob> = if mix.blur_only && wet_now.is_none() {
                // чистое «Размытие» краску не кладёт: выборка среднего цвета не нужна
                Vec::new()
            } else {
                keys.iter()
                    .map(|k| tip_gpu::VramJob { key: *k, dabs: per_tile[k].clone(), hit: false })
                    .collect()
            };
            let jobs: Vec<tip_gpu::VramJob> = keys
                .iter()
                .map(|k| tip_gpu::VramJob { key: *k, dabs: per_tile[k].clone(), hit: false })
                .collect();
            let sample_view: Vec<bool> = {
                let vr = self.vram.as_ref().unwrap();
                keys.iter().map(|k| vr.viewed.contains(k)).collect()
            };
            let list: Vec<Key> = if wet_now.is_some() {
                let mut seeds: Vec<Key> = jobs.iter().map(|j| j.key).collect();
                seeds.extend(cov_new_keys.iter().copied());
                let mut out = seeds.clone();
                out.extend(gpu.vram_cov_neighbours(&seeds));
                out.sort_unstable();
                out.dedup();
                out
            } else {
                Vec::new()
            };
            if let Some(vr) = self.vram.as_mut() {
                for k in &list {
                    vr.viewed.remove(k);
                }
            }
            let vwet = wet_now.map(|w| tip_gpu::VramWet {
                edge_d: w.edge_distance(),
                wet01: w.wet01(),
                darken: w.darken,
                saturation: w.saturation,
            });
            // предпросмотр — по всем уже загруженным плиткам кромки: лишние плитки без
            // покрытия шейдер пропускает сам (`a_q == 0`), картинка не меняется
            let pkeys: Vec<Key> = if wet_now.is_some() {
                let vr = self.vram.as_ref().unwrap();
                list.iter().copied().filter(|k| vr.uploaded.contains(k)).collect()
            } else {
                Vec::new()
            };
            let step_ok = {
                let _t = crate::prof::T::new(crate::prof::SAMPLE);
                gpu.vram_step(&dabs, &sample_jobs, &jobs, &pkeys, &sample_view, mixpar, vwet, preserve_opacity, blur.as_ref(), !only_blur)
            };
            if !step_ok {
                if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("mixed bail: vram_step {}", line!()); }
                return self.vram_bail(pixels, originals, &*gpu, &mut changed, &meta, batch, None);
            }
            if wet_now.is_some() {
                if let Some(vr) = self.vram.as_mut() {
                    for k in &pkeys {
                        vr.viewed.insert(*k);
                    }
                }
            }
            meta.push((jobs.iter().map(|j| j.key).collect(), pkeys));
            let _ = keys;
        }
        let mut fused_flush = false;
        if !meta.is_empty() && !finish && wet_now.is_none() {
            // Живой смешивающий штрих без влажного края: не ждём видеокарту на каждой
            // точке, а копим отметки и одним ожиданием забираем все плитки в конце кадра.
            let mut uniq: HashSet<Key> = HashSet::new();
            if let Some(vr) = self.vram.as_mut() {
                for (keys, _) in &meta {
                    vr.pending_keys.push(keys.clone());
                    uniq.extend(keys.iter().copied());
                }
            }
            changed.extend(uniq);
            fused_flush = true;
        } else if !meta.is_empty() {
            let _t = crate::prof::T::new(crate::prof::SAMPLE);
            let mut lay_hits = Vec::new();
            let mut prev_hits = Vec::new();
                if !gpu.vram_poll_hits(&mut lay_hits, &mut prev_hits) {
                return self.vram_fallback_now(pixels, originals, &*gpu, &mut changed);
            }
            {
                let vr = self.vram.as_ref().unwrap();
                for ((keys, pkeys), (lh, ph)) in meta.iter().zip(lay_hits.iter().zip(prev_hits.iter())) {
                    for (k, hit) in keys.iter().zip(lh.iter()) {
                        if *hit {
                            changed.insert(*k);
                            originals.entry(*k).or_insert_with(|| vr.base_tiles.get(k).cloned().unwrap_or(None));
                        }
                    }
                    for (k, hit) in pkeys.iter().zip(ph.iter()) {
                        if *hit {
                            changed.insert(*k);
                        }
                    }
                }
            }
            if let Some(lp) = gpu.vram_last_paint() {
                if let Some(m) = self.mixer.as_mut() {
                    m.set_last(Some(lp));
                }
            }
        }
        let changed_keys: Vec<Key> = changed.iter().copied().collect();
        if finish {
            let _t = crate::prof::T::new(crate::prof::FINISH);
            if let Some(w) = wet_now {
                let all: Vec<Key> = {
                    let vr = self.vram.as_ref().unwrap();
                    vr.uploaded.iter().copied().collect()
                };
                if !all.is_empty() {
                    let mut pjobs: Vec<tip_gpu::VramJob> = all
                        .iter()
                        .map(|k| tip_gpu::VramJob { key: *k, dabs: Vec::new(), hit: false })
                        .collect();
                    let vw = tip_gpu::VramWet {
                        edge_d: w.edge_distance(),
                        wet01: w.wet01(),
                        darken: w.darken,
                        saturation: w.saturation,
                    };
                    if !gpu.vram_preview(&mut pjobs, vw) {
                        return self.vram_fallback_now(pixels, originals, &*gpu, &mut changed);
                    }
                }
            }
            let uploaded_originals: Vec<Key> = {
                let vr = self.vram.as_ref().unwrap();
                if wet_now.is_none() {
                    // без влажного края показ берётся из чистой краски: достаточно вернуть
                    // только реально изменённые за штрих плитки (а не все залитые в слоты)
                    originals.keys().copied().filter(|k| vr.uploaded.contains(k)).collect()
                } else {
                    vr.uploaded.iter().copied().collect()
                }
            };
            let flush_keys: Vec<Key> = if wet_now.is_none() {
                // Живые шаги уже вернули изменённые плитки в пределах холста; на отпускании
                // пера остаётся вернуть плитки текущего шага и «хвосты» за холстом, которые
                // живьём не выгружались.
                let vr = self.vram.as_ref().unwrap();
                let mut seen: HashSet<Key> = HashSet::new();
                let mut out: Vec<Key> = Vec::new();
                for k in changed_keys.iter().copied().chain(originals.keys().copied()) {
                    if !vr.uploaded.contains(&k) || !seen.insert(k) {
                        continue;
                    }
                    if changed_keys.contains(&k) || !self.tile_in_bounds(k) {
                        out.push(k);
                    }
                }
                out
            } else {
                uploaded_originals.clone()
            };
            let flags = vec![wet_now.is_some(); flush_keys.len()];
            {
                let _t = crate::prof::T::new(crate::prof::RESTORE);
                if !gpu.vram_flush(&flush_keys, &flags, &mut pixels.tiles) {
                    return self.vram_fallback_now(pixels, originals, &*gpu, &mut changed);
                }
            }
            self.vram = None;
            self.mixed_live = false;
            gpu.vram_end();
            for k in &uploaded_originals {
                changed.insert(*k);
            }
            if wet_now.is_some() {
                // предпросмотр и финал C3 совпадают: view уже итоговая картинка
                self.wet_done = true;
                self.pigment.clear();
                self.gpu_wet_pending.clear();
                self.gpu_wet_sent = 0;
            } else {
                self.wet_finish(pixels, originals, &mut changed, sel);
            }
        } else if !changed.is_empty() && !fused_flush {
            let keys: Vec<Key> = {
                let vr = self.vram.as_ref().unwrap();
                changed_keys
                    .iter()
                    .copied()
                    .filter(|k| vr.uploaded.contains(k) && self.tile_in_bounds(*k))
                    .collect()
            };
            let flags: Vec<bool> = {
                let vr = self.vram.as_ref().unwrap();
                keys.iter().map(|k| vr.viewed.contains(k)).collect()
            };
            let flushed = {
                let _t = crate::prof::T::new(crate::prof::RESTORE);
                gpu.vram_flush(&keys, &flags, &mut pixels.tiles)
            };
            if !flushed {
                return self.vram_fallback_now(pixels, originals, &*gpu, &mut changed);
            }
        }
        changed.extend(deferred_fin);
        if !meta.is_empty() && !finish && wet_now.is_none() && self.vram.is_some() && crate::tip_gpu::live_preview() {
            self.mixed_live = true;
        }
        let keys: Vec<Key> = changed.into_iter().collect();
        self.touched.extend(keys.iter().copied());
        VramResult::Done(keys)
    }

    /// Забрать из видеопамяти плитки, изменённые отложенными шагами живого штриха
    /// (одно общее ожидание GPU на кадр). Возвращает реально изменившиеся плитки.
    pub fn vram_flush_live(&mut self, pixels: &mut ColorMap, originals: &mut HashMap<Key, Option<Tile<Px>>>) -> Vec<Key> {
        let Some(vr) = self.vram.as_ref() else { return Vec::new() };
        if vr.pending_keys.is_empty() {
            return Vec::new();
        }
        let Some(gpu) = crate::tip_gpu::get() else { return Vec::new() };
        let key_lists: Vec<Vec<Key>> = {
            let vr = self.vram.as_mut().unwrap();
            std::mem::take(&mut vr.pending_keys)
        };
        let masks: Vec<Vec<bool>> = {
            let vr = self.vram.as_ref().unwrap();
            key_lists
                .iter()
                .map(|ks| ks.iter().map(|k| vr.uploaded.contains(k) && self.tile_in_bounds(*k)).collect())
                .collect()
        };
        let mut lay_hits = Vec::new();
        let mut prev_hits = Vec::new();
        let mut fused_ok = false;
        match gpu.vram_poll_hits_flush(&masks, &mut pixels.tiles, &mut lay_hits, &mut prev_hits) {
            Some(true) => fused_ok = true,
            Some(false) => return Vec::new(),
            None => {
                if !gpu.vram_poll_hits(&mut lay_hits, &mut prev_hits) {
                    return Vec::new();
                }
            }
        }
        let mut changed: HashSet<Key> = HashSet::new();
        if let Some(vr) = self.vram.as_ref() {
            for (ks, lh) in key_lists.iter().zip(lay_hits.iter()) {
                for (k, hit) in ks.iter().zip(lh.iter()) {
                    if *hit {
                        changed.insert(*k);
                        originals.entry(*k).or_insert_with(|| vr.base_tiles.get(k).cloned().unwrap_or(None));
                    }
                }
            }
        }
        if !fused_ok {
            let keys: Vec<Key> = changed.iter().copied().collect();
            let flags = vec![false; keys.len()];
            let _ = gpu.vram_flush(&keys, &flags, &mut pixels.tiles);
        }
        if let Some(lp) = gpu.vram_last_paint() {
            if let Some(m) = self.mixer.as_mut() {
                m.set_last(Some(lp));
            }
        }
        changed.into_iter().collect()
    }

    /// Разбор отметок попаданий уже поставленных в очередь пачек и сведение штриха на CPU.
    fn vram_settle_pending(&mut self, gpu: &dyn crate::tip_gpu::TipGpu, originals: &mut HashMap<Key, Option<Tile<Px>>>, changed: &mut HashSet<Key>, meta: &[(Vec<Key>, Vec<Key>)]) -> bool {
        if meta.is_empty() {
            return true;
        }
        let mut lay_hits = Vec::new();
        let mut prev_hits = Vec::new();
        if !gpu.vram_poll_hits(&mut lay_hits, &mut prev_hits) {
            return false;
        }
        if let Some(vr) = self.vram.as_ref() {
            for ((keys, pkeys), (lh, ph)) in meta.iter().zip(lay_hits.iter().zip(prev_hits.iter())) {
                for (k, hit) in keys.iter().zip(lh.iter()) {
                    if *hit {
                        changed.insert(*k);
                        originals.entry(*k).or_insert_with(|| vr.base_tiles.get(k).cloned().unwrap_or(None));
                    }
                }
                for (k, hit) in pkeys.iter().zip(ph.iter()) {
                    if *hit {
                        changed.insert(*k);
                    }
                }
            }
        }
        if let Some(lp) = gpu.vram_last_paint() {
            if let Some(m) = self.mixer.as_mut() {
                m.set_last(Some(lp));
            }
        }
        true
    }

    /// Неудача на шаге: разобрать очередь, вернуть пачку в начало (или свёртывать сразу).
    fn vram_bail(&mut self, pixels: &mut ColorMap, originals: &mut HashMap<Key, Option<Tile<Px>>>, gpu: &dyn crate::tip_gpu::TipGpu, changed: &mut HashSet<Key>, meta: &[(Vec<Key>, Vec<Key>)], batch: Vec<Pending>, mixer_snap: Option<crate::mix::Mixer>) -> VramResult {
        if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("vram fallback {}", line!()); }
        let _ = self.vram_settle_pending(gpu, originals, changed, meta);
        if !batch.is_empty() {
            self.vram_restore_batch(batch, mixer_snap);
        }
        let k = self.vram_sync_to_cpu(pixels, originals, gpu);
        self.materialize_cpu_wet();
        VramResult::Fallback(k)
    }

    fn vram_fallback_now(&mut self, pixels: &mut ColorMap, originals: &mut HashMap<Key, Option<Tile<Px>>>, gpu: &dyn crate::tip_gpu::TipGpu, changed: &mut HashSet<Key>) -> VramResult {
        if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("vram fallback {}", line!()); }
        let mut k = self.vram_sync_to_cpu(pixels, originals, gpu);
        self.materialize_cpu_wet();
        k.extend(changed.iter().copied());
        VramResult::Fallback(k)
    }
    /// «Влажный край» смешивающих кистей: готовый мазок один раз пересобирается с фильтром
    /// C3 V1 — кромка распознаётся по покрытию всего мазка (`stroke.a`), краска внутри
    /// пересчитывается по `pooled_over` (ветвь `Phase::Commit`).
    fn wet_finish(
        &mut self,
        pixels: &mut ColorMap,
        originals: &HashMap<Key, Option<Tile<Px>>>,
        changed: &mut HashSet<Key>,
        sel: &crate::selection::Selection,
    ) {
        if self.wet_done {
            return;
        }
        let Some(w) = self.params.wet.filter(|w| w.active()) else { return };
        if self.params.erase || self.params.effect.is_some() || self.params.mix.is_some_and(|m| m.marker) {
            return;
        }
        self.wet_done = true;
        if crate::debug_timing() {
            use std::sync::atomic::Ordering::Relaxed;
            eprintln!("wet_cov: tiles={} full_skip={}", WET_TILES.swap(0, Relaxed), WET_SKIP.swap(0, Relaxed));
        }
        // Живой предпросмотр уже подкрасил плитки краем; на отпускании край тот же, но
        // считается от чистой краски (иначе кромка накладывалась бы дважды).
        let back: Vec<(Key, Tile<Px>)> = self.pigment.drain().collect();
        for (k, p) in back {
            pixels.tiles.insert(k, p);
        }
        let sel_all = sel.mask.tiles.is_empty();
        // плитки мазка — по карте `stroke.a`: `touched` к отпусканию пера уже забрали наружу
        let tiles: HashSet<Key> = self.wet_cov.tiles.keys().chain(changed.iter()).copied().collect();
        // плитки независимы: снимаем их из слоя, пересобираем (на месте, без копии) параллельно
        let mut jobs: Vec<(Key, Option<Tile<Px>>, bool)> = tiles.into_iter().map(|k| (k, pixels.tiles.remove(&k), false)).collect();
        let run = |job: &mut (Key, Option<Tile<Px>>, bool)| {
            let (key, tile, hit) = job;
            let Some(t) = tile else { return };
            let Some(orig) = originals.get(key) else { return };
            let sel_tile = if sel_all { None } else { sel.mask.tiles.get(key) };
            // отпускание пера — ветвь C3 `Phase::Commit`: край тот же, но альфа идёт по
            // `pooled_over`; поэтому в момент записи картинка меняется (как в эталоне)
            *hit = crate::layer::wet_preview_into(t, orig.as_ref(), *key, &self.wet_cov, &w, crate::wetedge::Phase::Commit, sel_tile);
        };
        if jobs.len() < 32 {
            jobs.iter_mut().for_each(run);
        } else {
            crate::par::for_each(&mut jobs, run);
        }
        for (key, tile, hit) in jobs {
            if let Some(t) = tile {
                pixels.tiles.insert(key, t);
            }
            if hit {
                changed.insert(key);
            }
        }
    }
}

/// Запас растушёвки: радиус, точки (с предумножением), прошлая точка кисти.
type SmudgeState = (i32, Vec<[f32; 4]>, (f32, f32));

/// Коэффициенты растушёвки, подобранные по живой SAI 2026 (`paint-brush/tests/smudge_live.rs`):
/// отпечаток 0,87 размера; сдвиг под отпечатком — 0,83·плотность·покрытие шага; запас смешивается
/// с холстом на 0,22·плотность·покрытие и подхватывает холст на 0,7.
const SMUDGE_DAB: f32 = 0.87;
const SMUDGE_MOVE: f32 = 0.833;
const SMUDGE_CARRY: f32 = 0.222;
const SMUDGE_PICKUP: f32 = 0.7;

impl Stroke {
    /// Растушёвка: каждый отпечаток сдвигает пиксели под собой вдоль хода кисти на долю шага и
    /// смешивает их с запасом, который едет вместе с кистью.
    fn paint_smudge(&mut self, pixels: &mut ColorMap, rgb: [u8; 3], preserve_opacity: bool, sel: &crate::selection::Selection, originals: &mut HashMap<Key, Option<Tile<Px>>>) -> Vec<Key> {
        let Some(mix) = self.params.mix else { return Vec::new() };
        let softness = 1.0 - self.params.hardness.clamp(0.0, 1.0);
        let dabs: Vec<Pending> = std::mem::take(&mut self.pending);
        let mut changed: HashSet<Key> = HashSet::new();
        let one = ONE as f32;
        let brush = [rgb[0] as f32 / 255.0 * one, rgb[1] as f32 / 255.0 * one, rgb[2] as f32 / 255.0 * one, one];
        for d in dabs {
            let diameter = self.params.diameter_at(d.pressure) * SMUDGE_DAB;
            let dab = Dab::new(DabInput { diameter, softness, density: 1.0, density_factor: 1.0, density_scale: 1.0, flat: false, ver1: false, blot: false, taper: 0.0, amplify: 0.0, amplify_by_pressure: false });
            let density = self.params.density_at(d.pressure);
            let r = dab.outer().ceil() as i32 + 1;
            let n = (2 * r + 1) as usize;
            let (cx, cy) = (d.x.floor() as i32, d.y.floor() as i32);
            // запас — заново, если кисть только началась или размер сменился
            let fresh = self.smudge.as_ref().is_none_or(|s| s.0 != r);
            if fresh {
                let carry = pixels.read_rect(cx - r, cy - r, n, n).into_iter().map(|p| p.map(|v| v as f32)).collect();
                self.smudge = Some((r, carry, (d.x, d.y)));
                continue;
            }
            let (_, carry, last) = self.smudge.as_mut().unwrap();
            let (mx, my) = (d.x - last.0, d.y - last.1);
            *last = (d.x, d.y);
            // снимок области под отпечатком (с запасом на сдвиг)
            let pad = r + (mx.abs().max(my.abs()).ceil() as i32) + 2;
            let (sx0, sy0, sn) = (cx - pad, cy - pad, (2 * pad + 1) as usize);
            // снимок и доля выделения — плотными буферами, прямоугольником плиток, а не поиском
            // плитки на каждую точку; прежнее значение точки — из того же снимка (каждая точка
            // отпечатка пишется один раз, до записи она равна снимку)
            let raw = pixels.read_rect(sx0, sy0, sn, sn);
            let snap: Vec<[f32; 4]> = raw.iter().map(|p| p.map(|v| v as f32)).collect();
            let sel_rect: Option<Vec<u16>> = (!sel.mask.tiles.is_empty()).then(|| sel.mask.read_rect(sx0, sy0, sn, sn));
            let mut writes: Vec<(i32, i32, Px)> = Vec::new();
            let sample = |x: f32, y: f32| -> [f32; 4] {
                let (fx, fy) = (x - 0.5, y - 0.5);
                let (x0, y0) = (fx.floor(), fy.floor());
                let (tx, ty) = (fx - x0, fy - y0);
                let at = |xx: i32, yy: i32| -> [f32; 4] {
                    let (u, v) = ((xx - sx0).clamp(0, sn as i32 - 1) as usize, (yy - sy0).clamp(0, sn as i32 - 1) as usize);
                    snap[v * sn + u]
                };
                let (a, b, c, e) = (at(x0 as i32, y0 as i32), at(x0 as i32 + 1, y0 as i32), at(x0 as i32, y0 as i32 + 1), at(x0 as i32 + 1, y0 as i32 + 1));
                std::array::from_fn(|k| (a[k] * (1.0 - tx) + b[k] * tx) * (1.0 - ty) + (c[k] * (1.0 - tx) + e[k] * tx) * ty)
            };
            let color = if mix.smudge_color > 0.0 && d.pressure > mix.smudge_uncolor { mix.smudge_color } else { 0.0 };
            for (j, kk) in carry.iter_mut().enumerate() {
                let (u, v) = (j as i32 % n as i32 - r, j as i32 / n as i32 - r);
                let (x, y) = (cx + u, cy + v);
                let dist = (((x as f32 + 0.5) - d.x).powi(2) + ((y as f32 + 0.5) - d.y).powi(2)).sqrt();
                let cov = dab.coverage(dist);
                if cov <= 0.0 {
                    continue;
                }
                let si = (y - sy0) as usize * sn + (x - sx0) as usize;
                let s = sel_rect.as_ref().map_or(one, |m| m[si] as f32) / one;
                if s <= 0.0 {
                    continue;
                }
                let m = (cov * density * SMUDGE_MOVE).min(1.0) * s;
                let mut px = sample(x as f32 + 0.5 - m * mx, y as f32 + 0.5 - m * my);
                let mb = (cov * density * SMUDGE_CARRY).min(1.0) * s;
                let before = px;
                for c in 0..4 {
                    px[c] += (kk[c] - px[c]) * mb;
                    kk[c] += (before[c] - kk[c]) * SMUDGE_PICKUP;
                }
                if color > 0.0 {
                    let mc = (cov * density * color).min(1.0) * s;
                    for c in 0..4 {
                        px[c] += (brush[c] - px[c]) * mc;
                    }
                }
                let old = raw[si];
                let mut out: Px = std::array::from_fn(|c| px[c].round().clamp(0.0, one) as u16);
                out[3] = out[3].max(out[0]).max(out[1]).max(out[2]);
                if preserve_opacity {
                    // непрозрачность прежняя, цвет — новый
                    let a = old[3] as f32;
                    let na = (out[3] as f32).max(1.0);
                    for v in out.iter_mut().take(3) {
                        *v = (*v as f32 * a / na).round().clamp(0.0, a) as u16;
                    }
                    out[3] = old[3];
                }
                if out == old {
                    continue;
                }
                writes.push((x, y, out));
            }
            // запись — после прохода (точки разные, порядок не важен); по плитке за раз
            writes.sort_unstable_by_key(|&(x, y, _)| key_of(x, y));
            for group in writes.chunk_by(|a, b| key_of(a.0, a.1) == key_of(b.0, b.1)) {
                let key = key_of(group[0].0, group[0].1);
                if changed.insert(key) {
                    originals.entry(key).or_insert_with(|| pixels.tiles.get(&key).cloned());
                }
                let tile = pixels.tile_mut(key);
                for &(x, y, out) in group {
                    tile.0[index_of(x, y)] = out;
                }
            }
        }
        let keys: Vec<Key> = changed.into_iter().collect();
        self.touched.extend(keys.iter().copied());
        keys
    }
}

impl Stroke {
    /// «小p» на видеокарте: размытие (если включено), перенос запаса и цвет кисти по всем
    /// отпечаткам пачки, предпросмотр влажного края — одним пакетом команд, без ожидания.
    fn paint_mix_xiaop_vram(
        &mut self,
        pixels: &mut ColorMap,
        rgb: [u8; 3],
        preserve_opacity: bool,
        sel: &crate::selection::Selection,
        originals: &mut HashMap<Key, Option<Tile<Px>>>,
        finish: bool,
    ) -> VramResult {
        let Some(mix) = self.params.mix else { return VramResult::Fallback(Vec::new()) };
        let wet_now = self.params.wet.filter(|w| w.active());
        crate::prof::bump_calls();
        let Some(gpu) = crate::tip_gpu::get() else {
            self.vram = None;
            return VramResult::Fallback(Vec::new());
        };
        self.sync_gpu_pattern(&*gpu);
        let mut changed: HashSet<Key> = HashSet::new();
        let dirty_cov: Vec<Key> = match self.vram.as_mut() {
            Some(vr) => {
                vr.cov_dirty_set.clear();
                std::mem::take(&mut vr.cov_dirty)
            }
            None => Vec::new(),
        };
        if !dirty_cov.is_empty() {
            let mut keys: Vec<Key> = Vec::new();
            let mut tiles: Vec<&Tile<u16>> = Vec::new();
            for k in dirty_cov {
                if !self.tile_in_bounds(k) {
                    continue;
                }
                if let Some(t) = self.wet_cov.tiles.get(&k) {
                    keys.push(k);
                    tiles.push(t);
                }
            }
            if !keys.is_empty() && !gpu.vram_put_cov(&keys, &tiles) {
                return self.xiaop_vram_fail(pixels, originals, &*gpu, &mut changed, &[]);
            }
        }
        let cov_new_keys: Vec<Key> = if wet_now.is_some() {
            let _t = crate::prof::T::new(crate::prof::PIGMENT);
            match self.gpu_apply_wet_cov(&*gpu) {
                Some(k) => k,
                None => return self.xiaop_vram_fail(pixels, originals, &*gpu, &mut changed, &[]),
            }
        } else {
            Vec::new()
        };
        let batch: Vec<Pending> = std::mem::take(&mut self.pending);
        let mut meta_p: Vec<Vec<Key>> = Vec::new();
        if !batch.is_empty() {
            let mut dabs: Vec<tip_gpu::TipDab> = Vec::with_capacity(batch.len());
            let mut all_ok = true;
            for b in &batch {
                match b.gpu_dab() {
                    Some(d) => dabs.push(d),
                    None => {
                        all_ok = false;
                        break;
                    }
                }
            }
            if !all_ok {
                self.vram_restore_batch(batch, None);
                return self.xiaop_vram_fail(pixels, originals, &*gpu, &mut changed, &meta_p);
            }
            let paint: [f32; 4] = [rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0, 1.0];
            let pressured = mix.blend_by_pressure || mix.blur_by_pressure;
            let r = (self.params.size.max(1.0) * 0.5).ceil() as i32 + 2;
            let side = (2 * r + 1) as u32;
            let fresh = self.vram.as_ref().is_some_and(|vr| vr.xiaop_r != Some(r));
            let mut init: Option<tip_gpu::VramXiaopInit> = None;
            if fresh {
                let cx0 = dabs[0].x.floor() as i32;
                let cy0 = dabs[0].y.floor() as i32;
                let (wx0, wy0) = (cx0 - r, cy0 - r);
                let tx0 = wx0.div_euclid(TILE);
                let tx1 = (wx0 + side as i32 - 1).div_euclid(TILE);
                let ty0 = wy0.div_euclid(TILE);
                let ty1 = (wy0 + side as i32 - 1).div_euclid(TILE);
                let mut win_keys: Vec<Key> = Vec::new();
                for ty in ty0..=ty1 {
                    for tx in tx0..=tx1 {
                        win_keys.push((tx, ty));
                    }
                }
                if !self.vram_ensure_slots(pixels, &*gpu, &win_keys) {
                    self.vram_restore_batch(batch, None);
                    return self.xiaop_vram_fail(pixels, originals, &*gpu, &mut changed, &meta_p);
                }
                init = Some(tip_gpu::VramXiaopInit { wx0, wy0, side });
            }
            let only_blur = mix.blur && mix.blur_by_pressure && batch[0].pressure <= mix.blur_pressure + 1e-6;
            let mut par: Vec<tip_gpu::VramXiaopDab> = Vec::with_capacity(batch.len());
            for (idx, d) in batch.iter().enumerate() {
                let press = d.pressure;
                let mut f = 1.0f32;
                if pressured {
                    if mix.blur_by_pressure {
                        let t = mix.blur_pressure.clamp(0.0, 1.0);
                        let p = press.clamp(0.0, 1.0);
                        let mut g = if t < 1.0 && p >= t { (p - t) / (1.0 - t) } else { 0.0 };
                        if mix.blend_by_pressure {
                            g *= if p > 1e-6 { crate::brush::pressure_curve(p, mix.pressure_blending) / p } else { 0.0 };
                        }
                        f = g;
                    } else if mix.blend_by_pressure {
                        f = crate::brush::pressure_curve(press, mix.pressure_blending);
                    }
                    f = f.clamp(0.0, 1.0);
                }
                let mut strength = (mix.blending * 10.0 * if pressured { 1.0 - f } else { 1.0 }).max(0.0);
                let mut colour = if pressured { f } else { 1.0 };
                if only_blur {
                    strength = 0.0;
                    colour = 0.0;
                }
                let keep = strength.clamp(0.0, 1.0);
                let cx = dabs[idx].x.floor() as i32;
                let cy = dabs[idx].y.floor() as i32;
                par.push(tip_gpu::VramXiaopDab { strength, keep, colour, opacity: d.opacity, paint, wx0: cx - r, wy0: cy - r, side });
            }
            let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
            for (idx, d) in batch.iter().enumerate() {
                let reach = d.shape.outer() + 1.0;
                let (dx0, dx1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
                let (dy0, dy1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
                if dx1 <= dx0 || dy1 <= dy0 {
                    continue;
                }
                for ty in dy0.div_euclid(TILE)..=(dy1 - 1).div_euclid(TILE) {
                    for tx in dx0.div_euclid(TILE)..=(dx1 - 1).div_euclid(TILE) {
                        per_tile.entry((tx, ty)).or_default().push(idx);
                    }
                }
            }
            let mut keys: Vec<Key> = per_tile.keys().copied().collect();
            keys.sort_unstable();
            {
                let new_keys: Vec<Key> = {
                    let vr = self.vram.as_ref().unwrap();
                    keys.iter().copied().filter(|k| !vr.slotted.contains(k)).collect()
                };
                if !new_keys.is_empty() && !self.vram_ensure_slots(pixels, &*gpu, &new_keys) {
                    self.vram_restore_batch(batch, None);
                    return self.xiaop_vram_fail(pixels, originals, &*gpu, &mut changed, &meta_p);
                }
                let vr = self.vram.as_mut().unwrap();
                for k in &keys {
                    vr.uploaded.insert(*k);
                }
            }
            let blur = if mix.blur {
                let kk = if mix.blur_only { (mix.blur_width / 0.5).clamp(0.02, 2.0) * 0.88 } else { 1.0 };
                let size = self.params.diameter_at(batch[0].pressure) * kk;
                let vr = self.vram.as_mut().unwrap();
                vram_blur_build(pixels, &batch, size, vr)
            } else {
                None
            };
            let jobs: Vec<tip_gpu::VramJob> = keys
                .iter()
                .map(|k| tip_gpu::VramJob { key: *k, dabs: per_tile[k].clone(), hit: false })
                .collect();
            let list: Vec<Key> = if wet_now.is_some() {
                let mut seeds: Vec<Key> = jobs.iter().map(|j| j.key).collect();
                seeds.extend(cov_new_keys.iter().copied());
                let mut out = seeds.clone();
                out.extend(gpu.vram_cov_neighbours(&seeds));
                out.sort_unstable();
                out.dedup();
                out
            } else {
                Vec::new()
            };
            if let Some(vr) = self.vram.as_mut() {
                for k in &list {
                    vr.viewed.remove(k);
                }
            }
            let vwet = wet_now.map(|w| tip_gpu::VramWet {
                edge_d: w.edge_distance(),
                wet01: w.wet01(),
                darken: w.darken,
                saturation: w.saturation,
            });
            let pkeys: Vec<Key> = if wet_now.is_some() {
                let vr = self.vram.as_ref().unwrap();
                list.iter().copied().filter(|k| vr.slotted.contains(k)).collect()
            } else {
                Vec::new()
            };
            let step_ok = {
                let _t = crate::prof::T::new(crate::prof::SAMPLE);
                gpu.vram_xiaop_step(&dabs, &par, init, blur.as_ref(), &jobs, &pkeys, vwet, preserve_opacity)
            };
            if !step_ok {
                self.vram_restore_batch(batch, None);
                return self.xiaop_vram_fail(pixels, originals, &*gpu, &mut changed, &meta_p);
            }
            if fresh {
                if let Some(vr) = self.vram.as_mut() {
                    vr.xiaop_r = Some(r);
                }
            }
            if wet_now.is_some() {
                let vr = self.vram.as_mut().unwrap();
                for k in &pkeys {
                    vr.viewed.insert(*k);
                }
            }
            meta_p.push(pkeys);
        }
        if !meta_p.is_empty() {
            let _t = crate::prof::T::new(crate::prof::SAMPLE);
            let mut dirty: Vec<Key> = Vec::new();
            let mut prev: Vec<bool> = Vec::new();
            if !gpu.vram_poll_xiaop(&mut dirty, &mut prev) {
                return self.xiaop_vram_fallback_now(pixels, originals, &*gpu, &mut changed);
            }
            {
                let vr = self.vram.as_ref().unwrap();
                for k in dirty {
                    changed.insert(k);
                    originals.entry(k).or_insert_with(|| vr.base_tiles.get(&k).cloned().unwrap_or(None));
                }
                let mut off = 0usize;
                for pks in meta_p.iter() {
                    for (i, k) in pks.iter().enumerate() {
                        if prev.get(off + i).copied().unwrap_or(false) {
                            changed.insert(*k);
                        }
                    }
                    off += pks.len();
                }
            }
        }
        let changed_keys: Vec<Key> = changed.iter().copied().collect();
        if finish {
            let _t = crate::prof::T::new(crate::prof::FINISH);
            if let Some(w) = wet_now {
                let all: Vec<Key> = {
                    let vr = self.vram.as_ref().unwrap();
                    vr.uploaded.iter().copied().collect()
                };
                if !all.is_empty() {
                    let mut pjobs: Vec<tip_gpu::VramJob> = all.iter().map(|k| tip_gpu::VramJob { key: *k, dabs: Vec::new(), hit: false }).collect();
                    let vw = tip_gpu::VramWet { edge_d: w.edge_distance(), wet01: w.wet01(), darken: w.darken, saturation: w.saturation };
                    if !gpu.vram_preview(&mut pjobs, vw) {
                        return self.xiaop_vram_fallback_now(pixels, originals, &*gpu, &mut changed);
                    }
                }
            }
            let uploaded_originals: Vec<Key> = {
                let vr = self.vram.as_ref().unwrap();
                if wet_now.is_none() {
                    originals.keys().copied().filter(|k| vr.slotted.contains(k)).collect()
                } else {
                    vr.uploaded.iter().copied().collect()
                }
            };
            let flags = vec![wet_now.is_some(); uploaded_originals.len()];
            {
                let _t = crate::prof::T::new(crate::prof::RESTORE);
                gpu.vram_flush(&uploaded_originals, &flags, &mut pixels.tiles);
            }
            self.vram = None;
            self.mixed_live = false;
            gpu.vram_end();
            for k in &uploaded_originals {
                changed.insert(*k);
            }
            if wet_now.is_some() {
                self.wet_done = true;
                self.pigment.clear();
                self.gpu_wet_pending.clear();
                self.gpu_wet_sent = 0;
            } else {
                self.wet_finish(pixels, originals, &mut changed, sel);
            }
        } else if !changed.is_empty() {
            let keys: Vec<Key> = {
                let vr = self.vram.as_ref().unwrap();
                changed_keys
                    .iter()
                    .copied()
                    .filter(|k| vr.slotted.contains(k) && self.tile_in_bounds(*k))
                    .collect()
            };
            let flags: Vec<bool> = {
                let vr = self.vram.as_ref().unwrap();
                keys.iter().map(|k| vr.viewed.contains(k)).collect()
            };
            let flushed = {
                let _t = crate::prof::T::new(crate::prof::RESTORE);
                gpu.vram_flush(&keys, &flags, &mut pixels.tiles)
            };
            if !flushed {
                return self.xiaop_vram_fallback_now(pixels, originals, &*gpu, &mut changed);
            }
        }
        let keys: Vec<Key> = changed.into_iter().collect();
        self.touched.extend(keys.iter().copied());
        VramResult::Done(keys)
    }

    /// Разобрать отметки шагов «小p» в видеопамяти перед откатом на процессор.
    fn xiaop_settle(&mut self, gpu: &dyn crate::tip_gpu::TipGpu, originals: &mut HashMap<Key, Option<Tile<Px>>>, changed: &mut HashSet<Key>, meta_p: &[Vec<Key>]) -> bool {
        if meta_p.is_empty() {
            return true;
        }
        let mut dirty: Vec<Key> = Vec::new();
        let mut prev: Vec<bool> = Vec::new();
        if !gpu.vram_poll_xiaop(&mut dirty, &mut prev) {
            return false;
        }
        if let Some(vr) = self.vram.as_ref() {
            for k in dirty {
                changed.insert(k);
                originals.entry(k).or_insert_with(|| vr.base_tiles.get(&k).cloned().unwrap_or(None));
            }
            let mut off = 0usize;
            for pks in meta_p {
                for (i, k) in pks.iter().enumerate() {
                    if prev.get(off + i).copied().unwrap_or(false) {
                        changed.insert(*k);
                    }
                }
                off += pks.len();
            }
        }
        true
    }

    fn xiaop_vram_fail(&mut self, pixels: &mut ColorMap, originals: &mut HashMap<Key, Option<Tile<Px>>>, gpu: &dyn crate::tip_gpu::TipGpu, changed: &mut HashSet<Key>, meta_p: &[Vec<Key>]) -> VramResult {
        if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("vram fallback xiaop {}", line!()); }
        let _ = self.xiaop_settle(gpu, originals, changed, meta_p);
        let k = self.vram_sync_to_cpu(pixels, originals, gpu);
        self.materialize_cpu_wet();
        let mut keys: Vec<Key> = changed.iter().copied().collect();
        keys.extend(k);
        VramResult::Fallback(keys)
    }

    fn xiaop_vram_fallback_now(&mut self, pixels: &mut ColorMap, originals: &HashMap<Key, Option<Tile<Px>>>, gpu: &dyn crate::tip_gpu::TipGpu, changed: &mut HashSet<Key>) -> VramResult {
        if std::env::var_os("PAINT_VRAM_DEBUG").is_some() { eprintln!("vram fallback xiaop {}", line!()); }
        let mut keys = self.vram_sync_to_cpu(pixels, originals, gpu);
        self.materialize_cpu_wet();
        keys.extend(changed.iter().copied());
        VramResult::Fallback(keys)
    }
}

/// «小p» (PhotoCraft 混合 v1, перенос краски): запас предумноженной краски окна `(2r+1)²`
/// и плотные рабочие буферы пересечения отпечатка с окном.
struct XiaopState {
    r: i32,
    /// Запас, предумноженный 0..=1, сторона `side`.
    carry: Vec<[f32; 4]>,
    /// Пиксели пересечения (строки × `cols`).
    win: Vec<Px>,
    /// Покрытие отпечатка в точке (с выделением и непрозрачностью), 0..=1.
    cov: Vec<f32>,
    /// Точка изменена подмешиванием запаса.
    mark: Vec<u8>,
}

impl XiaopState {
    fn new(r: i32, side: usize) -> Self {
        let n = side * side;
        Self { r, carry: vec![[0.0; 4]; n], win: vec![[0; 4]; n], cov: vec![0.0; n], mark: vec![0; n] }
    }
}

/// Указатель для потоков пула, пишущих в непересекающиеся строки (см. `crate::par`).
#[derive(Clone, Copy)]
struct RowPtr<T>(*mut T);
// SAFETY: строки не пересекаются, доступ к каждой — только у одной задачи; буфер жив, пока
// идёт `for_each` (он ждёт все задачи до возврата).
unsafe impl<T> Send for RowPtr<T> {}
unsafe impl<T> Sync for RowPtr<T> {}

impl Stroke {
    /// «小p» (PhotoCraft 混合 v1 — перенос краски). Каждый отпечаток подхватывает краску в
    /// окно `(2r+1)²`, подмешивает запас в холст с силой `blending × 10 × (1 − нажим)` и кладёт
    /// поверх свой цвет с весом `нажим` (как в режиме SAI: слабый нажим тянет холст, сильный
    /// выводит цвет кисти поверх смешивания). Размытие и «влажный край» — как у смешивающих кистей SAI.
    fn paint_mix_xiaop(
        &mut self,
        pixels: &mut ColorMap,
        rgb: [u8; 3],
        preserve_opacity: bool,
        sel: &crate::selection::Selection,
        originals: &mut HashMap<Key, Option<Tile<Px>>>,
        finish: bool,
    ) -> Vec<Key> {
        let Some(mix) = self.params.mix else { return Vec::new() };
        let mut changed: HashSet<Key> = HashSet::new();
        let wet_now = self.params.wet.filter(|w| w.active());
        let _t_total = crate::prof::T::new(crate::prof::TOTAL);
        crate::prof::bump_calls();
        if self.vram.is_none() {
            self.materialize_wet_cov_cpu();
        }
        if !self.cov_queue.is_empty() {
            for placed in std::mem::take(&mut self.cov_queue) {
                add_to_wet_cov(&mut self.wet_cov, &self.hard_mask, &placed, &mut self.wet_full, self.bounds);
            }
        }
        let batch: Vec<Pending> = std::mem::take(&mut self.pending);
        if !batch.is_empty() {
            let keys: Vec<Key> = if wet_now.is_some() { batch_tiles(&batch) } else { Vec::new() };
            let list: Vec<Key> = if wet_now.is_some() {
                crate::wetedge::with_neighbours(keys.iter().copied().collect(), &self.wet_cov)
            } else {
                Vec::new()
            };
            for k in &list {
                if let Some(p) = self.pigment.get(k) {
                    pixels.tiles.insert(*k, p.clone());
                }
            }
            let mut local: HashSet<Key> = HashSet::new();
            if mix.blur {
                let k = if mix.blur_only { (mix.blur_width / 0.5).clamp(0.02, 2.0) * 0.88 } else { 1.0 };
                let size = self.params.diameter_at(batch[0].pressure) * k;
                water_blur(pixels, &batch, &self.hard_mask, size, sel, originals, &mut local, &mut self.level_cache, None);
                for key in keys.iter().chain(local.iter()) {
                    for level in 0..=3 {
                        self.level_cache.remove(&(level, *key));
                    }
                }
                changed.extend(local.iter().copied());
            }
            let paint: [f64; 4] = [rgb[0] as f64 / 255.0, rgb[1] as f64 / 255.0, rgb[2] as f64 / 255.0, 1.0];
            // Как в режиме SAI: у размывающей кисти при нажиме не выше порога размытия —
            // только размытие, без переноса запаса и цвета (иначе запас стирал бы размытое).
            let only_blur = mix.blur && mix.blur_by_pressure && batch[0].pressure <= mix.blur_pressure + 1e-6;
            if !only_blur {
                for d in &batch {
                    self.xiaop_dab(d, &mix, pixels, paint, preserve_opacity, sel, originals, &mut changed);
                }
            }
            if let Some(w) = wet_now {
                // чистая краска (без кромки) — в `pigment`, затем живой предпросмотр кромки
                for k in changed.iter().chain(list.iter()) {
                    if let Some(t) = pixels.tiles.get(k) {
                        self.pigment.insert(*k, t.clone());
                    }
                }
                let mut todo: Vec<Key> = list;
                preview_keys(pixels, &mut todo, &self.wet_cov, &w, sel, originals, &mut changed, None);
            }
        }
        if finish {
            let _t = crate::prof::T::new(crate::prof::FINISH);
            self.wet_finish(pixels, originals, &mut changed, sel);
            self.pigment.clear();
        }
        let keys: Vec<Key> = changed.into_iter().collect();
        self.touched.extend(keys.iter().copied());
        keys
    }

    /// Один отпечаток «小p»: подхват/подмешивание запаса в окне и опускание цвета кисти.
    #[allow(clippy::too_many_arguments, reason = "внутренняя функция горячего цикла: параметры раздельно")]
    fn xiaop_dab(
        &mut self,
        d: &Pending,
        mix: &crate::mix::MixParams,
        pixels: &mut ColorMap,
        paint: [f64; 4],
        preserve_opacity: bool,
        sel: &crate::selection::Selection,
        originals: &mut HashMap<Key, Option<Tile<Px>>>,
        changed: &mut HashSet<Key>,
    ) {
        // PhotoCraft: ползунок 100 % = 10 (MIX_STRENGTH_SCALE). Нажим — как в режиме SAI:
        // слабый нажим тянет краску холста (перенос сильнее), сильный — гасит перенос
        // и выводит цвет кисти поверх смешивания.
        const SCALE: f32 = 10.0;
        let one = ONE as f32;
        let pressured = mix.blend_by_pressure || mix.blur_by_pressure;
        let mut f = 1.0f32;
        if pressured {
            if mix.blur_by_pressure {
                // Как в режиме SAI: порог размытия даёт величину, «нажим на смешивание»
                // (кривая / p) — форму; при пороге 0 совпадает с одним нажимом на смешивание.
                let t = mix.blur_pressure.clamp(0.0, 1.0);
                let p = d.pressure.clamp(0.0, 1.0);
                let mut g = if t < 1.0 && p >= t { (p - t) / (1.0 - t) } else { 0.0 };
                if mix.blend_by_pressure {
                    g *= if p > 1e-6 {
                        crate::brush::pressure_curve(p, mix.pressure_blending) / p
                    } else {
                        0.0
                    };
                }
                f = g;
            } else if mix.blend_by_pressure {
                f = crate::brush::pressure_curve(d.pressure, mix.pressure_blending);
            }
            f = f.clamp(0.0, 1.0);
        }
        let strength = (mix.blending * SCALE * if pressured { 1.0 - f } else { 1.0 }).max(0.0);
        let colour = if pressured { f } else { 1.0 };
        let (cx, cy) = (d.x.floor() as i32, d.y.floor() as i32);
        let r = (self.params.size.max(1.0) * 0.5).ceil() as i32 + 2;
        let side = (2 * r + 1) as usize;
        let fresh = self.xiaop.as_ref().is_none_or(|s| s.r != r);
        if fresh {
            let mut st = XiaopState::new(r, side);
            let raw = pixels.read_rect(cx - r, cy - r, side, side);
            let k = 1.0 / one;
            for (dst, p) in st.carry.iter_mut().zip(raw) {
                *dst = [p[0] as f32 * k, p[1] as f32 * k, p[2] as f32 * k, p[3] as f32 * k];
            }
            self.xiaop = Some(st);
        }
        let mask = &self.hard_mask;
        let Some(st) = self.xiaop.as_mut() else { return };
        let (wx0, wy0) = (cx - r, cy - r);
        let reach = d.shape.outer() + 1.0;
        let (dx0, dx1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
        let (dy0, dy1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
        let sel_all = sel.mask.tiles.is_empty();
        let op = if matches!(d.shape, Shape::Stamp(..)) { d.opacity } else { d.shape.opacity() };
        // 1) подхват и подмешивание запаса в окне
        let (ix0, ix1) = (dx0.max(wx0), dx1.min(wx0 + side as i32));
        let (iy0, iy1) = (dy0.max(wy0), dy1.min(wy0 + side as i32));
        if ix0 < ix1 && iy0 < iy1 && strength > 0.0001 {
            let (cols, rows) = ((ix1 - ix0) as usize, (iy1 - iy0) as usize);
            let need = cols * rows;
            st.win.clear();
            st.win.extend_from_slice(&pixels.read_rect(ix0, iy0, cols, rows));
            st.cov.clear();
            st.cov.resize(need, 0.0);
            st.mark.clear();
            st.mark.resize(need, 0);
            let sel_win: Option<Vec<u16>> = (!sel_all).then(|| sel.mask.read_rect(ix0, iy0, cols, rows));
            {
                let cov = &mut st.cov;
                let sel_all_f = sel_all;
                for_rows(d, mask, iy0..iy1, ix0..ix1, |y, ra, rb, covs| {
                    let row = (y - iy0) as usize * cols;
                    for x in ra..=rb {
                        let s = if sel_all_f { one } else { sel_win.as_ref().map_or(0.0, |m| m[row + (x - ix0) as usize] as f32) };
                        let a = covs[(x - ra) as usize] * s / one * op;
                        if a > 0.0 {
                            cov[row + (x - ix0) as usize] = a;
                        }
                    }
                });
            }
            let keep = strength.clamp(0.0, 1.0);
            let win_p = RowPtr(st.win.as_mut_ptr());
            let cov_p = RowPtr(st.cov.as_ptr() as *mut f32);
            let carry_p = RowPtr(st.carry.as_mut_ptr());
            let mark_p = RowPtr(st.mark.as_mut_ptr());
            let carry_off = (iy0 - wy0) as usize * side + (ix0 - wx0) as usize;
            let mut jobs: Vec<usize> = (0..rows).collect();
            crate::par::for_each(&mut jobs, |j| {
                let jj = *j;
                let (win_p, cov_p, carry_p, mark_p) = (win_p, cov_p, carry_p, mark_p);
                // SAFETY: строка jj — своя у каждой задачи; куски буферов не пересекаются,
                // буферы живы до конца `for_each`.
                unsafe {
                    let win = std::slice::from_raw_parts_mut(win_p.0.add(jj * cols), cols);
                    let cov = std::slice::from_raw_parts(cov_p.0.add(jj * cols), cols);
                    let carry = std::slice::from_raw_parts_mut(carry_p.0.add(carry_off + jj * side), cols);
                    let mark = std::slice::from_raw_parts_mut(mark_p.0.add(jj * cols), cols);
                    for x in 0..cols {
                        let k = (cov[x] * strength).clamp(0.0, 1.0);
                        let old = win[x];
                        let mut px = [old[0] as f32 / one, old[1] as f32 / one, old[2] as f32 / one, old[3] as f32 / one];
                        let c = &mut carry[x];
                        if k > 0.0 {
                            for ch in 0..4 {
                                px[ch] += (c[ch] - px[ch]) * k;
                            }
                            let mut out: Px = px.map(|v| (v.clamp(0.0, 1.0) * one).round() as u16);
                            let a = out[3].max(out[0]).max(out[1]).max(out[2]);
                            out[3] = a;
                            if preserve_opacity {
                                let oa = old[3] as f32;
                                let na = (out[3] as f32).max(1.0);
                                for v in out.iter_mut().take(3) {
                                    *v = (*v as f32 * oa / na).round().clamp(0.0, oa) as u16;
                                }
                                out[3] = old[3];
                            }
                            if out != old {
                                win[x] = out;
                                mark[x] = 1;
                            }
                        }
                        if keep < 1.0 {
                            for ch in 0..4 {
                                c[ch] = c[ch] * keep + px[ch] * (1.0 - keep);
                            }
                        }
                    }
                }
            });
            // запись изменённых точек окна обратно в плитки
            let win = &st.win;
            let mark = &st.mark;
            for y in iy0..iy1 {
                let row = (y - iy0) as usize * cols;
                let mut x = ix0;
                while x < ix1 {
                    let end = ix1.min((x.div_euclid(TILE) + 1) * TILE);
                    let lo = (x - ix0) as usize;
                    let hi = (end - ix0) as usize;
                    if mark[row + lo..row + hi].iter().any(|&m| m != 0) {
                        let key = key_of(x, y);
                        if changed.insert(key) {
                            originals.entry(key).or_insert_with(|| pixels.tiles.get(&key).cloned());
                        }
                        let tile = pixels.tile_mut(key);
                        for xx in x..end {
                            let i = row + (xx - ix0) as usize;
                            if mark[i] != 0 {
                                tile.0[index_of(xx, y)] = win[i];
                            }
                        }
                    }
                    x = end;
                }
            }
        }
        // 2) свой цвет кисти поверх (over, как SAI-укладка)
        let dw = (dx1 - dx0) as usize;
        let dh = (dy1 - dy0) as usize;
        if dw == 0 || dh == 0 {
            return;
        }
        let sel_d: Option<Vec<u16>> = (!sel_all).then(|| sel.mask.read_rect(dx0, dy0, dw, dh));
        for_rows(d, mask, dy0..dy1, dx0..dx1, |y, ra, rb, covs| {
            let mut x = ra;
            while x <= rb {
                let end = rb.min((x.div_euclid(TILE) + 1) * TILE - 1);
                let key = key_of(x, y);
                let mut tile: Option<&mut Tile<Px>> = None;
                for xx in x..=end {
                    let cov = covs[(xx - ra) as usize];
                    if cov <= 0.0 {
                        continue;
                    }
                    let s = if sel_all { ONE } else { sel_d.as_ref().map_or(0, |m| m[(y - dy0) as usize * dw + (xx - dx0) as usize]) as u32 };
                    if s == 0 {
                        continue;
                    }
                    let a = (cov * s as f32 / ONE as f32 * op * colour) as f64;
                    if a <= 0.0 {
                        continue;
                    }
                    let t = match tile.as_mut() {
                        Some(t) => t,
                        None => {
                            if changed.insert(key) {
                                originals.entry(key).or_insert_with(|| pixels.tiles.get(&key).cloned());
                            }
                            tile = Some(pixels.tile_mut(key));
                            tile.as_mut().unwrap()
                        }
                    };
                    let idx = index_of(xx, y);
                    let old = t.0[idx];
                    let out = lay(old, paint, a, preserve_opacity);
                    if out != old {
                        t.0[idx] = out;
                    }
                }
                x = end + 1;
            }
        });
    }
}

/// Пачка отпечатков кладёт краску `paint`. Плитки независимы: каждая получает свои отпечатки в
/// прежнем порядке, поэтому результат тот же, что при поштучном счёте; много работы — параллельно.
#[allow(clippy::too_many_arguments, reason = "внутренняя функция горячего цикла: параметры раздельно")]
/// Плитки, которые задевает пачка отпечатков (тот же прямоугольник, что и в `lay_batch`).
fn batch_tiles(batch: &[Pending]) -> Vec<Key> {
    let mut out: Vec<Key> = Vec::new();
    let mut seen: HashSet<Key> = HashSet::new();
    for d in batch {
        let reach = d.shape.outer() + 1.0;
        let (x0, x1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
        let (y0, y1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
        for ty in y0.div_euclid(TILE)..=y1.div_euclid(TILE) {
            for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
                if seen.insert((tx, ty)) {
                    out.push((tx, ty));
                }
            }
        }
    }
    out
}

fn lay_batch(
    pixels: &mut ColorMap,
    batch: &[Pending],
    mask: &MaskMap,
    paint: [f64; 4],
    marker: Option<[f64; 3]>,
    preserve_opacity: bool,
    sel: &crate::selection::Selection,
    originals: &mut HashMap<Key, Option<Tile<Px>>>,
    changed: &mut HashSet<Key>,
    // Брать цвет из отпечатка-картинки (цветной кончик). У смешивающей кисти цвет даёт
    // `paint`, иначе собственные цвета кончика полностью перекрывают смешивание с холстом.
    tip_colour: bool,
    pattern: Option<&ColorPattern>,
) {
    let dbg = crate::debug_timing();
    let t_build = std::time::Instant::now();
    // плитка → отпечатки, чей прямоугольник её задевает
    let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
    for (n, d) in batch.iter().enumerate() {
        let reach = d.shape.outer() + 1.0;
        let (x0, x1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
        let (y0, y1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
        for ty in y0.div_euclid(TILE)..=y1.div_euclid(TILE) {
            for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
                per_tile.entry((tx, ty)).or_default().push(n);
            }
        }
    }
    let jobs: Vec<(Key, Option<Tile<Px>>, Vec<usize>)> = per_tile
        .into_iter()
        .map(|(k, list)| (k, pixels.tiles.remove(&k), list))
        .collect();
    // основа для отмены: у плитки, которую штрих ещё не трогал, — её вид до мазка.
    // Уже сохранённые в `originals` плитки не копируем: там копия не нужна (её и так
    // вернут при отмене), а клон 32 КБ на плитку в каждой пачке — это мегабайты на кадр.
    let base_tiles: Vec<Option<Option<Tile<Px>>>> = jobs
        .iter()
        .map(|(k, t, _)| if originals.contains_key(k) { None } else { Some(t.clone()) })
        .collect();
    // Чистые отпечатки-картинки (и цветной разброс с общей краской у каждой формы) — на
    // видеокарту; маркер, цветной кончик-картинка и узор с холста остаются на CPU: у них свой
    // цвет на пиксель.
    if marker.is_none() && pattern.is_none() {
        if let Some(accel) = tip_gpu::get() {
            if let Some(gpu_dabs) = batch.iter().map(Pending::gpu_dab).collect::<Option<Vec<_>>>() {
                let mut gpu_jobs: Vec<tip_gpu::LayJob> = jobs
                    .iter()
                    .map(|(key, tile, list)| tip_gpu::LayJob {
                        key: *key,
                        pixels: tile.clone(),
                        cov: None,
                        dabs: list.clone(),
                        hit: false,
                    })
                    .collect();
                if accel.lay(&gpu_dabs, &mut gpu_jobs, paint, preserve_opacity, sel) {
                    for (((key, _, _), old), job) in jobs.into_iter().zip(base_tiles).zip(gpu_jobs) {
                        if job.hit {
                            if let Some(old) = old {
                                originals.entry(key).or_insert(old);
                            }
                            changed.insert(key);
                        }
                        if let Some(t) = job.pixels {
                            pixels.tiles.insert(key, t);
                        }
                    }
                    return;
                }
            }
        }
    }
    // одна плитка: отпечатки по очереди, точки — как в `for_rows`, только в пределах плитки
    // (сама укладка — `lay_one`, её же зовёт почастичная `lay_keys`)
    let jobs: Vec<(Key, Option<Tile<Px>>, Vec<usize>, bool)> =
        jobs.into_iter().map(|(k, t, l)| (k, t, l, false)).collect();
    if dbg {
        eprintln!("lay_batch: build {:.2} ms, tiles {}, dabs {}, reach {:.1}", t_build.elapsed().as_secs_f64() * 1000.0, jobs.len(), batch.len(), batch.first().map_or(0.0, |d| d.shape.outer()));
    }
    // Плитки возвращаем в карту: `lay_keys` берёт их по одной, чтобы пауза между частями пачки
    // (бюджет кадра) не оставляла на холсте дыр из отсутствующих плиток.
    let mut todo: Vec<Key> = jobs.iter().map(|(k, _, _, _)| *k).collect();
    for (key, tile, _, _) in jobs {
        if let Some(t) = tile {
            pixels.tiles.insert(key, t);
        }
    }
    lay_keys(pixels, batch, mask, paint, marker, preserve_opacity, sel, originals, changed, tip_colour, &mut todo, None, pattern);
}

/// Уложить краску пачки в перечисленные плитки (остаток — в `todo`). Плитки независимы: краска
/// каждой считается по своим отпечаткам, поэтому часть пачки можно отложить до следующего кадра
/// без изменения результата.
#[allow(clippy::too_many_arguments, reason = "внутренняя функция горячего цикла: параметры раздельно")]
fn lay_keys(
    pixels: &mut ColorMap,
    batch: &[Pending],
    mask: &MaskMap,
    paint: [f64; 4],
    marker: Option<[f64; 3]>,
    preserve_opacity: bool,
    sel: &crate::selection::Selection,
    originals: &mut HashMap<Key, Option<Tile<Px>>>,
    changed: &mut HashSet<Key>,
    tip_colour: bool,
    todo: &mut Vec<Key>,
    slice: Option<usize>,
    pattern: Option<&ColorPattern>,
) {
    if todo.is_empty() {
        return;
    }
    // плитка → отпечатки, чей прямоугольник её задевает (только для оставшихся плиток)
    let want: HashSet<Key> = todo.iter().copied().collect();
    let mut per_tile: HashMap<Key, Vec<usize>> = HashMap::new();
    for (n, d) in batch.iter().enumerate() {
        let reach = d.shape.outer() + 1.0;
        let (x0, x1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
        let (y0, y1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
        for ty in y0.div_euclid(TILE)..=y1.div_euclid(TILE) {
            for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
                let key = (tx, ty);
                if want.contains(&key) {
                    per_tile.entry(key).or_default().push(n);
                }
            }
        }
    }
    let sel_all = sel.mask.tiles.is_empty();
    let mut done = 0usize;
    let take = slice.unwrap_or(usize::MAX);
    // Плитки — группами, внутри группы каждая считается своим потоком пула (как в `lay_batch`):
    // последовательный обход по одной плитке стоил вдвое дороже на любой кисти.
    while done < todo.len() && done < take {
        let group_end = (done + 128).min(todo.len()).min(take);
        let mut jobs: Vec<(Key, Option<Tile<Px>>, Option<Option<Tile<Px>>>, bool)> = Vec::new();
        for key in &todo[done..group_end] {
            if !per_tile.contains_key(key) {
                continue;
            }
            // основа для отмены — вид плитки до этого куска пачки
            let old = pixels.tiles.remove(key);
            let base = if originals.contains_key(key) { None } else { Some(old.clone()) };
            jobs.push((*key, old, base, false));
        }
        {
            let per_tile = &per_tile;
            crate::par::for_each(&mut jobs, |job| {
                let (key, tile, _, hit) = job;
                let list = &per_tile[key];
                let sel_tile = if sel_all { None } else { sel.mask.tiles.get(key) };
                *hit = lay_one(tile, *key, list, batch, mask, paint, marker, preserve_opacity, sel_all, sel_tile, tip_colour, pattern);
            });
        }
        for (key, tile, base, hit) in jobs {
            if hit {
                if let Some(old) = base {
                    originals.entry(key).or_insert(old);
                }
                changed.insert(key);
            }
            if let Some(t) = tile {
                pixels.tiles.insert(key, t);
            }
        }
        done = group_end;
    }
    todo.drain(..done);
}

/// Краска пачки в одну плитку: отпечатки по очереди, точки — как в `for_rows`, только в пределах
/// плитки. Возвращает «плитка изменилась».
#[allow(clippy::too_many_arguments, reason = "внутренняя функция горячего цикла: параметры раздельно")]
fn lay_one(
    tile: &mut Option<Tile<Px>>,
    (tx, ty): Key,
    list: &[usize],
    batch: &[Pending],
    mask: &MaskMap,
    paint: [f64; 4],
    marker: Option<[f64; 3]>,
    preserve_opacity: bool,
    sel_all: bool,
    sel_tile: Option<&Tile<u16>>,
    tip_colour: bool,
    pattern: Option<&ColorPattern>,
) -> bool {
    let (tx0, ty0) = (tx * TILE, ty * TILE);
    let mut h = false;
    for &n in list.iter() {
        let d = &batch[n];
        // У `Sai` плотность и шаг уже в `Shape::opacity`; у картинки непрозрачность
        // посчитана на отпечаток (`Pending::opacity`) по тому же шагу и диаметру, поэтому
        // плотность мазка не зависит от того, картинка это или круг.
        let opacity = if matches!(&d.shape, Shape::Stamp(..)) {
            d.opacity
        } else {
            d.shape.opacity()
        } * if marker.is_some() { marker_dab_scale() } else { 1.0 };
        // Узор с холста: длинная сторона образца растягивается на диаметр отпечатка.
        let pat = pattern.filter(|_| tip_colour);
        let pat_scale = pat.map_or(1.0, |p| p.width.max(p.height) as f32 / (2.0 * d.shape.radius()).max(1.0));
        let plan = pat.filter(|p| p.is_valid()).map(|p| PatternDab::new(p, tx0, ty0, TILE as usize, TILE as usize, d.x, d.y, pat_scale));
        for_rows(d, mask, ty0..ty0 + TILE, tx0..tx0 + TILE, |y, ra, rb, covs| {
            if y < ty0 || y >= ty0 + TILE {
                return;
            }
            let pat_row = plan.as_ref().map(|pl| pl.row((y - ty0) as usize));
            for x in ra.max(tx0)..=rb.min(tx0 + TILE - 1) {
                let cov = covs[(x - ra) as usize];
                if cov <= 0.0 {
                    continue;
                }
                let i = ((y - ty0) * TILE + x - tx0) as usize;
                let s = if sel_all { ONE } else { sel_tile.map_or(0, |t| t.0[i] as u32) };
                if s == 0 {
                    continue;
                }
                let cov = cov * s as f32 / ONE as f32;
                let a = (cov * opacity) as f64;
                if a <= 0.0 {
                    continue;
                }
                if let Some(p) = pat {
                    // Как в PhotoCraft: альфа образца умножает покрытие, цвет — premultiplied
                    // на альфу образца; прозрачные места образца не красятся.
                    let rgba = match (&plan, pat_row) {
                        (Some(pl), Some(pr)) => pl.sample_row(&p.pixels, (x - tx0) as usize, pr),
                        _ => p.sample_pigment(pat_scale * (x as f32 + 0.5 - d.x), pat_scale * (y as f32 + 0.5 - d.y)),
                    };
                    let pa = rgba[3] as f64;
                    if pa <= 0.0 {
                        continue;
                    }
                    h = true;
                    let t = tile.get_or_insert_with(|| Tile::filled([0; 4]));
                    let src = [rgba[0] as f64 * pa, rgba[1] as f64 * pa, rgba[2] as f64 * pa, pa];
                    t.0[i] = match marker {
                        Some(brush) => lay_marker(t.0[i], src, brush, a),
                        None => lay(t.0[i], src, a, preserve_opacity),
                    };
                    continue;
                }
                h = true;
                let t = tile.get_or_insert_with(|| Tile::filled([0; 4]));
                // цветной отпечаток: своя краска точки, плотность — в `d.color[3]`;
                // у смешивающей кисти собственный цвет кончика не используется
                let own = tip_colour
                    .then(|| {
                        d.shape.color_at(x as f32 + 0.5 - d.x, y as f32 + 0.5 - d.y).map(|c| {
                            let k = d.color.map_or(1.0, |p| p[3]);
                            [c[0] as f64 * k, c[1] as f64 * k, c[2] as f64 * k, k]
                        })
                    })
                    .flatten();
                let src = if tip_colour { own.or(d.color).unwrap_or(paint) } else { paint };
                t.0[i] = match marker {
                    Some(brush) => lay_marker(t.0[i], paint, brush, a),
                    None => lay(t.0[i], src, a, preserve_opacity),
                };
            }
        });
    }
    h
}

/// Дробление пачки на части (переход с 1.5.0). Включается только для больших пачек: у обычных
    /// кистей путь прежний, и картинка совпадает бит в бит. Части режутся по числу плиток, а не по
    /// времени: один и тот же штрих обязан давать один и тот же результат на любой машине.
    const MIX_CHUNK_AREA: usize = 2_000_000;
    const MIX_CHUNK_TILES: usize = 128;
    static MIX_AREA_NOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(MIX_CHUNK_AREA);
    static MIX_TILES_NOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(MIX_CHUNK_TILES);
    static MIX_ATOMIC_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// Общий проход «средний цвет + веса размытия» (можно выключить для замеров и сверки).
    static BLUR_SHARE_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    static MIX_ENV: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    fn mix_env() {
        MIX_ENV.get_or_init(|| {
            use std::sync::atomic::Ordering::Relaxed;
            if let Ok(v) = std::env::var("PAINT_MIX_CHUNK_AREA") {
                if let Ok(n) = v.parse() {
                    MIX_AREA_NOW.store(n, Relaxed);
                }
            }
            if let Ok(v) = std::env::var("PAINT_MIX_CHUNK_TILES") {
                if let Ok(n) = v.parse() {
                    MIX_TILES_NOW.store(n, Relaxed);
                }
            }
            if std::env::var("PAINT_MIX_ATOMIC").is_ok_and(|v| v != "0") {
                MIX_ATOMIC_NOW.store(true, Relaxed);
            }
            if std::env::var("PAINT_BLUR_SHARE").is_ok_and(|v| v == "0") {
                BLUR_SHARE_NOW.store(false, Relaxed);
            }
        });
    }
    /// Сколько плиток уложить/подкрасить за один вызов; `None` — пачка целиком.
    fn mix_slice(area: usize) -> Option<usize> {
        mix_env();
        use std::sync::atomic::Ordering::Relaxed;
        if MIX_ATOMIC_NOW.load(Relaxed) || area <= MIX_AREA_NOW.load(Relaxed) {
            None
        } else {
            Some(MIX_TILES_NOW.load(Relaxed).max(1))
        }
    }
    /// Крюк для тестов: порог площади пачки и число плиток в одной части.
    pub fn set_mix_chunk_for_tests(area: usize, tiles: usize) {
        mix_env();
        use std::sync::atomic::Ordering::Relaxed;
        MIX_AREA_NOW.store(area, Relaxed);
        MIX_TILES_NOW.store(tiles, Relaxed);
    }
    /// Крюк для тестов: считать пачку целиком (как до дробления).
    pub fn set_mix_atomic_for_tests(on: bool) {
        mix_env();
        MIX_ATOMIC_NOW.store(on, std::sync::atomic::Ordering::Relaxed);
    }
    /// Крюк для тестов: общий проход «средний цвет + веса размытия» вкл/выкл.
    pub fn set_blur_share_for_tests(on: bool) {
        mix_env();
        BLUR_SHARE_NOW.store(on, std::sync::atomic::Ordering::Relaxed);
    }
    fn blur_shared() -> bool {
        mix_env();
        BLUR_SHARE_NOW.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Живой «влажный край» порциями: плитки независимы (кромка каждой считается по её краске и
    /// карте покрытия), поэтому часть можно отложить до следующего кадра. Плитка на время счёта
    /// уходит из карты и сразу возвращается — дыр между кадрами не остаётся.
    #[allow(clippy::too_many_arguments, reason = "внутренняя функция горячего цикла: параметры раздельно")]
    fn preview_keys(
        pixels: &mut ColorMap,
        todo: &mut Vec<Key>,
        cov: &MaskMap,
        wet: &crate::wetedge::WetEdge,
        sel: &crate::selection::Selection,
        originals: &HashMap<Key, Option<Tile<Px>>>,
        changed: &mut HashSet<Key>,
        slice: Option<usize>,
    ) {
        const GROUP: usize = 64;
        let sel_all = sel.mask.tiles.is_empty();
        let mut done = 0usize;
        while done < todo.len() {
            let end = (done + GROUP).min(todo.len());
            let mut jobs: Vec<(Key, Option<Tile<Px>>, bool)> = todo[done..end].iter().map(|k| (*k, pixels.tiles.remove(k), false)).collect();
            let run = |job: &mut (Key, Option<Tile<Px>>, bool)| {
                let (key, tile, hit) = job;
                let Some(t) = tile else { return };
                let Some(orig) = originals.get(key) else { return };
                let sel_tile = if sel_all { None } else { sel.mask.tiles.get(key) };
                *hit = crate::layer::wet_preview_into(t, orig.as_ref(), *key, cov, wet, crate::wetedge::Phase::Preview, sel_tile);
            };
            if jobs.len() < 32 {
                jobs.iter_mut().for_each(run);
            } else {
                crate::par::for_each(&mut jobs, run);
            }
            for (key, tile, hit) in jobs {
                if let Some(t) = tile {
                    pixels.tiles.insert(key, t);
                }
                if hit {
                    changed.insert(key);
                }
            }
            done = end;
            if slice.is_some_and(|n| done >= n) {
                break;
            }
        }
        todo.drain(..done);
    }

    /// Акварель: пиксели под пачкой сдвигаются к размытому слою на долю, набранную отпечатками.
#[allow(clippy::too_many_arguments, reason = "внутренняя функция горячего цикла: параметры раздельно")]
/// Веса размытия: либо своя сетка (отдельный проход), либо вторая половина общей полосы со
/// средним цветом пачки.
enum Weights<'a> {
    Plain(&'a Bands<f64>),
    Shared(&'a Bands<(bool, f64)>),
}

impl Weights<'_> {
    #[inline]
    fn at(&self, x: i32, y: i32) -> f64 {
        match self {
            Weights::Plain(b) => b.get(x, y),
            Weights::Shared(b) => b.get(x, y).1,
        }
    }
}

/// Доля отпечатков пачки в каждой точке (вес размытия): полосы строк, параллельно.
fn build_weight(batch: &[Pending], mask: &MaskMap) -> (Bands<f64>, (i32, i32, i32, i32)) {
    let (gx0, _, gw, _) = batch_bounds(batch);
    let (weight, parts) = Bands::run(batch, -1.0f64, |ya, yb, part: &mut [f64]| -> (i32, i32, i32, i32) {
        let mut r = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for d in batch {
            let o = d.shape.opacity();
            for_rows(d, mask, ya..yb, i32::MIN..i32::MAX, |y, ra, rb, covs| {
                let row = (y - ya) as usize * gw;
                for x in ra..=rb {
                    let cov = covs[(x - ra) as usize];
                    if cov <= 0.0 {
                        continue;
                    }
                    let w = &mut part[row + (x - gx0) as usize];
                    if *w < 0.0 {
                        *w = 0.0;
                    }
                    *w += (1.0 - *w) * (cov * o) as f64;
                    r = (r.0.min(x), r.1.min(y), r.2.max(x), r.3.max(y));
                }
            });
        }
        r
    });
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for r in parts {
        (x0, y0, x1, y1) = (x0.min(r.0), y0.min(r.1), x1.max(r.2), y1.max(r.3));
    }
    (weight, (x0, y0, x1, y1))
}

fn water_blur(
    pixels: &mut ColorMap,
    batch: &[Pending],
    mask: &MaskMap,
    size: f32,
    sel: &crate::selection::Selection,
    originals: &mut HashMap<Key, Option<Tile<Px>>>,
    changed: &mut HashSet<Key>,
    cache: &mut HashMap<(u32, Key), Box<[[f64; 4]]>>,
    // Веса, уже набранные общим проходом со средним цветом пачки: покрытие отпечатков в точке
    // нужно обоим, и второй проход по тем же отпечаткам был чистой потерей.
    pre: Option<(&Bands<(bool, f64)>, (i32, i32, i32, i32))>,
) {
    let (level, r1, r2) = crate::mix::water_blur_level(size);
    let k = 1i32 << level;
    let built: (Bands<f64>, (i32, i32, i32, i32));
    let (weight, (x0, y0, x1, y1)) = if let Some((grid, bounds)) = pre {
        (Weights::Shared(grid), bounds)
    } else {
        // Доля размытия в каждом пикселе: отпечатки пачки накладываются «поверх».
        // вес < 0 — точку не задел ни один отпечаток
        built = build_weight(batch, mask);
        (Weights::Plain(&built.0), built.1)
    };
    if x0 > x1 {
        return;
    }
    let threads = crate::threads();
    // Копия в точках уровня (точка копии — квадрат k×k слоя, сетка от начала холста) с запасом
    // на радиус размытия и на двулинейный возврат.
    let m = (r1 + r2) as i32 + 2;
    let (lx0, ly0) = (x0.div_euclid(k) - m, y0.div_euclid(k) - m);
    let (lx1, ly1) = (x1.div_euclid(k) + m, y1.div_euclid(k) + m);
    let (w, h) = ((lx1 - lx0 + 1) as usize, (ly1 - ly0 + 1) as usize);
    let scale = 1.0 / (ONE as f64 * (k * k) as f64);
    let side = (TILE / k) as usize; // точек уровня на сторону плитки
    // недостающие плитки копии: среднее квадратов k×k, плитки — параллельно
    let (fx0, fy0, fx1, fy1) = (lx0 * k, ly0 * k, (lx1 + 1) * k - 1, (ly1 + 1) * k - 1);
    let mut missing = Vec::new();
    for ty in fy0.div_euclid(TILE)..=fy1.div_euclid(TILE) {
        for tx in fx0.div_euclid(TILE)..=fx1.div_euclid(TILE) {
            if !cache.contains_key(&(level, (tx, ty))) {
                missing.push((tx, ty));
            }
        }
    }
    let shrink = |key: &Key| -> Box<[[f64; 4]]> {
        let mut out = vec![[0.0f64; 4]; side * side];
        if let Some(t) = pixels.tiles.get(key) {
            for (i, px) in t.0.iter().enumerate() {
                let (x, y) = (i % TILE as usize, i / TILE as usize);
                let v = &mut out[(y / k as usize) * side + x / k as usize];
                for c in 0..4 {
                    v[c] += px[c] as f64;
                }
            }
            for v in out.iter_mut() {
                *v = v.map(|c| c * scale);
            }
        }
        out.into_boxed_slice()
    };
    let blocks: Vec<Box<[[f64; 4]]>> = if missing.len() < 4 || threads < 2 {
        missing.iter().map(shrink).collect()
    } else {
        let per = missing.len().div_ceil(threads);
        std::thread::scope(|scope| {
            let hs: Vec<_> = missing.chunks(per).map(|c| scope.spawn(move || c.iter().map(shrink).collect::<Vec<_>>())).collect();
            hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        })
    };
    cache.extend(missing.into_iter().map(|key| (level, key)).zip(blocks));
    // буфер копии переиспользуется между пачками: выделять и обнулять десятки мегабайт на каждую
    // пачку дороже самого счёта
    thread_local!(static BUF: std::cell::RefCell<Vec<[f64; 4]>> = const { std::cell::RefCell::new(Vec::new()) });
    let mut buf = BUF.with(|b| std::mem::take(&mut *b.borrow_mut()));
    buf.resize(w * h, [0.0; 4]);
    buf.truncate(w * h);
    // строки копии — отрезками по плиткам (плитка из таблицы — раз на отрезок), строки параллельно
    let fill = |j0: usize, lines: &mut [[f64; 4]]| {
        for (dj, line) in lines.chunks_mut(w).enumerate() {
            let fy = (ly0 + (j0 + dj) as i32) * k;
            let row = (fy.rem_euclid(TILE) / k) as usize * side;
            let mut i = 0;
            while i < w {
                let fx = (lx0 + i as i32) * k;
                let cx = (fx.rem_euclid(TILE) / k) as usize;
                let n = (side - cx).min(w - i);
                let block = &cache[&(level, key_of(fx, fy))];
                line[i..i + n].copy_from_slice(&block[row + cx..row + cx + n]);
                i += n;
            }
        }
    };
    if w * h < 40_000 || threads < 2 {
        fill(0, &mut buf);
    } else {
        let per = h.div_ceil(threads);
        std::thread::scope(|scope| {
            for (n, part) in buf.chunks_mut(per * w).enumerate() {
                let fill = &fill;
                scope.spawn(move || fill(n * per, part));
            }
        });
    }
    for r in [r1, r2] {
        crate::mix::box_blur(&mut buf, w, h, r, false);
        crate::mix::box_blur(&mut buf, w, h, r, true);
    }
    // Размытое в точке слоя: на уровне 0 — сама точка копии, выше — двулинейно между центрами.
    let at = |x: i32, y: i32| -> [f64; 4] {
        if k == 1 {
            return buf[(y - ly0) as usize * w + (x - lx0) as usize];
        }
        let u = (x as f64 + 0.5) / k as f64 - 0.5 - lx0 as f64;
        let v = (y as f64 + 0.5) / k as f64 - 0.5 - ly0 as f64;
        let (i, j) = (u.floor() as usize, v.floor() as usize);
        let (fu, fv) = (u - u.floor(), v - v.floor());
        let p = |i: usize, j: usize| buf[j * w + i];
        let (a, b, c, d) = (p(i, j), p(i + 1, j), p(i, j + 1), p(i + 1, j + 1));
        std::array::from_fn(|n| {
            let top = a[n] + (b[n] - a[n]) * fu;
            let bot = c[n] + (d[n] - c[n]) * fu;
            top + (bot - top) * fv
        })
    };

    // Пиксели сдвигаются к размытому на свою долю — по плиткам, плитки параллельно.
    let mut jobs: Vec<(Key, Option<Tile<Px>>, bool)> = Vec::new();
    for ty in y0.div_euclid(TILE)..=y1.div_euclid(TILE) {
        for tx in x0.div_euclid(TILE)..=x1.div_euclid(TILE) {
            jobs.push(((tx, ty), pixels.tiles.remove(&(tx, ty)), false));
        }
    }
    let (weight, at) = (&weight, &at);
    let run = |job: &mut (Key, Option<Tile<Px>>, bool)| {
        let ((tx, ty), tile, hit) = job;
        let (tx0, ty0) = (*tx * TILE, *ty * TILE);
        let mut h = false;
        // выделение — плиткой (как `sel.amount`, без поиска на каждую точку)
        let sel_all = sel.mask.tiles.is_empty();
        let sel_tile = if sel_all { None } else { sel.mask.tiles.get(&(*tx, *ty)) };
        for y in y0.max(ty0)..=y1.min(ty0 + TILE - 1) {
            for x in x0.max(tx0)..=x1.min(tx0 + TILE - 1) {
                let a = weight.at(x, y);
                if a < 0.0 {
                    continue;
                }
                let i = ((y - ty0) * TILE + x - tx0) as usize;
                let s = if sel_all { ONE } else { sel_tile.map_or(0, |t| t.0[i] as u32) };
                let a = a * s as f64 / ONE as f64;
                if a <= 0.0 {
                    continue;
                }
                h = true;
                let t = tile.get_or_insert_with(|| Tile::filled([0; 4]));
                t.0[i] = lay(t.0[i], at(x, y), a, false);
            }
        }
        *hit = h;
    };
    let before: Vec<Option<Tile<Px>>> = jobs.iter().map(|(k, t, _)| if originals.contains_key(k) { None } else { t.clone() }).collect();
    let area = ((x1 - x0 + 1) * (y1 - y0 + 1)) as usize;
    if area < 40_000 || jobs.len() < 2 {
        jobs.iter_mut().for_each(run);
    } else {
        crate::par::for_each(&mut jobs, run);
    }
    for ((key, tile, hit), old) in jobs.into_iter().zip(before) {
        if hit {
            originals.entry(key).or_insert(old);
            changed.insert(key);
        }
        if let Some(t) = tile {
            pixels.tiles.insert(key, t);
        }
    }
    BUF.with(|b| *b.borrow_mut() = buf);
}

/// Собрать для видеокарты уменьшенную копию слоя под «акварель»: сетка Q20 с запасом на
/// радиус размытия и возврат. Клетки плиток, уже лежащих в видеопамяти, шейдер пересчитает
/// из сляба сам; остальные берутся из кэша плитки (считается один раз за штрих).
fn vram_blur_build(pixels: &ColorMap, batch: &[Pending], size: f32, vr: &mut VramStroke) -> Option<tip_gpu::VramBlur> {
    let (level, r1, r2) = crate::mix::water_blur_level(size);
    let k = 1i32 << level;
    let m = (r1 + r2) as i32 + 2;
    let (bx0, by0, bw, bh) = batch_bounds(batch);
    if bw == 0 || bh == 0 {
        return None;
    }
    let x0 = bx0;
    let y0 = by0;
    let x1 = bx0 + bw as i32 - 1;
    let y1 = by0 + bh as i32 - 1;
    let (lx0, ly0) = (x0.div_euclid(k) - m, y0.div_euclid(k) - m);
    let (lx1, ly1) = (x1.div_euclid(k) + m, y1.div_euclid(k) + m);
    let (w, h) = ((lx1 - lx0 + 1) as u32, (ly1 - ly0 + 1) as u32);
    if w == 0 || h == 0 || (w as u64 * h as u64) > 50_000_000 {
        return None;
    }
    let side = TILE / k;
    let kk = (k * k) as u32;
    let (fx0, fy0, fx1, fy1) = (lx0 * k, ly0 * k, (lx1 + 1) * k - 1, (ly1 + 1) * k - 1);
    let (tx0, tx1) = (fx0.div_euclid(TILE), fx1.div_euclid(TILE));
    let (ty0, ty1) = (fy0.div_euclid(TILE), fy1.div_euclid(TILE));
    let mut tiles: Vec<Key> = Vec::new();
    let mut missing: Vec<Key> = Vec::new();
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let key = (tx, ty);
            if vr.slotted.contains(&key) {
                tiles.push(key);
            } else if !vr.blur_cache.contains_key(&(level, key)) {
                missing.push(key);
            }
        }
    }
    let shrink = |key: Key| -> Box<[u32]> {
        let side_u = side as usize;
        let ku = k as usize;
        let mut sums = vec![0u32; (side_u * side_u * 4) as usize];
        if let Some(t) = pixels.tiles.get(&key) {
            for y in 0..TILE as usize {
                let cy = y / ku;
                let row = &t.0[y * TILE as usize..(y + 1) * TILE as usize];
                for x in 0..TILE as usize {
                    let cell = (cy * side_u + x / ku) * 4;
                    let p = row[x];
                    for c in 0..4 {
                        sums[cell + c] += p[c] as u32;
                    }
                }
            }
            let half = kk / 2;
            for v in sums.iter_mut() {
                *v = (*v * 32 + half) / kk;
            }
        }
        sums.into_boxed_slice()
    };
    if !missing.is_empty() {
        let made: Vec<Box<[u32]>> = if missing.len() >= 2 {
            crate::par::collect(missing.len(), |i| shrink(missing[i]))
        } else {
            missing.iter().map(|k| shrink(*k)).collect()
        };
        for (k, b) in missing.into_iter().zip(made) {
            vr.blur_cache.insert((level, k), b);
        }
    }
    let mut grid: Vec<u32> = vec![0u32; w as usize * h as usize * 4];
    let wu = w as usize;
    // по плиточным строкам: ссылки на кэш ищутся один раз на плитку (а не на каждую
    // клеточную строку внутри неё — иначе 14 тысяч хеш-поисков на пачку)
    let side_i = side as i32;
    let side_u = side as usize;
    let tx0_c = lx0.div_euclid(side_i);
    let tx1_c = lx1.div_euclid(side_i);
    for ty in ly0.div_euclid(side_i)..=ly1.div_euclid(side_i) {
        let cols: Vec<Option<&[u32]>> = (tx0_c..=tx1_c)
            .map(|tx| {
                let key = (tx, ty);
                if vr.slotted.contains(&key) {
                    None
                } else {
                    vr.blur_cache.get(&(level, key)).map(|b| &b[..])
                }
            })
            .collect();
        let j0 = (ty * side_i).max(ly0);
        let j1 = (ty * side_i + side_i - 1).min(ly1);
        for j in j0..=j1 {
            let row_in_tile = (j - ty * side_i) as usize;
            let dst_row = (j - ly0) as usize * wu * 4;
            for (ci, tx) in (tx0_c..=tx1_c).enumerate() {
                let Some(b) = cols[ci] else { continue };
                let c0 = (tx * side_i).max(lx0);
                let c1 = (tx * side_i + side_i - 1).min(lx1);
                if c0 > c1 {
                    continue;
                }
                let cnt = (c1 - c0 + 1) as usize;
                let src = (row_in_tile * side_u + (c0 - tx * side_i) as usize) * 4;
                let dst = dst_row + (c0 - lx0) as usize * 4;
                grid[dst..dst + cnt * 4].copy_from_slice(&b[src..src + cnt * 4]);
            }
        }
    }
    Some(tip_gpu::VramBlur { level, r1: r1 as u32, r2: r2 as u32, lx0, ly0, w, h, grid, tiles })
}

/// Альфа краски смешивающей кисти в плитках «влажного края» — тем же наложением, что и
/// `Placed::paint_tile` (покрытие × opacity, потолок density), но в отдельную карту.
/// Задевает ли отпечаток-картинка плитку хоть одним пикселем с ненулевым покрытием
/// (круг `clip_r` — граница строго нулевого покрытия формы).
fn dab_touches_tile(d: &Pending, key: Key) -> bool {
    let Shape::Stamp(s) = &d.shape else { return true };
    // точный прямоугольник отпечатка в координатах текстуры (`u,v`) против углов плитки
    let x0 = (key.0 * TILE) as f32;
    let y0 = (key.1 * TILE) as f32;
    let (mut umin, mut umax, mut vmin, mut vmax) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for (cx, cy) in [(x0, y0), (x0 + TILE as f32, y0), (x0, y0 + TILE as f32), (x0 + TILE as f32, y0 + TILE as f32)] {
        let (dx, dy) = (cx - d.x, cy - d.y);
        let u = (dx * s.cos + dy * s.sin) * s.k + s.hw;
        let v = (-dx * s.sin + dy * s.cos) * s.ky + s.hh;
        umin = umin.min(u); umax = umax.max(u);
        vmin = vmin.min(v); vmax = vmax.max(v);
    }
    umax > -1.0 && umin < s.st.width as f32 + 1.0 && vmax > -1.0 && vmin < s.st.height as f32 + 1.0
}

fn add_to_wet_cov(mask: &mut MaskMap, hard: &MaskMap, placed: &Placed, full: &mut HashMap<Key, u16>, bounds: Option<(i32, i32)>) -> Vec<Key> {
    let cap = placed.cap;
    let keys: Vec<Key> = (placed.y0.div_euclid(TILE)..=placed.y1.div_euclid(TILE))
        .flat_map(|ty| (placed.x0.div_euclid(TILE)..=placed.x1.div_euclid(TILE)).map(move |tx| (tx, ty)))
        // плитка уже набрана до этого потолка — отпечаток по ней ничего не изменит
        .filter(|k| {
            if let Some((w, h)) = bounds {
                if k.0 * TILE >= w || (k.0 + 1) * TILE <= 0 || k.1 * TILE >= h || (k.1 + 1) * TILE <= 0 {
                    return false;
                }
            }
            let full = full.get(k).is_some_and(|&v| u32::from(v) >= cap);
            if full {
                WET_SKIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            !full
        })
        .collect();
    WET_TILES.fetch_add(keys.len() as u64, std::sync::atomic::Ordering::Relaxed);
    if keys.is_empty() {
        return keys;
    }
    let touched_keys = keys.clone();
    let threads = crate::threads();
    if keys.len() < 64 || threads < 2 {
        for key in keys {
            let mut tile = mask.tiles.remove(&key);
            let (hit, filled) = placed.paint_wet_tile_full(key, &mut tile, hard.tiles.get(&key));
            if hit || tile.is_some() {
                if let Some(t) = tile {
                    mask.tiles.insert(key, t);
                }
            }
            if filled {
                full.insert(key, cap as u16);
            }
        }
        return touched_keys;
    }
    // большой отпечаток: плитки — параллельно (раньше это был последовательный обход)
    let mut jobs: Vec<(Key, Option<Tile<u16>>, bool)> = keys.into_iter().map(|k| (k, mask.tiles.remove(&k), false)).collect();
    if jobs.len() < 8 {
        for (key, tile, filled) in jobs.iter_mut() {
            *filled = placed.paint_wet_tile_full(*key, tile, hard.tiles.get(key)).1;
        }
    } else {
        crate::par::for_each(&mut jobs, |(key, tile, filled)| {
            *filled = placed.paint_wet_tile_full(*key, tile, hard.tiles.get(key)).1;
        });
    }
    for (key, tile, filled) in jobs {
        if let Some(t) = tile {
            mask.tiles.insert(key, t);
        }
        if filled {
            full.insert(key, cap as u16);
        }
    }
    touched_keys
}

/// Отложенная «жёсткая» форма отпечатка: куда и какую дугу положить в `hard_mask`.
#[derive(Clone, Copy)]
struct MaskDab {
    x: f32,
    y: f32,
    inner: f32,
    edge: f32,
    a: f32,
    /// `inner + edge + 1.0` — радиус отсечения.
    reach: f32,
    x0: i32,
    x1: i32,
    y0: i32,
    y1: i32,
    /// Номер группы наложения (см. [`Placed::group`]).
    group: u32,
}

/// Кладёт пачку отложенных форм в `hard_mask` (максимумом) — параллельно по плиткам.
/// Раньше каждая форма растрировалась отдельно и последовательно прямо в `emit`; для
/// обычного жёсткого пера это была основная доля времени штриха большой кистью.
fn apply_hard_masks(mask: &mut MaskMap, dabs: &[MaskDab], bounds: Option<(i32, i32)>) {
    if dabs.is_empty() {
        return;
    }
    let mut per_tile: HashMap<Key, Vec<u32>> = HashMap::new();
    for (i, d) in dabs.iter().enumerate() {
        for ty in d.y0.div_euclid(TILE)..=d.y1.div_euclid(TILE) {
            for tx in d.x0.div_euclid(TILE)..=d.x1.div_euclid(TILE) {
                if let Some((w, h)) = bounds {
                    if tx * TILE >= w || (tx + 1) * TILE <= 0 || ty * TILE >= h || (ty + 1) * TILE <= 0 {
                        continue;
                    }
                }
                per_tile.entry((tx, ty)).or_default().push(i as u32);
            }
        }
    }
    let mut jobs: Vec<(Key, Option<Tile<u16>>, bool, Vec<u32>)> =
        per_tile.into_iter().map(|(k, l)| { let t = mask.tiles.remove(&k); let had = t.is_some(); (k, t, had, l) }).collect();
    let paint = |job: &mut (Key, Option<Tile<u16>>, bool, Vec<u32>)| {
        let (key, tile, keep, list) = job;
        let t = tile.get_or_insert_with(|| Tile::filled(0));
        let mut hit = false;
        for &i in list.iter() {
            if mask_dab_tile(&dabs[i as usize], *key, t) {
                hit = true;
            }
        }
        *keep |= hit;
    };
    let threads = crate::threads();
    if jobs.len() < 4 || threads < 2 {
        for job in jobs.iter_mut() {
            paint(job);
        }
    } else {
        crate::par::for_each(&mut jobs, |job| paint(job));
    }
    for (key, tile, keep, _) in jobs {
        if let Some(t) = tile.filter(|_| keep) {
            mask.tiles.insert(key, t);
        }
    }
}

/// Влить форму отпечатка в маску плитки (максимумом; при необходимости завести плитку).
#[inline]
fn absorb_mask(m: &mut Option<Tile<u16>>, d: &MaskDab, key: Key) {
    match m.as_mut() {
        Some(t) => {
            mask_dab_tile(d, key, t);
        }
        None => {
            if mask_dab_hits_key(d, key) {
                let mut t = Tile::filled(0);
                if mask_dab_tile(d, key, &mut t) {
                    *m = Some(t);
                }
            }
        }
    }
}

/// Временный замер внутренних путей (нс/пиксель): (плоский AVX2, край маски AVX2).
#[doc(hidden)]
pub fn bench_stroke_paths(iters: usize) -> (f64, f64) {
    let mut buf = vec![0u16; 4096];
    let t0 = std::time::Instant::now();
    for _ in 0..iters {
        paint_flat_segment(&mut buf, 27000, 32768);
    }
    let flat = t0.elapsed().as_nanos() as f64 / (iters * 4096) as f64;
    for v in buf.iter_mut() {
        *v = 0;
    }
    let t1 = std::time::Instant::now();
    for _ in 0..iters {
        for r in 0..64 {
            mask_row(&mut buf[r * 64..r * 64 + 64], 100, 150.0, r as f32 + 0.5 - 20.0, 200.0, 2.0, 0.5);
        }
    }
    let mask = t1.elapsed().as_nanos() as f64 / (iters * 4096) as f64;
    (flat, mask)
}

/// Временный замер путей по плитке 64×64 (нс/пиксель): (форма в маску — внутренняя плитка,
/// покраска внутренней плитки, покраска краевой плитки, покраска мягкого края без маски).
#[doc(hidden)]
pub fn bench_tile_paths(iters: usize) -> (f64, f64, f64, f64) {
    let mut params = BrushParams::default();
    params.size = 400.0;
    params.size_by_pressure = false;
    let mut st = Stroke::new(params);
    let d = st.sai_dab_sized(1.0, 400.0);
    let o = d.opacity(st.step_at(1.0, 400.0));
    let (inner, edge) = (d.inner, d.edge);
    let reach = inner + edge + 1.0;
    let md = MaskDab {
        x: 500.0,
        y: 500.0,
        inner,
        edge,
        a: 0.5,
        reach,
        x0: (500.0 - reach).floor() as i32,
        x1: (500.0 + reach).ceil() as i32,
        y0: (500.0 - reach).floor() as i32,
        y1: (500.0 + reach).ceil() as i32,
        group: 0,
    };
    let mut t = Tile::<u16>::filled(0);
    let t0 = std::time::Instant::now();
    for _ in 0..iters {
        std::hint::black_box(mask_dab_tile(&md, (7, 7), &mut t));
    }
    let mask = t0.elapsed().as_nanos() as f64 / (iters * (TILE as usize) * (TILE as usize)) as f64;
    let shape = Shape::Sai(d, o);
    let pl = Placed::new(InputPoint { x: 500.0, y: 500.0, pressure: 1.0 }, shape, 1.0, None, None);
    let zero = Tile::<u16>::filled(0);
    let mut tile = Some(Tile::<u16>::filled(0));
    let t1 = std::time::Instant::now();
    for _ in 0..iters {
        tile.as_mut().unwrap().0.copy_from_slice(&zero.0);
        std::hint::black_box(pl.paint_tile_full((7, 7), &mut tile, None));
    }
    let interior = t1.elapsed().as_nanos() as f64 / (iters * (TILE as usize) * (TILE as usize)) as f64;
    let t2 = std::time::Instant::now();
    for _ in 0..iters {
        tile.as_mut().unwrap().0.copy_from_slice(&zero.0);
        std::hint::black_box(pl.paint_tile_full((11, 7), &mut tile, None));
    }
    let edge_t = t2.elapsed().as_nanos() as f64 / (iters * (TILE as usize) * (TILE as usize)) as f64;
    let t3 = std::time::Instant::now();
    for _ in 0..iters {
        fill_mask_full(&mut t.0[0..(TILE * TILE) as usize]);
    }
    let ff = t3.elapsed().as_nanos() as f64 / (iters * (TILE as usize) * (TILE as usize)) as f64;
    let t4 = std::time::Instant::now();
    for _ in 0..iters {
        for r in 0..64 {
            let i0 = r * 64;
            fill_mask_full(&mut t.0[i0..i0 + 64]);
        }
    }
    let ff64 = t4.elapsed().as_nanos() as f64 / (iters * (TILE as usize) * (TILE as usize)) as f64;
    let t5 = std::time::Instant::now();
    for _ in 0..iters {
        std::hint::black_box(mask_dab_tile(&md, (0, 0), &mut t));
    }
    let outside_us = t5.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;
    let t6 = std::time::Instant::now();
    for _ in 0..iters {
        std::hint::black_box(mask_dab_tile(&md, (7, 7), &mut t));
    }
    let inside_us = t6.elapsed().as_nanos() as f64 / iters as f64 / 1000.0;
    eprintln!("bench_tile: inner {inner} edge {edge} reach {reach}; ff64 {ff64:.3}; mask call outside {outside_us:.2} us, inside {inside_us:.2} us");
    (mask, interior, edge_t, ff)
}

/// Пересекается ли рамка формы с плиткой `key`.
#[inline]
fn mask_dab_hits_key(d: &MaskDab, key: Key) -> bool {
    let (bx, by) = (key.0 * TILE, key.1 * TILE);
    d.x1 >= bx && d.x0 <= bx + TILE - 1 && d.y1 >= by && d.y0 <= by + TILE - 1
}

/// Форма одного отпечатка в плитку `hard_mask`; `true`, если хоть одна точка поднялась.
#[inline]
fn mask_dab_tile(d: &MaskDab, key: Key, t: &mut Tile<u16>) -> bool {
    let (bx, by) = (key.0 * TILE, key.1 * TILE);
    if !mask_dab_hits_key(d, key) {
        return false;
    }
    let xa = d.x0.max(bx);
    let xb = d.x1.min(bx + TILE - 1);
    let mut hit = false;
    let outer2 = (d.reach + 1.0) * (d.reach + 1.0);
    let inner2 = d.inner * d.inner;
    let ya = d.y0.max(by);
    let yb = d.y1.min(by + TILE - 1);
    // Вся плитка в середине формы (`f = 1` с запасом в пару пикселей) — кладём разом.
    if d.inner > 2.0 {
        let cxa = (xa as f32 + 0.5 - d.x).abs();
        let cxb = (xb as f32 + 0.5 - d.x).abs();
        let cya = (ya as f32 + 0.5 - d.y).abs();
        let cyb = (yb as f32 + 0.5 - d.y).abs();
        let cx = cxa.max(cxb) + 0.01;
        let cyy = cya.max(cyb) + 0.01;
        let lim = d.inner - 2.0;
        if cx * cx + cyy * cyy <= lim * lim {
            fill_mask_full(&mut t.0[..]);
            return true;
        }
    }
    for y in ya..=yb {
        let cy = y as f32 + 0.5 - d.y;
        let w2 = outer2 - cy * cy;
        if w2 < 0.0 {
            continue;
        }
        let w = w2.sqrt() + 1.0;
        let ra = xa.max(floor_i(d.x - w));
        let rb = xb.min(ceil_i(d.x + w));
        if ra > rb {
            continue;
        }
        let row = ((y - by) * TILE) as usize;
        // Середина формы: `sqrt(d2) <= inner` с запасом в полтора пикселя — там `f = 1`
        // точно, значение формы всегда 16384, и вся широкая часть строки кладётся
        // максимумом с константой (16 точек за такт) без корня и деления.
        let (mut mid0, mut mid1) = (ra, ra - 1);
        if d.inner > 1.0 {
            let s2 = inner2 - cy * cy;
            if s2 > 0.0 {
                let s = s2.sqrt() - 1.5;
                if s > 0.0 {
                    let a0 = ceil_i(d.x - 0.5 - s).max(ra);
                    let a1 = floor_i(d.x - 0.5 + s).min(rb);
                    if a0 <= a1 {
                        mid0 = a0;
                        mid1 = a1;
                    }
                }
            }
        }
        if ra < mid0 {
            let i0 = row + (ra - bx) as usize;
            let n = (mid0 - ra) as usize;
            if mask_row(&mut t.0[i0..i0 + n], ra, d.x, cy, d.inner, d.edge, d.a) {
                hit = true;
            }
        }
        if mid0 <= mid1 {
            let i0 = row + (mid0 - bx) as usize;
            let n = (mid1 - mid0 + 1) as usize;
            fill_mask_full(&mut t.0[i0..i0 + n]);
            hit = true;
        }
        if mid1 < rb {
            let x1 = (mid1 + 1).max(ra);
            let i0 = row + (x1 - bx) as usize;
            let n = (rb - x1 + 1) as usize;
            if mask_row(&mut t.0[i0..i0 + n], x1, d.x, cy, d.inner, d.edge, d.a) {
                hit = true;
            }
        }
    }
    hit
}

/// Полная форма штриха (`f = 1`): значение 16384. Кладёт максимумом, 16 точек за шаг.
#[inline]
fn fill_mask_full(dst: &mut [u16]) {
    const FULL: u16 = 16384;
    let n = dst.len();
    let mut i = 0usize;
    #[cfg(target_arch = "x86_64")]
    if n >= 16 && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: avx2 проверен; функция пишет только внутрь [0, n).
        i = unsafe { fill_mask_full_avx2(dst.as_mut_ptr(), n) };
    }
    for v in &mut dst[i..] {
        if *v < FULL {
            *v = FULL;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn fill_mask_full_avx2(p: *mut u16, n: usize) -> usize {
    use std::arch::x86_64::*;
    let vv = _mm256_set1_epi16(16384);
    let mut i = 0usize;
    while i + 16 <= n {
        let old = _mm256_loadu_si256(p.add(i) as *const __m256i);
        _mm256_storeu_si256(p.add(i) as *mut __m256i, _mm256_max_epu16(old, vv));
        i += 16;
    }
    i
}

/// Строка формы: `v = (((f³ − f)·a + f)·16384) as i32`, `f = max(0, 1 − max(0, √d² − inner)/edge)`;
/// значение поднимает плитку максимумом. AVX2 считает те же операции IEEE-754 в том же порядке.
#[inline]
fn mask_row(dst: &mut [u16], x_from: i32, px: f32, cy: f32, inner: f32, edge: f32, a: f32) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if dst.len() >= 8 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: поддержка avx2 проверена, срез длиной не меньше 8.
            return unsafe { mask_row_avx2(dst.as_mut_ptr(), dst.len(), x_from, px, cy, inner, edge, a) };
        }
    }
    let mut hit = false;
    for (k, v) in dst.iter_mut().enumerate() {
        let x = x_from + k as i32;
        let cx = x as f32 + 0.5 - px;
        let e = ((cx * cx + cy * cy).sqrt() - inner).max(0.0);
        let f = (1.0 - e / edge).max(0.0);
        let val = (((f * f * f - f) * a + f) * 16384.0) as i32;
        if val > 0 {
            if (val as u16) > *v {
                *v = val as u16;
            }
            hit = true;
        }
    }
    hit
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mask_row_avx2(p: *mut u16, n: usize, x_from: i32, px: f32, cy: f32, inner: f32, edge: f32, a: f32) -> bool {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_ps();
    let zero_i = _mm256_setzero_si256();
    let one = _mm256_set1_ps(1.0);
    let half = _mm256_set1_ps(0.5);
    let pxv = _mm256_set1_ps(px);
    let cy2 = _mm256_setr_ps(cy * cy, cy * cy, cy * cy, cy * cy, cy * cy, cy * cy, cy * cy, cy * cy);
    let inner_v = _mm256_set1_ps(inner);
    let edge_v = _mm256_set1_ps(edge);
    let a_v = _mm256_set1_ps(a);
    let scale = _mm256_set1_ps(16384.0);
    let lanes = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
    let mut hitv = _mm256_setzero_si256();
    let mut i = 0usize;
    while i + 8 <= n {
        let xv = _mm256_add_ps(_mm256_cvtepi32_ps(_mm256_add_epi32(_mm256_set1_epi32(x_from + i as i32), lanes)), half);
        let cx = _mm256_sub_ps(xv, pxv);
        let d2 = _mm256_add_ps(_mm256_mul_ps(cx, cx), cy2);
        let dist = _mm256_sqrt_ps(d2);
        let e = _mm256_max_ps(_mm256_sub_ps(dist, inner_v), zero);
        let f = _mm256_max_ps(_mm256_sub_ps(one, _mm256_div_ps(e, edge_v)), zero);
        let f3 = _mm256_mul_ps(_mm256_mul_ps(f, f), f);
        let prof = _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(f3, f), a_v), f);
        let val = _mm256_cvttps_epi32(_mm256_mul_ps(prof, scale));
        let pos = _mm256_cmpgt_epi32(val, zero_i);
        hitv = _mm256_or_si256(hitv, pos);
        let old = _mm256_cvtepu16_epi32(_mm_loadu_si128(p.add(i) as *const __m128i));
        let nw = _mm256_max_epi32(old, _mm256_and_si256(val, pos));
        let packed = _mm_packus_epi32(_mm256_castsi256_si128(nw), _mm256_extracti128_si256::<1>(nw));
        _mm_storeu_si128(p.add(i) as *mut __m128i, packed);
        i += 8;
    }
    let mut hit = _mm256_testz_si256(hitv, hitv) == 0;
    while i < n {
        let x = x_from + i as i32;
        let cx = x as f32 + 0.5 - px;
        let e = ((cx * cx + cy * cy).sqrt() - inner).max(0.0);
        let f = (1.0 - e / edge).max(0.0);
        let val = (((f * f * f - f) * a + f) * 16384.0) as i32;
        if val > 0 {
            let v = *p.add(i);
            if (val as u16) > v {
                *p.add(i) = val as u16;
            }
            hit = true;
        }
        i += 1;
    }
    hit
}

/// Самая жёсткая ступень от 20 px: форма отпечатка в маску штриха — максимумом.
fn add_to_hard_mask(mask: &mut MaskMap, px: f32, py: f32, shape: &Shape, bounds: Option<(i32, i32)>) {    let Some((inner, edge, a)) = shape.mask() else { return };
    let reach = inner + edge + 1.0;
    let (x0, x1) = ((px - reach).floor() as i32, (px + reach).ceil() as i32);
    let (y0, y1) = ((py - reach).floor() as i32, (py + reach).ceil() as i32);
    // по плиткам: плитка берётся из таблицы один раз, строка — только в пределах круга (с
    // запасом); значения те же, что при обходе по точкам
    let paint = |key: Key, t: &mut Tile<u16>| -> bool {
        let (bx, by) = (key.0 * TILE, key.1 * TILE);
        let mut hit = false;
        for y in y0.max(by)..=y1.min(by + TILE - 1) {
            let cy = y as f32 + 0.5 - py;
            let w2 = (reach + 1.0) * (reach + 1.0) - cy * cy;
            if w2 < 0.0 {
                continue;
            }
            let w = w2.sqrt() + 1.0;
            let (ra, rb) = (x0.max(bx).max((px - w).floor() as i32), x1.min(bx + TILE - 1).min((px + w).ceil() as i32));
            let row = ((y - by) * TILE) as usize;
            for x in ra..=rb {
                let cx = x as f32 + 0.5 - px;
                let e = ((cx * cx + cy * cy).sqrt() - inner).max(0.0);
                let f = (1.0 - e / edge).max(0.0);
                let v = (((f * f * f - f) * a + f) * 16384.0) as i32;
                if v > 0 {
                    let i = row + (x - bx) as usize;
                    t.0[i] = t.0[i].max(v as u16);
                    hit = true;
                }
            }
        }
        hit
    };
    let keys: Vec<Key> = (y0.div_euclid(TILE)..=y1.div_euclid(TILE)).flat_map(|ty| (x0.div_euclid(TILE)..=x1.div_euclid(TILE)).map(move |tx| (tx, ty))).filter(|k| bounds.is_none_or(|(w, h)| k.0 * TILE < w && (k.0 + 1) * TILE > 0 && k.1 * TILE < h && (k.1 + 1) * TILE > 0)).collect();
    let threads = crate::threads();
    if keys.len() < 64 || threads < 2 {
        for key in keys {
            match mask.tiles.get_mut(&key) {
                Some(t) => {
                    paint(key, t);
                }
                None => {
                    let mut t = Tile::filled(0);
                    if paint(key, &mut t) {
                        mask.tiles.insert(key, t);
                    }
                }
            }
        }
        return;
    }
    // большой отпечаток: плитки — параллельно
    let mut jobs: Vec<(Key, Option<Tile<u16>>, bool)> = keys.into_iter().map(|k| { let t = mask.tiles.remove(&k); let had = t.is_some(); (k, t, had) }).collect();
    crate::par::for_each(&mut jobs, |(key, tile, keep)| {
        let t = tile.get_or_insert_with(|| Tile::filled(0));
        // оставить плитку: была раньше или отпечаток её задел
        *keep |= paint(*key, t);
    });
    for (key, tile, keep) in jobs {
        // новая плитка, которую отпечаток не задел, не нужна (как раньше)
        if let Some(t) = tile.filter(|_| keep) {
            mask.tiles.insert(key, t);
        }
    }
}

/// Строки отпечатка в пределах `rows` и столбцов `cols`: `f(y, x_from, x_to, покрытия)`,
/// покрытие точки x — `покрытия[x - x_from]`. `mask` — маска штриха самой жёсткой
/// ступени от 20 px: покрытие не больше её.
fn for_rows(d: &Pending, mask: &MaskMap, rows: std::ops::Range<i32>, cols: std::ops::Range<i32>, mut f: impl FnMut(i32, i32, i32, &[f32])) {
    let masked = d.shape.mask().is_some();
    let reach = d.shape.outer() + 1.0;
    let (x0, x1) = ((d.x - reach).floor() as i32, (d.x + reach).ceil() as i32);
    let (y0, y1) = ((d.y - reach).floor() as i32, (d.y + reach).ceil() as i32);
    // только строки из `rows`: полосы потоков и плитки не перебирают чужие строки
    let (y0, y1) = (y0.max(rows.start), y1.min(rows.end - 1));
    let clip = d.shape.clip_r();
    let flat_cov = d.shape.coverage(0.0);
    // внутри этого круга покрытие постоянно — без корня; маска и текстура — всё равно после
    let flat_r2 = d.shape.flat_r2();
    // покрытие строки — одним плотным циклом в буфер (без вызова на каждую точку)
    let mut covs: Vec<f32> = Vec::new();
    let mut mrow: Vec<u16> = Vec::new();
    for y in y0..=y1 {
        let cy = y as f32 + 0.5 - d.y;
        let (mut ra, mut rb) = (x0, x1);
        if let Some(cr) = clip {
            let w2 = cr * cr - cy * cy;
            if w2 < 0.0 {
                continue;
            }
            let w = w2.sqrt() + 1.0;
            ra = ra.max((d.x - 0.5 - w).floor() as i32);
            rb = rb.min((d.x - 0.5 + w).ceil() as i32);
        }
        let (ra, rb) = (ra.max(cols.start), rb.min(cols.end - 1));
        if ra > rb {
            continue;
        }
        if masked {
            // строка маски: плитка из таблицы — раз на TILE точек, а не на каждую
            mrow.clear();
            let mut x = ra;
            while x <= rb {
                let end = rb.min((x.div_euclid(TILE) + 1) * TILE - 1);
                match mask.tiles.get(&key_of(x, y)) {
                    Some(t) => {
                        let i = crate::tile::index_of(x, y);
                        mrow.extend_from_slice(&t.0[i..i + (end - x + 1) as usize]);
                    }
                    None => mrow.resize(mrow.len() + (end - x + 1) as usize, 0),
                }
                x = end + 1;
            }
        }
        covs.clear();
        covs.extend((ra..=rb).map(|x| {
            let cx = x as f32 + 0.5 - d.x;
            let d2 = cx * cx + cy * cy;
            let mut cov = if d2 < flat_r2 { flat_cov } else { d.shape.coverage_at(cx, cy, d2) };
            if masked {
                cov = cov.min(mrow[(x - ra) as usize] as f32 / 16384.0);
            }
            match &d.grain {
                Some(g) => {
                    let fr = d.shape.form_radius();
                    g.apply(cov, x, y, if fr > 0.0 { form_ramp(d2, fr) } else { 1.0 })
                }
                None => cov,
            }
        }));
        f(y, ra, rb, &covs);
    }
}

/// Сетка над пачкой по полосам строк: каждая полоса выделяется, заполняется и считается в своём
/// потоке (у огромных кистей сетка — сотни мегабайт, выделять её одним куском в одном потоке
/// дороже самого счёта). Полосы — по `per` строк, последняя короче.
struct Bands<T> {
    x0: i32,
    y0: i32,
    w: usize,
    per: usize,
    parts: Vec<Vec<T>>,
}

impl<T: Copy + Send + Sync + 'static> Bands<T> {
    /// `f(ya, yb, полоса)` для строк `ya..yb`; полоса — `(yb - ya) × w`, начало — `x0`.
    fn run<R: Send + 'static>(batch: &[Pending], fill: T, f: impl Fn(i32, i32, &mut [T]) -> R + Sync) -> (Self, Vec<R>) {
        let (x0, y0, w, h) = batch_bounds(batch);
        let threads = crate::threads();
        let bands = if w * h < 40_000 || threads < 2 { 1 } else { threads };
        let per = h.div_ceil(bands).max(1);
        let count = if w == 0 { 0 } else { h.div_ceil(per) };
        let job = |n: usize| {
            let rows = per.min(h - n * per);
            let ya = y0 + (n * per) as i32;
            let mut v = vec![fill; rows * w];
            let r = f(ya, ya + rows as i32, &mut v);
            (v, r)
        };
        let out: Vec<(Vec<T>, R)> = if count <= 1 {
            (0..count).map(job).collect()
        } else {
            crate::par::collect(count, job)
        };
        let (parts, res) = out.into_iter().unzip();
        (Bands { x0, y0, w, per, parts }, res)
    }
    fn get(&self, x: i32, y: i32) -> T {
        let row = (y - self.y0) as usize;
        let b = row / self.per;
        self.parts[b][(row - b * self.per) * self.w + (x - self.x0) as usize]
    }
}

/// Прямоугольник пачки отпечатков: x0, y0, ширина, высота.
/// Счётчики покрытия `stroke.a` для `PAINT_STROKE_DEBUG`: сколько плиток пробегается заново,
/// а сколько уже набрано до потолка (набрать 4096 точек на отпечаток незачем).
static WET_TILES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WET_SKIP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Перебирать ли плитки, уже набранные до потолка (`PAINT_MASK_SKIP=0` — для сверки).
fn mask_skip() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("PAINT_MASK_SKIP").map(|s| s != "0").unwrap_or(true))
}

fn batch_bounds(batch: &[Pending]) -> (i32, i32, usize, usize) {
    let mut b = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for d in batch {
        let reach = d.shape.outer() + 1.0;
        b.0 = b.0.min((d.x - reach).floor() as i32);
        b.1 = b.1.min((d.y - reach).floor() as i32);
        b.2 = b.2.max((d.x + reach).ceil() as i32);
        b.3 = b.3.max((d.y + reach).ceil() as i32);
    }
    (b.0, b.1, (b.2 - b.0 + 1).max(0) as usize, (b.3 - b.1 + 1).max(0) as usize)
}

/// Пиксель сдвигается к краске `paint` (предумноженной, 0..=1) на долю `a`.
/// Маркер кладёт отпечатки слабее остальных кистей «Ver1»: множитель подобран по живой SAI 2017
/// (перекраска непрозрачного при нажиме 0,3 / 0,5 / 0,75 — 0,66 / 0,84 / 0,954;
/// docs/16-mixing.md); 0,41 — после перехода жёсткой ступени на код образца (0.8.11). По коду образца не объяснён.
const MARKER_DAB_SCALE: f32 = 0.41;

fn marker_dab_scale() -> f32 {
    MARKER_DAB_SCALE
}

/// Маркер, как в образце: из двух результатов — «перекрасить цветом кисти, сохранив
/// непрозрачность пикселя» и обычного «сдвинуть к краске пачки» — берётся тот, что
/// непрозрачнее; при равенстве — перекраска. Поэтому на непрозрачном Маркер кладёт чистый цвет и
/// не тянет подхваченное дальше, а краска с примесью ложится только туда, где было прозрачнее.
fn lay_marker(px: Px, paint: [f64; 4], brush: [f64; 3], a: f64) -> Px {
    let k = ONE as f64;
    let v = px.map(|c| c as f64 / k);
    let mut normal = [0.0f64; 4];
    let mut recolour = [0.0f64; 4];
    for i in 0..4 {
        normal[i] = v[i] + (paint[i] - v[i]) * a;
        let target = if i < 3 { brush[i] * v[3] } else { v[3] };
        recolour[i] = v[i] + (target - v[i]) * a;
    }
    // сравнение — в шкале образца (0x4000 = 1): разница меньше его шага не считается
    let q14 = |v: f64| (v * 16384.0).round() as i32;
    let out = if q14(recolour[3]) < q14(normal[3]) { normal } else { recolour };
    let q = |v: f64| (v.clamp(0.0, 1.0) * k + 0.5) as u16;
    let al = q(out[3]);
    [q(out[0]).min(al), q(out[1]).min(al), q(out[2]).min(al), al]
}

fn lay(px: Px, paint: [f64; 4], a: f64, preserve_opacity: bool) -> Px {
    let k = ONE as f64;
    let mut out = [0.0f64; 4];
    for i in 0..4 {
        let v = px[i] as f64 / k;
        out[i] = v + (paint[i] - v) * a;
    }
    if preserve_opacity {
        // непрозрачность остаётся прежней, меняется только цвет
        let old = px[3] as f64 / k;
        let s = if out[3] > 1e-9 { old / out[3] } else { 0.0 };
        for v in out.iter_mut().take(3) {
            *v *= s;
        }
        out[3] = old;
    }
    let q = |v: f64| (v.clamp(0.0, 1.0) * k + 0.5) as u16;
    let a = q(out[3]);
    [q(out[0]).min(a), q(out[1]).min(a), q(out[2]).min(a), a]
}

#[cfg(test)]
mod radial_tests {
    use super::*;

    /// Симметрия по кругу: 3 части с отражением — 6 копий на одном расстоянии от центра, первая —
    /// сама точка, отражение первой оси — вертикаль.
    #[test]
    fn radial_symmetry_copies() {
        let r = Radial { cx: 100.0, cy: 100.0, angle: 0.0, n: 3, mirror: true };
        let c = r.copies(130.0, 60.0);
        assert_eq!(c.len(), 6);
        for (x, y) in &c {
            assert!((((x - 100.0).powi(2) + (y - 100.0).powi(2)).sqrt() - 50.0).abs() < 1e-3);
        }
        assert!((c[0].0 - 130.0).abs() < 1e-4 && (c[0].1 - 60.0).abs() < 1e-4);
        // отражение через вертикальную ось: (70, 60)
        assert!((c[3].0 - 70.0).abs() < 1e-3 && (c[3].1 - 60.0).abs() < 1e-3);
        // без отражения — только повороты; 1 часть без отражения — сама точка
        assert_eq!(Radial { mirror: false, ..r }.copies(130.0, 60.0).len(), 3);
        assert_eq!(Radial { n: 1, mirror: false, ..r }.copies(130.0, 60.0), vec![(130.0, 60.0)]);
    }
}

#[cfg(test)]
mod hardness_tests {
    use super::*;

    fn square_tip(n: usize) -> Arc<Stamp> {
        Arc::new(Stamp::new(n, n, vec![255; n * n], None))
    }

    /// Картинка-отпечаток смягчается жёсткостью: 100 % — та же картинка, ниже — край мягче
    /// (формула PhotoCraft), а круг `Stamp::disc` повторно не смягчается — в нём жёсткость уже есть.
    #[test]
    fn image_tip_softens_with_hardness() {
        let st = square_tip(64);
        let hard = st.softened(1.0);
        assert!(Arc::ptr_eq(&hard, &st), "100 % должно возвращать исходную картинку");
        let mid = st.softened(0.5);
        assert!(!Arc::ptr_eq(&mid, &st));
        assert!(Arc::ptr_eq(&mid, &st.softened(0.5)), "кэш одной жёсткости должен возвращать ту же копию");
        let soft = st.softened(0.0);
        assert_eq!(hard.alpha[32 * 64 + 32], 255);
        assert_eq!(mid.alpha[32 * 64 + 32], 255, "центр остаётся непрозрачным");
        assert!(mid.alpha[0] < 20 && soft.alpha[0] < 8, "угол к краю гаснет: {} / {}", mid.alpha[0], soft.alpha[0]);
        let sum = |s: &Stamp| s.alpha.iter().map(|&a| a as u64).sum::<u64>();
        assert!(sum(&soft) * 10 < sum(&mid) * 9, "0 % заметно мягче 50 %: {} против {}", sum(&soft), sum(&mid));
        assert!(sum(&mid) * 10 < sum(&hard) * 9, "50 % должна убирать край заметно: {} против {}", sum(&mid), sum(&hard));

        let disc = Arc::new(Stamp::disc(0.5));
        assert!(Arc::ptr_eq(&disc.softened(0.0), &disc), "круг с готовой жёсткостью не смягчается второй раз");

        let colored = Arc::new(Stamp::new(8, 8, vec![255; 64], Some(vec![[10, 20, 30]; 64])));
        assert_eq!(colored.softened(0.5).color.as_ref().unwrap()[0], [10, 20, 30], "цвет отпечатка сохраняется");
    }

    /// Замер стоимости подготовки смягчённой копии 512×512 (один раз на жёсткость).
    #[test]
    #[ignore]
    fn hardness_soften_cost() {
        let n = 512;
        let st = Arc::new(Stamp::new(n, n, vec![128; n * n], None));
        let t = std::time::Instant::now();
        let s = st.softened(0.5);
        eprintln!("soften 512x512: {:.2} ms (alpha[0]={})", t.elapsed().as_secs_f64() * 1000.0, s.alpha[0]);
    }

    /// Жёсткость доходит до настоящего штриха картинкой: при 50 % суммарное покрытие одного
    /// отпечатка меньше, чем при 100 %, и это видно уже на одном отпечатке.
    #[test]
    fn stroke_tip_uses_hardness() {
        let coverage = |hardness: f32| -> f32 {
            let mut params = BrushParams::default();
            params.size = 40.0;
            params.hardness = hardness;
            params.spacing = 1.0;
            params.size_by_pressure = false;
            params.density_by_pressure = false;
            let mut st = Stroke::new(params);
            st.set_grain(Some(Grain {
                blot: None,
                texture: None,
                paper: false,
                by_min_density: false,
                noise: None,
                blot_flip: false,
                blot_flip_alpha: true,
                blot_sharpen: false,
                tex_flip: false,
                bristle: None,
                tip: Some(Tip::new(square_tip(32))),
                proc: None,
            }));
            st.dab(InputPoint { x: 50.0, y: 50.0, pressure: 1.0 });
            let q = st.queued.last().expect("отпечаток не поставлен");
            let mut sum = 0.0f32;
            for y in q.y0..=q.y1 {
                for x in q.x0..=q.x1 {
                    let cx = x as f32 + 0.5 - q.p.x;
                    let cy = y as f32 + 0.5 - q.p.y;
                    sum += q.shape.coverage_at(cx, cy, cx * cx + cy * cy);
                }
            }
            sum
        };
        let hard = coverage(1.0);
        let mid = coverage(0.5);
        let soft = coverage(0.0);
        assert!(hard > 100.0, "жёсткий отпечаток должен покрывать площадь: {hard}");
        assert!(mid < hard * 0.9, "50 % должно заметно уменьшать покрытие: {mid} против {hard}");
        assert!(soft < mid * 0.8, "0 % должно быть ещё мягче: {soft} против {mid}");
    }
}

#[cfg(test)]
mod wet_alpha_tests {
    use super::*;

    /// C3 V1: `a = prev + (ceiling - prev) * deposit`, где deposit при flow=1 равен покрытию.
    /// При плотности 0,5 первый отпечаток даёт ровно 0,5, а не 1,0 (старая формула `1 - prev`).
    #[test]
    fn ceiling_limits_first_deposit() {
        let p = InputPoint { x: 32.5, y: 32.5, pressure: 1.0 };
        let placed = Placed::new(p, Shape::Binary(10.0, 1.0), 0.5, None, None);
        let mut tile = Some(Tile::filled(0u16));
        assert!(placed.paint_wet_tile((0, 0), &mut tile, None), "cap={} flat={} r2={}", placed.cap, placed.flat_cov, placed.flat_r2);
        let i = 32usize * TILE as usize + 32;
        assert_eq!(tile.as_ref().unwrap().0[i], (0.5 * ONE as f32 + 0.5) as u16);
        // повторный отпечаток не выходит за потолок (может уже не изменить пиксель)
        let _ = placed.paint_wet_tile((0, 0), &mut tile, None);
        assert_eq!(tile.as_ref().unwrap().0[i], (0.5 * ONE as f32 + 0.5) as u16);
    }
}

#[cfg(test)]
mod spacing_tests {
    use super::*;

    fn stamp() -> Arc<Stamp> {
        Arc::new(Stamp::new(4, 4, vec![255; 16], None))
    }

    fn tip(ratio: f32) -> Grain {
        Grain {
            blot: None,
            texture: None,
            paper: false,
            by_min_density: false,
            noise: None,
            blot_flip: false,
            blot_flip_alpha: true,
            blot_sharpen: false,
            tex_flip: false,
            bristle: None,
            tip: Some(Tip { stamp: stamp(), angle: 0.0, angle_jitter: 0.0, ratio, follow: false, more: Vec::new(), random: false }),
            proc: None,
        }
    }

    /// Отпечатки на пути длиной `len` при постоянном нажиме; `dyn_size` — множитель размера
    /// из своей динамики (как «нажим → размер», но без второго учёта нажима в `diameter_at`).
    fn dabs(size: f32, spacing: f32, ratio: Option<f32>, dyn_size: Option<f32>, pressure: f32) -> usize {
        let params = BrushParams {
            size,
            size_by_pressure: false,
            density_by_pressure: false,
            spacing,
            ..BrushParams::default()
        };
        let mut st = Stroke::new(params);
        if let Some(k) = dyn_size {
            st.dyn_hook = Some(Box::new(move |_| crate::dynamics::DynEffect { size: k, ..Default::default() }));
        }
        if let Some(r) = ratio {
            st.grain = Some(tip(r));
        }
        st.add_points(&[
            InputPoint { x: 10.0, y: 50.0, pressure },
            InputPoint { x: 410.0, y: 50.0, pressure },
        ]);
        st.dab_count
    }

    /// Шаг отпечатка-картинки — доля настоящего диаметра: при удвоении размера отпечатков вдвое
    /// меньше (раньше шаг считался по номинальному размеру и не следовал за реальным).
    #[test]
    fn tip_spacing_is_proportional_to_size() {
        let small = dabs(40.0, 0.25, Some(1.0), None, 1.0) as f32;
        let mid = dabs(80.0, 0.25, Some(1.0), None, 1.0) as f32;
        let big = dabs(160.0, 0.25, Some(1.0), None, 1.0) as f32;
        assert!((small / mid - 2.0).abs() < 0.12, "40/80: {small} / {mid}");
        assert!((mid / big - 2.0).abs() < 0.12, "80/160: {mid} / {big}");
    }

    /// «减少扁平画笔的波纹»: шаг — доля настоящей толщины пера, а не фиксированные 0,5 диаметра.
    #[test]
    fn flat_tip_spacing_uses_thickness_ratio() {
        let full = dabs(80.0, 0.25, Some(1.0), None, 1.0) as f32;
        let flat = dabs(80.0, 0.25, Some(0.25), None, 1.0) as f32;
        assert!((flat / full - 4.0).abs() < 0.5, "толщина 0,25: {flat} против {full}");
    }

    /// Шаг следует за диаметром, который меняет динамика «нажим → размер», а не за номиналом.
    #[test]
    fn tip_spacing_follows_dynamic_diameter() {
        let full = dabs(100.0, 0.25, Some(1.0), Some(1.0), 1.0) as f32;
        let half = dabs(100.0, 0.25, Some(1.0), Some(0.5), 1.0) as f32;
        assert!((half / full - 2.0).abs() < 0.2, "нажим 0,5: {half} против {full}");
    }

    /// `spacing = 0` у отпечатка-картинки — тот же шаг, что у круглой кисти того же диаметра:
    /// иначе смешивающая кисть с картинкой реже подхватывает краску и темнеет не как круглая.
    #[test]
    fn tip_default_step_matches_round() {
        let round = dabs(250.0, 0.0, None, None, 1.0) as f32;
        let picture = dabs(250.0, 0.0, Some(1.0), None, 1.0) as f32;
        assert!((picture / round - 1.0).abs() < 0.05, "картинка {picture}, круг {round}");
    }

    /// «Дрожание угла»: каждый отпечаток получает свой случайный доворот в пределах ±jitter;
    /// при нуле — угол прежний, отпечатки совпадают.
    #[test]
    fn tip_angle_jitter_rotates_each_stamp() {
        let tip_angle = |st: &Stroke| match &st.queued.last().expect("нет отпечатка").shape {
            Shape::Stamp(s) => s.sin.atan2(s.cos),
            _ => panic!("ожидался отпечаток-картинка"),
        };
        let mut params = BrushParams::default();
        params.size = 40.0;
        params.spacing = 1.0;
        params.size_by_pressure = false;
        params.density_by_pressure = false;
        // без разброса угол один и тот же
        let mut zero = Stroke::new(params);
        zero.set_grain(Some(tip(1.0)));
        zero.dab(InputPoint { x: 50.0, y: 50.0, pressure: 1.0 });
        let a0 = tip_angle(&zero);
        zero.dab(InputPoint { x: 80.0, y: 50.0, pressure: 1.0 });
        let a1 = tip_angle(&zero);
        assert_eq!(a0, a1, "при jitter = 0 угол не меняется");

        // с разбросом ±1 рад углы разные и укладываются в ±1 рад
        let mut g = tip(1.0);
        g.tip.as_mut().unwrap().angle_jitter = 1.0;
        let mut jit = Stroke::new(params);
        jit.set_grain(Some(g));
        let mut angles = Vec::new();
        for k in 0..12 {
            jit.dab(InputPoint { x: 50.0 + k as f32 * 30.0, y: 50.0, pressure: 1.0 });
            let a = tip_angle(&jit);
            assert!(a.abs() <= 1.0001, "доворот {a} вне ±jitter");
            angles.push(a);
        }
        let max = angles.iter().cloned().fold(f32::MIN, f32::max);
        let min = angles.iter().cloned().fold(f32::MAX, f32::min);
        assert!(max - min > 0.8, "отпечатки почти не поворачиваются: {angles:?}");
    }
}

#[cfg(test)]
mod stamp_density_tests {
    use super::*;

    fn stamp() -> Arc<Stamp> {
        // 4×4, вся площадь — краска: центр отпечатка покрыт полностью
        Arc::new(Stamp::new(4, 4, vec![255; 16], None))
    }

    /// Один отпечаток-картинку смешивающей кистью — на белое; возвращает красный канал центра
    /// (0 — чёрное, ONE — нетронутое белое).
    fn run(density: f32, min_density: f32, by_pressure: bool, pressure: f32) -> u16 {
        let params = BrushParams {
            size: 40.0,
            density,
            min_density,
            density_by_pressure: by_pressure,
            spacing: 2.0,
            // «混色 0»: краска не смешивается с холстом, но путь остаётся смешивающим.
            // Смешивание от нажима выключено: проверяем именно плотность, а не его порог.
            mix: Some(crate::mix::MixParams { blend_by_pressure: false, blur_by_pressure: false, ..crate::mix::MixParams::new(0.0, 0.0, 0.5) }),
            ..BrushParams::default()
        };
        let mut st = Stroke::new(params);
        st.grain = Some(Grain {
            blot: None,
            texture: None,
            paper: false,
            by_min_density: false,
            noise: None,
            blot_flip: false,
            blot_flip_alpha: true,
            blot_sharpen: false,
            tex_flip: false,
            bristle: None,
            tip: Some(Tip::new(stamp())),
            proc: None,
        });
        st.dab(InputPoint { x: 64.0, y: 64.0, pressure });
        let mut pixels = ColorMap::new();
        let white = crate::pixel::from_rgba8([255, 255, 255, 255]);
        pixels.write_rect(0, 0, 128, 128, &vec![white; 128 * 128]);
        let mut originals = HashMap::new();
        let sel = crate::selection::Selection::default();
        let _ = st.paint_mixed(&mut pixels, [0, 0, 0], false, &sel, &mut originals, true, None);
        pixels.get(64, 64)[0]
    }

    /// Концентрация кисти должна ограничивать отпечаток-картинку и в смешивающем пути: при
    /// большом шаге (`spacing = 2`) один отпечаток решается почти в целевую плотность.
    #[test]
    fn stamp_density_caps_mixing_brush() {
        let full = run(1.0, 0.0, false, 1.0);
        let light = run(0.3, 0.0, false, 1.0);
        assert!(full < 64, "плотность 1 — почти чёрное, а не {full}");
        let want = (0.7 * ONE as f32) as i32;
        assert!((light as i32 - want).abs() < 300, "плотность 0,3: центр {light}, ждали ~{want}");
    }

    /// «Минимальная концентрация» + нажим: слабый нажим даёт заметно менее плотный отпечаток.
    #[test]
    fn stamp_density_follows_pressure_in_mixing_brush() {
        let full = run(1.0, 0.0, true, 1.0);
        let low = run(1.0, 0.0, true, 0.3);
        assert!(full < 64, "полный нажим — почти чёрное, а не {full}");
        let darkness = 1.0 - low as f32 / ONE as f32;
        assert!((darkness - 0.3).abs() < 0.06, "нажим 0,3: затемнение {darkness:.2}, ждали ~0,30");
    }

    /// Длинный мазок с плавным нажимом: плотность должна оставаться разной вдоль мазка, а не
    /// «насыщаться» до одного цвета из-за наложения множества отпечатков.
    #[test]
    fn stamp_density_stays_apart_along_mixing_stroke() {
        let params = BrushParams {
            size: 80.0,
            density: 1.0,
            min_density: 0.0,
            density_by_pressure: true,
            size_by_pressure: false,
            spacing: 0.02,
            mix: Some(crate::mix::MixParams { blend_by_pressure: false, blur_by_pressure: false, ..crate::mix::MixParams::new(0.0, 0.0, 0.5) }),
            ..BrushParams::default()
        };
        let mut st = Stroke::new(params);
        st.grain = Some(Grain {
            blot: None,
            texture: None,
            paper: false,
            by_min_density: false,
            noise: None,
            blot_flip: false,
            blot_flip_alpha: true,
            blot_sharpen: false,
            tex_flip: false,
            bristle: None,
            tip: Some(Tip::new(stamp())),
            proc: None,
        });
        let pts: Vec<InputPoint> = (0..=200)
            .map(|i| {
                let t = i as f32 / 200.0;
                InputPoint { x: 20.0 + t * 460.0, y: 100.0, pressure: 0.1 + 0.9 * t }
            })
            .collect();
        st.add_points(&pts);
        let mut pixels = ColorMap::new();
        let white = crate::pixel::from_rgba8([255, 255, 255, 255]);
        pixels.write_rect(0, 0, 520, 200, &vec![white; 520 * 200]);
        let mut originals = HashMap::new();
        let sel = crate::selection::Selection::default();
        let _ = st.paint_mixed(&mut pixels, [0, 0, 0], false, &sel, &mut originals, true, None);
        let at = |x: i32| pixels.get(x, 100)[0] as f32 / ONE as f32;
        let (low, high) = (at(40), at(500));
        println!("нажим 0,1: {low:.3}; нажим 1,0: {high:.3}");
        assert!(high < low - 0.15, "плотность должна расти с нажимом: {low:.3} -> {high:.3}");
    }

    /// Диагностика: отпечаток-картинка в смешивающем штрихе должен брать цвет холста.
    /// Цветной кончик в смешивающей кисти не должен подменять краску своим цветом:
    /// при смешивании 100 % на синем холсте мазок обязан стать синим, а не красным.
    #[test]
    fn stamp_mixing_picks_canvas_colour() {
        for coloured in [false, true] {
            let stamp = Arc::new(Stamp::new(4, 4, vec![255; 16], coloured.then(|| vec![[255, 0, 0]; 16])));
            let params = BrushParams {
                size: 40.0,
                density: 1.0,
                spacing: 2.0,
                mix: Some(crate::mix::MixParams { blend_by_pressure: false, blur_by_pressure: false, ..crate::mix::MixParams::new(1.0, 0.0, 0.5) }),
                ..BrushParams::default()
            };
            let mut st = Stroke::new(params);
            st.grain = Some(Grain {
                blot: None,
                texture: None,
                paper: false,
                by_min_density: false,
                noise: None,
                blot_flip: false,
                blot_flip_alpha: true,
                blot_sharpen: false,
                tex_flip: false,
                bristle: None,
                tip: Some(Tip::new(stamp)),
                proc: None,
            });
            st.dab(InputPoint { x: 64.0, y: 64.0, pressure: 1.0 });
            let mut pixels = ColorMap::new();
            let blue = crate::pixel::from_rgba8([0, 0, 255, 255]);
            pixels.write_rect(0, 0, 128, 128, &vec![blue; 128 * 128]);
            let mut originals = HashMap::new();
            let sel = crate::selection::Selection::default();
            let _ = st.paint_mixed(&mut pixels, [0, 0, 0], false, &sel, &mut originals, true, None);
            let c = pixels.get(64, 64);
            println!("stamp mixing center (coloured={coloured}): {c:?}");
            assert!(c[2] > 32000 && c[0] < 1000, "кончик должен взять синий холст, а не свой красный: {c:?}");
        }
    }

    /// Цветной кончик без смешивания по-прежнему кладёт собственный цвет.
    #[test]
    fn coloured_stamp_keeps_own_colour_without_mixing() {
        let stamp = Arc::new(Stamp::new(4, 4, vec![255; 16], Some(vec![[255, 0, 0]; 16])));
        let params = BrushParams { size: 40.0, density: 1.0, spacing: 2.0, ..BrushParams::default() };
        let mut st = Stroke::new(params);
        st.grain = Some(Grain {
            blot: None,
            texture: None,
            paper: false,
            by_min_density: false,
            noise: None,
            blot_flip: false,
            blot_flip_alpha: true,
            blot_sharpen: false,
            tex_flip: false,
            bristle: None,
            tip: Some(Tip::new(stamp)),
            proc: None,
        });
        st.dab(InputPoint { x: 64.0, y: 64.0, pressure: 1.0 });
        let mut pixels = ColorMap::new();
        let blue = crate::pixel::from_rgba8([0, 0, 255, 255]);
        pixels.write_rect(0, 0, 128, 128, &vec![blue; 128 * 128]);
        let mut originals = HashMap::new();
        let sel = crate::selection::Selection::default();
        let _ = st.paint_mixed(&mut pixels, [0, 0, 0], false, &sel, &mut originals, true, None);
        let c = pixels.get(64, 64);
        assert!(c[0] > 32000 && c[2] < 1000, "без смешивания цвет кончика должен остаться красным: {c:?}");
    }

    /// Узор с холста кладёт цвет и альфу образца через покрытие отпечатка.
    #[test]
    fn pattern_stroke_lays_patch_colours_and_alpha() {
        // Синяя рамка 8×8 с прозрачной серединой 4×4.
        let mut patch = vec![[0u8, 0, 255, 255]; 64];
        for y in 2..6 {
            for x in 2..6 {
                patch[y * 8 + x] = [0, 0, 0, 0];
            }
        }
        let pattern = ColorPattern::from_rgba8(8, 8, &patch);
        let params = BrushParams { size: 30.0, density: 1.0, spacing: 2.0, ..BrushParams::default() };
        let mut st = Stroke::new(params);
        st.set_pattern(Some(pattern));
        assert!(st.pattern_paints());
        st.dab(InputPoint { x: 64.0, y: 64.0, pressure: 1.0 });
        let mut pixels = ColorMap::new();
        let mut originals = HashMap::new();
        let sel = crate::selection::Selection::default();
        let _ = st.paint_mixed(&mut pixels, [255, 0, 0], false, &sel, &mut originals, true, None);
        // середина образца прозрачная — центр отпечатка не закрашен
        assert_eq!(pixels.get(64, 64)[3], 0);
        // вокруг центра — синий из образца
        let c = pixels.get(54, 64);
        assert!(c[2] > 20000 && c[0] < 1000 && c[3] > 20000, "край образца должен быть синим: {c:?}");
    }

    /// Смешивающая кисть в режиме узора тоже кладёт образец (без смешивания с холстом):
    /// иначе «вода/смешивание» отключали узор и мазок выходил сплошным цветом.
    #[test]
    fn pattern_stroke_on_mixing_brush_lays_patch() {
        let patch = vec![[0u8, 0, 255, 255]; 64];
        let pattern = ColorPattern::from_rgba8(8, 8, &patch);
        let params = BrushParams {
            size: 30.0,
            density: 1.0,
            spacing: 2.0,
            mix: Some(crate::mix::MixParams::new(0.5, 0.2, 0.5)),
            ..BrushParams::default()
        };
        let mut st = Stroke::new(params);
        st.set_pattern(Some(pattern));
        assert!(st.is_mixing() && st.pattern_paints());
        st.dab(InputPoint { x: 64.0, y: 64.0, pressure: 1.0 });
        let mut pixels = ColorMap::new();
        let mut originals = HashMap::new();
        let sel = crate::selection::Selection::default();
        let _ = st.paint_mixed(&mut pixels, [255, 0, 0], false, &sel, &mut originals, true, None);
        let c = pixels.get(64, 64);
        assert!(c[2] > 20000 && c[0] < 1000 && c[3] > 20000, "смешивающая кисть должна класть синий образец: {c:?}");
    }

    /// Отпечаток-картинка с непрозрачностью на отпечаток: каждый следующий отпечаток
    /// продолжает смешивать цвет с той же долей, а не прыгает сразу к полной непрозрачности.
    #[test]
    fn stamp_mix_blends_progressively() {
        let d = Pending {
            x: 64.0,
            y: 64.0,
            pressure: 1.0,
            shape: Shape::Stamp(StampShape::new(stamp(), 1.0, 20.0, 1.0, 0.0, 1.0)),
            grain: None,
            color: None,
            opacity: 0.5,
            force_gpu: false,
            dual: None,
        };
        let mut pixels = ColorMap::new();
        let white = crate::pixel::from_rgba8([255, 255, 255, 255]);
        pixels.write_rect(0, 0, 128, 128, &vec![white; 128 * 128]);
        let mut originals = HashMap::new();
        let mut changed = HashSet::new();
        let sel = crate::selection::Selection::default();
        let mut put = |paint: [f64; 4], pixels: &mut ColorMap| {
            lay_batch(pixels, std::slice::from_ref(&d), &MaskMap::new(), paint, None, false, &sel, &mut originals, &mut changed, false, None);
        };
        put([1.0, 0.0, 0.0, 1.0], &mut pixels);
        let a = pixels.get(64, 64);
        put([0.0, 1.0, 0.0, 1.0], &mut pixels);
        let b = pixels.get(64, 64);
        assert_eq!((a[3], b[3]), (ONE as u16, ONE as u16), "непрозрачный холст должен остаться непрозрачным: {a:?} -> {b:?}");
        assert!(b[1] > a[1] + 1000 && b[0] < a[0] - 1000, "цвет должен продолжать смешиваться: {a:?} -> {b:?}");
    }

    /// «Нажим меняет размер» выключен: связь «нажим → размер» не должна менять диаметр.
    #[test]
    fn pressure_size_dynamic_ignored_when_disabled() {
        let width = |pressure: f32| -> usize {
            let params = BrushParams {
                size: 80.0,
                density: 1.0,
                size_by_pressure: false,
                spacing: 2.0,
                mix: Some(crate::mix::MixParams { blend_by_pressure: false, blur_by_pressure: false, ..crate::mix::MixParams::new(0.0, 0.0, 0.5) }),
                ..BrushParams::default()
            };
            let mut st = Stroke::new(params);
            st.dynamics.push(crate::dynamics::Dynamic::new(crate::dynamics::DynInput::Pressure, crate::dynamics::DynOutput::Size));
            st.grain = Some(Grain {
                blot: None,
                texture: None,
                paper: false,
                by_min_density: false,
                noise: None,
                blot_flip: false,
                blot_flip_alpha: true,
                blot_sharpen: false,
                tex_flip: false,
                bristle: None,
                tip: Some(Tip::new(stamp())),
                proc: None,
            });
            st.dab(InputPoint { x: 100.0, y: 100.0, pressure });
            let mut pixels = ColorMap::new();
            let white = crate::pixel::from_rgba8([255, 255, 255, 255]);
            pixels.write_rect(0, 0, 200, 200, &vec![white; 200 * 200]);
            let mut originals = HashMap::new();
            let sel = crate::selection::Selection::default();
            let _ = st.paint_mixed(&mut pixels, [0, 0, 0], false, &sel, &mut originals, true, None);
            (0..200).filter(|&x| pixels.get(x, 100)[0] < ONE as u16).count()
        };
        let (full, low) = (width(1.0), width(0.2));
        println!("ширина при нажиме 1,0: {full}; при 0,2: {low}");
        assert!((full as i32 - low as i32).abs() <= 3, "размер не должен зависеть от нажима: {full} / {low}");
    }

    /// Универсальные пороги «渗化»/«杂色»: обычный вид режет покрытие, без «翻转透明色的浓淡» —
    /// мягкая вуаль; «锐化» поднимает контраст; поле шума детерминировано; рампа отпечатка-картинки.
    #[test]
    fn universal_thresholds_and_noise_field() {
        let k = [0.02f32, 2.0, 0.273];
        assert_eq!(DabGrain::threshold(1.0, 0.0, k, true), 1.0);
        assert_eq!(DabGrain::threshold(1.0, 120.0, k, true), 0.0); // 2 − 2.4 − 0.273 < 0
        let veil = DabGrain::threshold(1.0, 100.0, k, false);
        assert!((veil - (1.0 - 100.0 * 0.02 / 2.0)).abs() < 1e-6);
        let sharp = |c: f32| ((c - 0.5) * 2.0 + 0.5).clamp(0.0, 1.0);
        assert!((sharp(0.3) - 0.1).abs() < 1e-6 && (sharp(0.7) - 0.9).abs() < 1e-6);
        assert_eq!(form_ramp(0.0, 20.0), 1.0);
        assert!((form_ramp(400.0, 20.0) - 0.45).abs() < 1e-6);
        let n1 = crate::paper::noise_texture();
        let n2 = crate::paper::noise_texture();
        assert!(std::sync::Arc::ptr_eq(&n1, &n2));
        assert_eq!((n1.width, n1.height, n1.gray.len()), (256, 256, 256 * 256));
        assert!(n1.gray.iter().any(|&v| v < 8) && n1.gray.iter().any(|&v| v > 248));
    }

    /// Быстрый AVX2-проход «渗化» (круг и картинка) побитово равен обычному скалярному пути:
    /// покрытие плитки и флаги (изменилось / полна) совпадают для всех комбинаций
    /// flip / flip_alpha / sharpen, краёв, хвостов строк и предзаполненных значений.
    #[test]
    fn blot_fast_matches_scalar_bit_exact() {
        use std::sync::atomic::Ordering as O;
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let n = 64usize;
        let gray: Vec<u8> = (0..n * n)
            .map(|i| {
                let x = (i % n) as u32;
                let y = (i / n) as u32;
                ((x * 13 + y * 29 + ((x * y) % 17)) % 256) as u8
            })
            .collect();
        let tex = Arc::new(PaperTexture { width: n, height: n, gray, rgb: None });
        // картинка-отпечаток 48×64 с мягким краем (не квадрат — проверяет и hw/hh, и ratio)
        let (sw, sh) = (48usize, 64usize);
        let mut alpha = vec![0u8; sw * sh];
        for y in 0..sh {
            for x in 0..sw {
                let dx = x as f32 - sw as f32 / 2.0;
                let dy = y as f32 - sh as f32 / 2.0;
                let r = (dx * dx + dy * dy).sqrt() / (sh as f32 / 2.0);
                let a = ((1.0 - r) * 2.6).clamp(0.0, 1.0);
                alpha[y * sw + x] = (a * 255.0 + 0.5) as u8;
            }
        }
        let st_arc = Arc::new(Stamp::new(sw, sh, alpha, None));
        let mut cases = 0usize;
        for &(flip, flip_alpha, sharpen) in &[
            (false, true, false),
            (true, true, false),
            (false, false, false),
            (false, true, true),
            (true, false, true),
        ] {
            for &stamp_case in &[false, true] {
                let mut params = BrushParams::default();
                params.size = 173.0;
                params.hardness = 0.41;
                params.density = 1.0;
                params.spacing = 0.07;
                params.size_by_pressure = true;
                params.density_by_pressure = true;
                let mut st = Stroke::new(params);
                let g = Grain {
                    blot: Some((Arc::clone(&tex), 0.75, 160)),
                    noise: None,
                    texture: None,
                    paper: false,
                    by_min_density: false,
                    blot_flip: flip,
                    blot_flip_alpha: flip_alpha,
                    blot_sharpen: sharpen,
                    tex_flip: false,
                    bristle: None,
                    tip: stamp_case.then(|| Tip {
                        stamp: Arc::clone(&st_arc),
                        angle: 0.37,
                        angle_jitter: 0.0,
                        ratio: 0.63,
                        follow: false,
                        more: Vec::new(),
                        random: false,
                    }),
                    proc: None,
                };
                st.set_grain(Some(g));
                for &(px, py, pressure) in &[
                    (500.37f32, 500.83f32, 1.0f32),
                    (640.0, 512.0, 0.55),
                    (577.13, 559.61, 0.12),
                ] {
                    st.queued.clear();
                    st.dab(InputPoint { x: px, y: py, pressure });
                    let Some(pl) = st.queued.last().cloned() else { continue };
                    for ty in pl.y0.div_euclid(TILE)..=pl.y1.div_euclid(TILE) {
                        for tx in pl.x0.div_euclid(TILE)..=pl.x1.div_euclid(TILE) {
                            let key = (tx, ty);
                            let mut init = Tile::<u16>::filled(0);
                            let mut s = 0x1234_5678u32;
                            for v in init.0.iter_mut() {
                                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                                *v = ((s >> 8) & 0x7fff) as u16; // ниже и около потолка
                            }
                            let mut a = Some(init.clone());
                            let mut b = Some(init);
                            FORCE_SCALAR_BLOT.store(false, O::Relaxed);
                            let fa = pl.paint_tile_full(key, &mut a, None);
                            FORCE_SCALAR_BLOT.store(true, O::Relaxed);
                            let fb = pl.paint_tile_full(key, &mut b, None);
                            FORCE_SCALAR_BLOT.store(false, O::Relaxed);
                            assert_eq!(
                                fa, fb,
                                "флаги разошлись: flip={flip} flip_alpha={flip_alpha} sharpen={sharpen} stamp={stamp_case} p=({px},{py},{pressure}) key={key:?}"
                            );
                            assert_eq!(
                                a, b,
                                "пиксели разошлись: flip={flip} flip_alpha={flip_alpha} sharpen={sharpen} stamp={stamp_case} p=({px},{py},{pressure}) key={key:?}"
                            );
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert!(cases > 100, "слишком мало проверенных плиток: {cases}");
        FORCE_SCALAR_BLOT.store(false, O::Relaxed);
    }
}
