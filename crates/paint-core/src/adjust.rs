//! Слои коррекции (Clip Studio Paint, Photoshop): параметры вместо пикселей; меняют цвет всего,
//! что ниже в своей папке (с обтравкой — только слой под собой). Цвет — прямой (не
//! предумноженный), альфа не меняется; маска, непрозрачность и режим — как у обычного слоя.

use crate::adjust_fx::{cmyk_pixel, halftone_pixel};
pub use crate::adjust_fx::{line_art_field, line_art_taps, CmykScreen, Halftone, HalftoneShape, LineArt, LineArtBlend};
pub use crate::curves::{CurvePoint, Curves};
use crate::filters::{BrightnessContrast, HueSaturation, Levels};
use crate::pixel::Px;

/// Одна зона «Цветового баланса» Photoshop: сдвиги по трём осям, −100…100.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColorBalanceZone {
    /// Голубой (−) ↔ красный (+).
    pub cyan_red: i32,
    /// Пурпурный (−) ↔ зелёный (+).
    pub magenta_green: i32,
    /// Жёлтый (−) ↔ синий (+).
    pub yellow_blue: i32,
}

/// «Цветовой баланс» Photoshop (`blnc`): тени, средние тона, света; сохранять светлоту.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorBalance {
    pub shadows: ColorBalanceZone,
    pub midtones: ColorBalanceZone,
    pub highlights: ColorBalanceZone,
    pub preserve_luminosity: bool,
    /// Поле Photoshop `tolerance`; в расчёте C3 не участвует, хранится для совместимости.
    pub tolerance: u8,
}

impl Default for ColorBalance {
    fn default() -> Self {
        Self {
            shadows: ColorBalanceZone::default(),
            midtones: ColorBalanceZone::default(),
            highlights: ColorBalanceZone::default(),
            preserve_luminosity: true,
            tolerance: 0,
        }
    }
}

impl ColorBalance {
    /// Точка прямого цвета 0…1, как `webApplyPsColorBalance` в C3.
    pub fn apply_rgb(&self, mut c: [f32; 3]) -> [f32; 3] {
        let luma = c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114;
        let s = (1.0 - luma * 2.0).min(1.0).max(0.0);
        let h = (luma * 2.0 - 1.0).min(1.0).max(0.0);
        let m = (1.0 - s - h).max(0.0);
        let z = |v: ColorBalanceZone| [v.cyan_red as f32, v.magenta_green as f32, v.yellow_blue as f32];
        let (zs, zm, zh) = (z(self.shadows), z(self.midtones), z(self.highlights));
        for ch in 0..3 {
            let off = (zs[ch] * s + zm[ch] * m + zh[ch] * h) / 100.0 * 0.5;
            c[ch] = (c[ch] + off).clamp(0.0, 1.0);
        }
        if self.preserve_luminosity {
            let nb = (c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114).max(1e-6);
            let k = luma / nb;
            for v in c.iter_mut() {
                *v = (*v * k).clamp(0.0, 1.0);
            }
        }
        c
    }

    pub fn apply(&self, p: Px) -> Px {
        if p[3] == 0 {
            return p;
        }
        let a = p[3] as f32;
        let c = self.apply_rgb([p[0] as f32 / a, p[1] as f32 / a, p[2] as f32 / a]);
        let q = |v: f32| (v.clamp(0.0, 1.0) * a + 0.5) as u16;
        [q(c[0]), q(c[1]), q(c[2]), a as u16]
    }
}

/// C3 «Хроматическая аберрация»: каналы расходятся от краёв и углов, край подчёркивается,
/// при `dynamic_blur > 0` — размытие в слабых тонах. Ширина в пикселях холста.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChromaticAberration {
    /// Сила 0–100.
    pub strength: f32,
    /// Подчёркивание края 0–100.
    pub edge_sharpen: f32,
    /// Угол расхождения −180…180°.
    pub angle: f32,
    /// Добавка к углам 0–500 (в интерфейсе C3 0–100).
    pub corner_boost: f32,
    /// Динамическое размытие 0–100.
    pub dynamic_blur: f32,
}

