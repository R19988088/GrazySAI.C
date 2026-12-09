//! Слои коррекции (Clip Studio Paint, Photoshop): параметры вместо пикселей; меняют цвет всего,
//! что ниже в своей папке (с обтравкой — только слой под собой). Цвет — прямой (не
//! предумноженный), альфа не меняется; маска, непрозрачность и режим — как у обычного слоя.

use crate::adjust_fx::{cmyk_pixel, halftone_pixel};
pub use crate::adjust_fx::{line_art_field, line_art_taps, CmykScreen, Halftone, HalftoneShape, LineArt, LineArtBlend};
use crate::filters::{BrightnessContrast, HueSaturation, Levels};
use crate::pixel::Px;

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
    /// CMYK-печать C3: четыре растровые сетки.
    CmykScreenPrint(CmykScreen),
    /// C3 «线条强化»: чернила вдоль краёв рисунка снизу.
    LineArt(LineArt),
    /// C3 «网点»: растровая сетка по тону.
    Halftone(Halftone),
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
            Adjust::CmykScreenPrint(c) => {
                let (color, a) = straight(p);
                pack(cmyk_pixel(color, x, y, c), a)
            }
            Adjust::Halftone(h) => {
                let (color, a) = straight(p);
                pack(halftone_pixel(color, x, y, h), a)
            }
            // «线条强化» читает соседей: его считает документ в `document.rs`, не точка.
            Adjust::LineArt(_) => p,
            Adjust::Unsupported(_) => p,
        }
    }

    /// Эти три вида C3 нельзя выразить в PSD/SAI: полные числа сохраняет только SSSP.
    pub fn sssp_only(&self) -> bool {
        matches!(self, Adjust::CmykScreenPrint(_) | Adjust::LineArt(_) | Adjust::Halftone(_))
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
                    .take(64)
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
    fn gradient_map_and_text_round_trip() {
        let g = Adjust::GradientMap(vec![Stop { at: 0.0, color: [0, 0, 255] }, Stop { at: 1.0, color: [255, 255, 0] }]);
        // белое → жёлтое, чёрное → синее, половина прозрачности сохраняется
        let half = ONE / 2;
        let w = g.apply([half as u16; 4]);
        assert_eq!((w[0], w[1], w[2], w[3]), (half as u16, half as u16, 0, half as u16));
        let k = g.apply([0, 0, 0, ONE as u16]);
        assert_eq!((k[0], k[2]), (0, ONE as u16));
        for a in [g, Adjust::Levels(Levels { in_black: 10, in_white: 200, gamma: 1.5, out_black: 5, out_white: 250 }), Adjust::Invert, Adjust::Posterize(4), Adjust::Threshold(128), Adjust::HueSaturation(HueSaturation { hue: 30, saturation: -20, luminance: 5, colorize: true }), Adjust::BrightnessContrast(BrightnessContrast { brightness: 10, contrast: -5, depth: 0 })] {
            assert_eq!(Adjust::from_text(&a.to_text()), Some(a));
        }
        assert_eq!(Adjust::from_text("levels 1 2"), None);
        assert_eq!(Adjust::from_text("что-то"), None);
    }
}