impl Default for ChromaticAberration {
    fn default() -> Self {
        Self { strength: 30.0, edge_sharpen: 0.0, angle: 0.0, corner_boost: 0.0, dynamic_blur: 0.0 }
    }
}

impl ChromaticAberration {
    /// Базовый сдвиг каналов в пикселях.
    pub fn base_offset(&self) -> f32 {
        (self.strength / 100.0 * 48.0).max(0.25)
    }

    /// Радиус размытия в пикселях.
    pub fn blur_radius(&self) -> f32 {
        self.base_offset() * self.dynamic_blur.max(0.0) / 100.0 * 2.2
    }

    /// Наибольший сдвиг выборки от точки: запас соседних плиток.
    /// Формула повторяет шейдер/CPU: `corner_boost` уже нормализован в 0..1 и даёт
    /// максимум ×5.25 (не ×15.75), а сдвиг/размытие ограничены фактическими клампами.
    pub fn reach(&self) -> i32 {
        let strength = self.strength.clamp(0.0, 100.0);
        if strength <= 1e-6 {
            return 0;
        }
        let base_offset = (strength / 100.0 * 48.0).max(0.25);
        let edge = self.edge_sharpen.clamp(0.0, 100.0) / 100.0;
        let corner = self.corner_boost.clamp(0.0, 500.0) / 500.0;
        let scale = 1.0 + edge * 1.5 + corner * 5.25;
        let blur = base_offset * self.dynamic_blur.clamp(0.0, 100.0) / 100.0 * 2.2;
        (base_offset * scale + blur * 2.0 + 2.0).ceil() as i32
    }
}

/// C3 «Детали»: цветосохраняющая коррекция только яркости (микроконтраст, ясность,
/// удаление дымки, структура и вес центра). Радиусы размытия зависят от размера холста.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Details {
    pub sharpness: f32,
    pub clarity: f32,
    pub dehaze: f32,
    pub structure: f32,
    pub center: f32,
    pub emboss: f32,
}

impl Default for Details {
    fn default() -> Self {
        Self { sharpness: 0.0, clarity: 15.0, dehaze: 0.0, structure: 10.0, center: 0.0, emboss: 0.0 }
    }
}

impl Details {
    pub fn is_identity(&self) -> bool {
        [self.sharpness, self.clarity, self.dehaze, self.structure, self.center, self.emboss].iter().all(|v| v.abs() <= 1e-6)
    }

    pub fn needs_micro(&self) -> bool {
        self.sharpness.abs() > 1e-6
    }

    pub fn needs_emboss(&self) -> bool {
        self.emboss.abs() > 1e-6
    }

    pub fn needs_clarity(&self) -> bool {
        self.clarity.abs() > 1e-6 || self.dehaze.abs() > 1e-6 || self.center.abs() > 1e-6
    }

    pub fn needs_structure(&self) -> bool {
        self.structure.abs() > 1e-6 || self.dehaze.abs() > 1e-6
    }

    /// Максимальный вылет выборки за край плитки (запас соседних плиток).
    pub fn reach(&self, canvas: (i32, i32)) -> i32 {
        details_field_margin(canvas)
    }
}

/// Радиусы размытия «Детали» от короткой стороны холста: (ясность, структура).
pub fn details_radii(canvas: (i32, i32)) -> (i32, i32) {
    let side = canvas.0.max(1).min(canvas.1.max(1)) as f32;
    let clarity = ((side / 512.0 + 0.5).floor() as i32).max(1);
    let structure = ((side / 160.0 + 0.5).floor() as i32).max(clarity + 2);
    (clarity, structure)
}

/// Внешнее кольцо 17-точечного размытия для радиуса.
pub fn details_far_radius(radius: i32) -> i32 {
    ((radius.max(1) as f32 * 1.5 + 0.5).floor() as i32).max(1)
}

/// Запас вокруг плитки: максимум внешних колец ясности, структуры и микроразмытия.
pub fn details_field_margin(canvas: (i32, i32)) -> i32 {
    let (clarity, structure) = details_radii(canvas);
    details_far_radius(clarity).max(details_far_radius(structure)).max(details_far_radius(1))
}

/// Узел карты градиента: место 0..=1 (от тёмного к светлому) и цвет.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stop {
    pub at: f32,
    pub color: [u8; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub enum Adjust {
    /// Карта градиента: яркость → цвет по узлам.
    GradientMap(Vec<Stop>),
    Levels(Levels),
    HueSaturation(HueSaturation),
    BrightnessContrast(BrightnessContrast),
    /// Инверсия.
    Invert,
    /// Постеризация: уровней на канал (2–64).
    Posterize(u8),
    /// Порог (двоичный): яркость выше — белое, ниже — чёрное (1–255).
    Threshold(u8),
    /// «Кривые»: общая кривая и отдельные R/G/B (как в PhotoCraft; только SSSP).
    Curves(Curves),
    /// CMYK-печать C3: четыре растровые сетки.
    CmykScreenPrint(CmykScreen),
    /// C3 «线条强化»: чернила вдоль краёв рисунка снизу.
    LineArt(LineArt),
    /// C3 «网点»: растровая сетка по тону.
    Halftone(Halftone),
    /// C3 «Хроматическая аберрация»: каналы расходятся от центра/углов (только SSSP).
    ChromaticAberration(ChromaticAberration),
    /// C3 «Детали»: чёткость/структура только по яркости (только SSSP).
    Details(Details),
    /// Photoshop «Цветовой баланс» (`blnc`), совместим с PSD/TIFF.
    ColorBalance(ColorBalance),
    /// Коррекция C3, которой у нас ещё нет: вид хранится для показа и записи, считается
    /// без изменений (пропускает цвет). Полные числа — в `Layer::sssp_meta`.
    Unsupported(String),
}

impl Adjust {
    /// Карта градиента по умолчанию — от чёрного к белому.
    pub fn gradient_default() -> Adjust {
        Adjust::GradientMap(vec![Stop { at: 0.0, color: [0, 0, 0] }, Stop { at: 1.0, color: [255, 255, 255] }])
    }

    /// Цвет точки градиента на месте `t` 0..=1.
    pub fn gradient_at(stops: &[Stop], t: f32) -> [f32; 3] {
        let f = |c: [u8; 3]| c.map(|v| v as f32 / 255.0);
        match stops {
            [] => [t; 3],
            [s] => f(s.color),
            _ => {
                let k = stops.iter().position(|s| s.at >= t).unwrap_or(stops.len());
                if k == 0 {
                    return f(stops[0].color);
                }
                if k == stops.len() {
                    return f(stops[k - 1].color);
                }
                let (a, b) = (stops[k - 1], stops[k]);
                let u = if b.at > a.at { (t - a.at) / (b.at - a.at) } else { 1.0 };
                let (ca, cb) = (f(a.color), f(b.color));
                [ca[0] + (cb[0] - ca[0]) * u, ca[1] + (cb[1] - ca[1]) * u, ca[2] + (cb[2] - ca[2]) * u]
            }
        }
    }

    /// Точка (предумноженная, единица `ONE`) после коррекции. Для сеток нужен номер
    /// пикселя холста; у старых коррекций он не важен.
    pub fn apply(&self, p: Px) -> Px {
        self.apply_at(p, 0, 0)
    }

    /// То же с координатой пикселя холста: CMYK и «网点» строят сетку от неё.
    pub fn apply_at(&self, p: Px, x: i32, y: i32) -> Px {
        if p[3] == 0 {
            return p;
        }
        let straight = |p: Px| {
            let a = p[3] as f32;
            ([p[0] as f32 / a, p[1] as f32 / a, p[2] as f32 / a], a)
        };
        let pack = |c: [f32; 3], a: f32| -> Px {
            let q = |v: f32| (v.clamp(0.0, 1.0) * a + 0.5) as u16;
            [q(c[0]), q(c[1]), q(c[2]), a as u16]
        };
        match self {
            Adjust::Levels(l) => l.apply(p),
            Adjust::HueSaturation(h) => h.apply(p),
            Adjust::BrightnessContrast(b) => b.apply(p),
            Adjust::GradientMap(stops) => {
                let (c, a) = straight(p);
                let luma = c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114;
                pack(Self::gradient_at(stops, luma.clamp(0.0, 1.0)), a)
            }
            Adjust::Invert => {
                let (c, a) = straight(p);
                pack(c.map(|v| 1.0 - v), a)
            }
            Adjust::Posterize(n) => {
                let n = (*n).clamp(2, 64) as f32 - 1.0;
                let (c, a) = straight(p);
                pack(c.map(|v| (v * n).round() / n), a)
            }
            Adjust::Threshold(t) => {
                let (c, a) = straight(p);
                let luma = c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114;
                let v = if luma * 255.0 >= *t as f32 { 1.0 } else { 0.0 };
                pack([v; 3], a)
            }
            Adjust::Curves(c) => crate::curves::curve_luts(c).apply_px(p),
            Adjust::CmykScreenPrint(c) => {
                let (color, a) = straight(p);
                pack(cmyk_pixel(color, x, y, c), a)
            }
            Adjust::Halftone(h) => {
                let (color, a) = straight(p);
                pack(halftone_pixel(color, x, y, h), a)
            }
            Adjust::ColorBalance(cb) => cb.apply(p),
            // «Хроматическая аберрация» читает соседей: её считает документ в `document.rs`.
            Adjust::ChromaticAberration(_) => p,
            // «Детали» читают соседей: их считает документ в `document.rs`, не точка.
            Adjust::Details(_) => p,
            // «线条强化» читает соседей: его считает документ в `document.rs`, не точка.
            Adjust::LineArt(_) => p,
            Adjust::Unsupported(_) => p,
        }
    }

    /// Эти виды C3 нельзя выразить в PSD/SAI: полные числа сохраняет только SSSP.
    /// «Цветовой баланс» — обычный блок Photoshop `blnc`, поэтому не в списке.
    pub fn sssp_only(&self) -> bool {
        matches!(self, Adjust::CmykScreenPrint(_) | Adjust::LineArt(_) | Adjust::Halftone(_) | Adjust::ChromaticAberration(_) | Adjust::Details(_) | Adjust::Curves(_))
    }

    /// Текст для блока файла: вид и числа через пробел.
    pub fn to_text(&self) -> String {
        match self {
            Adjust::GradientMap(stops) => {
                let mut s = String::from("gradient");
                for st in stops {
                    s += &format!(" {} {} {} {}", st.at, st.color[0], st.color[1], st.color[2]);
                }
                s
            }
            Adjust::Levels(l) => format!("levels {} {} {} {} {}", l.in_black, l.in_white, l.gamma, l.out_black, l.out_white),
            Adjust::HueSaturation(h) => format!("hue {} {} {} {}", h.hue, h.saturation, h.luminance, h.colorize as u8),
            Adjust::BrightnessContrast(b) => format!("bright {} {} {}", b.brightness, b.contrast, b.depth),
            Adjust::Invert => "invert".into(),
            Adjust::Posterize(n) => format!("posterize {n}"),
            Adjust::Threshold(t) => format!("threshold {t}"),
            Adjust::Curves(c) => {
                let mut s = String::from("curves");
                for pts in std::iter::once(&c.master).chain(c.per_channel.iter()) {
                    s += &format!(" {}", pts.len());
                    for p in pts {
                        s += &format!(" {} {}", p.input, p.output);
                    }
                }
                s
            }
            Adjust::CmykScreenPrint(c) => {
                format!("cmyk {} {} {} {} {} {}", c.dot_size, c.angle, c.cyan, c.magenta, c.yellow, c.black)
            }
            Adjust::LineArt(l) => format!(
                "lineart {} {} {} {} {} {} {} {} {} {}",
                l.intensity,
                l.sharpness,
                l.thickness,
                l.shadows,
                l.midtones,
                l.highlights,
                l.color[0],
                l.color[1],
                l.color[2],
                l.blend.index()
            ),
            Adjust::Halftone(h) => format!(
                "halftone {} {} {} {} {} {} {} {} {} {} {}",
                h.size,
                h.angle,
                h.density,
                h.contrast,
                h.brightness,
                h.jitter,
                h.shape.index(),
                h.color as u8,
                h.preserve_white as u8,
                h.white,
                h.black
            ),
            Adjust::ChromaticAberration(c) => format!(
                "chromatic {} {} {} {} {}",
                c.strength, c.edge_sharpen, c.angle, c.corner_boost, c.dynamic_blur
            ),
            Adjust::Details(d) => format!(
                "details {} {} {} {} {} {}",
                d.sharpness, d.clarity, d.dehaze, d.structure, d.center, d.emboss
            ),
            Adjust::ColorBalance(b) => {
                let z = |v: &ColorBalanceZone| format!("{} {} {}", v.cyan_red, v.magenta_green, v.yellow_blue);
                format!("balance {} {} {} {} {}", z(&b.shadows), z(&b.midtones), z(&b.highlights), b.preserve_luminosity as u8, b.tolerance)
            }
            Adjust::Unsupported(kind) => format!("c3 {kind}"),
        }
    }

    pub fn from_text(s: &str) -> Option<Adjust> {
        let mut it = s.split_ascii_whitespace();
        let kind = it.next()?;
        let nums: Vec<f64> = it.map(|v| v.parse::<f64>().ok().filter(|x| x.is_finite())).collect::<Option<_>>()?;
        let u8_at = |i: usize| nums.get(i).map(|v| v.clamp(0.0, 255.0) as u8);
        let i32_at = |i: usize, lim: i32| nums.get(i).map(|v| (*v as i32).clamp(-lim, lim));
        let f_at = |i: usize, fallback: f32| nums.get(i).map_or(fallback, |v| *v as f32);
        let b_at = |i: usize, fallback: bool| nums.get(i).map_or(fallback, |v| *v != 0.0);
        Some(match kind {
            "gradient" => {
                let mut stops: Vec<Stop> = nums
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| Stop { at: (c[0] as f32).clamp(0.0, 1.0), color: [c[1], c[2], c[3]].map(|v| v.clamp(0.0, 255.0) as u8) })
                    .collect();
                stops.sort_by(|a, b| a.at.total_cmp(&b.at));
                Adjust::GradientMap(stops)
            }
            "levels" => Adjust::Levels(Levels { in_black: u8_at(0)?, in_white: u8_at(1)?, gamma: nums.get(2)?.clamp(0.1, 10.0), out_black: u8_at(3)?, out_white: u8_at(4)? }),
            "hue" => Adjust::HueSaturation(HueSaturation { hue: i32_at(0, 180)?, saturation: i32_at(1, 100)?, luminance: i32_at(2, 100)?, colorize: nums.get(3).is_some_and(|v| *v != 0.0) }),
            "bright" => Adjust::BrightnessContrast(BrightnessContrast { brightness: i32_at(0, 100)?, contrast: i32_at(1, 100)?, depth: i32_at(2, 100)? }),
            "invert" => Adjust::Invert,
            "posterize" => Adjust::Posterize(u8_at(0)?.clamp(2, 64)),
            "threshold" => Adjust::Threshold(u8_at(0)?.max(1)),
            "curves" => {
                let mut at = 0usize;
                let mut read_curve = || -> Option<Vec<CurvePoint>> {
                    let n = (*nums.get(at)? as usize).min(32);
                    at += 1;
                    let mut pts = Vec::with_capacity(n);
                    for _ in 0..n {
                        let x = *nums.get(at)? as f32;
                        let y = *nums.get(at + 1)? as f32;
                        at += 2;
                        pts.push(CurvePoint::new(x, y));
                    }
                    Some(crate::curves::sanitize(&pts))
                };
                let master = read_curve()?;
                let r = read_curve()?;
                let g = read_curve()?;
                let b = read_curve()?;
                Adjust::Curves(Curves { master, per_channel: [r, g, b] })
            }
            "cmyk" => Adjust::CmykScreenPrint(CmykScreen {
                dot_size: f_at(0, 82.0).clamp(2.0, 96.0),
                angle: f_at(1, 15.0),
                cyan: f_at(2, 0.0).clamp(-100.0, 100.0),
                magenta: f_at(3, 0.0).clamp(-100.0, 100.0),
                yellow: f_at(4, 0.0).clamp(-100.0, 100.0),
                black: f_at(5, 0.0).clamp(-100.0, 100.0),
            }),
            "lineart" => Adjust::LineArt(LineArt {
                intensity: f_at(0, 100.0).clamp(0.0, 300.0),
                sharpness: f_at(1, 100.0).clamp(0.0, 100.0),
                thickness: f_at(2, 13.0).clamp(0.1, 30.0),
                shadows: f_at(3, 24.0).clamp(0.0, 100.0),
                midtones: f_at(4, 32.0).clamp(0.0, 100.0),
                highlights: f_at(5, 90.0).clamp(0.0, 100.0),
                color: [u8_at(6).unwrap_or(0), u8_at(7).unwrap_or(0), u8_at(8).unwrap_or(0)],
                blend: LineArtBlend::from_index(i32_at(9, 3).unwrap_or(1) as i64),
            }),
            "halftone" => {
                let size = f_at(0, 5.625).clamp(1.0, 512.0);
                Adjust::Halftone(Halftone {
                    size,
                    angle: f_at(1, 45.0),
                    density: f_at(2, 50.0).clamp(0.0, 100.0),
                    contrast: f_at(3, 0.0).clamp(-100.0, 100.0),
                    brightness: f_at(4, 0.0).clamp(-100.0, 100.0),
                    jitter: f_at(5, 0.0).clamp(0.0, 100.0),
                    shape: HalftoneShape::from_index(i32_at(6, 5).unwrap_or(0) as i64),
                    color: b_at(7, false),
                    preserve_white: b_at(8, true),
                    white: f_at(9, 0.0).clamp(0.0, 100.0),
                    black: f_at(10, 0.0).clamp(0.0, 100.0),
                })
            }
            "c3" => Adjust::Unsupported(s.split_once(' ')?.1.to_string()),
            "chromatic" => Adjust::ChromaticAberration(ChromaticAberration {
                strength: f_at(0, 0.0).clamp(0.0, 100.0),
                edge_sharpen: f_at(1, 0.0).clamp(0.0, 100.0),
                angle: f_at(2, 0.0).clamp(-180.0, 180.0),
                corner_boost: f_at(3, 0.0).clamp(0.0, 500.0),
                dynamic_blur: f_at(4, 0.0).clamp(0.0, 100.0),
            }),
            "details" => Adjust::Details(Details {
                sharpness: f_at(0, 0.0).clamp(-100.0, 100.0),
                clarity: f_at(1, 15.0).clamp(-100.0, 100.0),
                dehaze: f_at(2, 0.0).clamp(-100.0, 100.0),
                structure: f_at(3, 10.0).clamp(-100.0, 100.0),
                center: f_at(4, 0.0).clamp(-100.0, 100.0),
                emboss: f_at(5, 0.0).clamp(-100.0, 100.0),
            }),
            "balance" => {
                let zone = |i: usize| -> Option<ColorBalanceZone> {
                    Some(ColorBalanceZone {
                        cyan_red: i32_at(i, 100)?,
                        magenta_green: i32_at(i + 1, 100)?,
                        yellow_blue: i32_at(i + 2, 100)?,
                    })
                };
                Adjust::ColorBalance(ColorBalance {
                    shadows: zone(0)?,
                    midtones: zone(3)?,
                    highlights: zone(6)?,
                    preserve_luminosity: b_at(9, true),
                    tolerance: u8_at(10).unwrap_or(0),
                })
            }
            _ => return None,
        })
    }
}

/// Коррекция плитки (предумноженные точки в долях единицы).
pub fn apply_buf(a: &Adjust, buf: &mut [[f32; 4]]) {
    for px in buf.iter_mut() {
        if px[3] > 0.0 {
            *px = crate::pixel::to_f32(a.apply(crate::pixel::from_f32(*px)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::ONE;

    #[test]
    fn chromatic_reach_matches_shader_max_sample() {
        let mut worst = 0i32;
        for strength in [0.0, 0.25, 1.0, 30.0, 60.0, 100.0] {
            for edge in [0.0, 40.0, 100.0] {
                for corner in [0.0, 60.0, 200.0, 500.0] {
                    for blur in [0.0, 30.0, 100.0] {
                        let ca = ChromaticAberration {
                            strength,
                            edge_sharpen: edge,
                            angle: 27.0,
                            corner_boost: corner,
                            dynamic_blur: blur,
                        };
                        let r = ca.reach();
                        if strength <= 1e-6 {
                            assert_eq!(r, 0);
                            continue;
                        }
                        let base = ca.base_offset();
                        let scale = 1.0 + (edge / 100.0) * 1.5 + (corner / 500.0) * 5.25;
                        let blur_r = base * (blur / 100.0) * 2.2;
                        let need = (base * scale).round() as i32 + 2 * (blur_r.round() as i32);
                        assert!(r >= need, "reach {r} < {need} for {ca:?}");
                        worst = worst.max(r);
                    }
                }
            }
        }
        // Прежняя формула давала 274 для максимума; фактический максимум шейдера ~147.
        assert!(worst <= 586, "unexpected max reach {worst}");
    }

    #[test]
    fn gradient_map_and_text_round_trip() {
        let g = Adjust::GradientMap(vec![Stop { at: 0.0, color: [0, 0, 255] }, Stop { at: 1.0, color: [255, 255, 0] }]);
        // белое → жёлтое, чёрное → синее, половина прозрачности сохраняется
        let half = ONE / 2;
        let w = g.apply([half as u16; 4]);
        assert_eq!((w[0], w[1], w[2], w[3]), (half as u16, half as u16, 0, half as u16));
        let k = g.apply([0, 0, 0, ONE as u16]);
        assert_eq!((k[0], k[2]), (0, ONE as u16));
        for a in [g, Adjust::Levels(Levels { in_black: 10, in_white: 200, gamma: 1.5, out_black: 5, out_white: 250 }), Adjust::Invert, Adjust::Posterize(4), Adjust::Threshold(128), Adjust::HueSaturation(HueSaturation { hue: 30, saturation: -20, luminance: 5, colorize: true }), Adjust::BrightnessContrast(BrightnessContrast { brightness: 10, contrast: -5, depth: 0 }), Adjust::Details(Details { sharpness: 12.0, clarity: -8.0, dehaze: 3.0, structure: 21.0, center: -4.0, emboss: -42.0 })] {
            assert_eq!(Adjust::from_text(&a.to_text()), Some(a));
        }
        assert_eq!(
            Adjust::from_text("details 10 20 30 40 50"),
            Some(Adjust::Details(Details { sharpness: 10.0, clarity: 20.0, dehaze: 30.0, structure: 40.0, center: 50.0, emboss: 0.0 }))
        );
        assert_eq!(Adjust::from_text("levels 1 2"), None);
        assert_eq!(Adjust::from_text("что-то"), None);
    }

    #[test]
    fn curves_round_trip_and_apply() {
        let mut c = Curves::default();
        c.master = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.7), CurvePoint::new(1.0, 1.0)];
        c.per_channel[0] = vec![CurvePoint::new(0.0, 0.2), CurvePoint::new(1.0, 0.9)];
        c.per_channel[2] = vec![CurvePoint::new(0.0, 1.0), CurvePoint::new(1.0, 0.0)];
        let a = Adjust::Curves(c);
        assert_eq!(Adjust::from_text(&a.to_text()), Some(a.clone()));
        assert!(a.sssp_only());
        // Инверсия синего канала через общую кривую: 0.25 → 0.75.
        let q = ONE as u16 / 4;
        let out = a.apply([q, q, q, ONE as u16]);
        assert_eq!(out[3], ONE as u16);
        // Точка без изменений (тождественные кривые) — совпадает с исходной.
        let id = Adjust::Curves(Curves::default());
        let px = [1234, 5678, 30000, ONE as u16];
        assert_eq!(id.apply(px), px);
        // Чистый чёрный и белый сохраняют непрозрачность.
        assert_eq!(a.apply([0, 0, 0, ONE as u16])[3], ONE as u16);
    }
}
