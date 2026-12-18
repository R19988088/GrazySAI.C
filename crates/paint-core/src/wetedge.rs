//! «Влажный край» (湿边) — перенос ProCraft `stroke_pixel` из `crates/gpu/src/shaders/composite.wgsl`
//! (ProCraft 0.0.8-beta; тот же стиль, что первый слот `WetStyle::Photoshop` в PhotoCraft):
//!
//! * край не «расширяется» маской ширины — рисунок даёт сама плотность краски:
//!   `pooled_over(a) = 1 - |sin(4,5a)/(4,5a)|` — сплошное 1,0 оседает до ~0,783, а там, где
//!   краска тоньше (~0,7), плотность возвращается к 1,0 и получается кромка;
//! * пул плотности применяется в каждом кадре (ProCraft рисует с `preview: false`), поэтому
//!   в момент подъёма пера картинка не меняется; отдельная ветка `preview` в шейдере ProCraft
//!   у обычной кисти не включается;
//! * цвет кромки — как C3 `weFilterColor`: темнее и насыщеннее, тон берётся у слоя под
//!   мазком (на прозрачной базе — у самой краски); внутри мазка цвет не меняется.
//!
//! Соседей для предпросмотра берём на фиксированных `d = 3` пикселях — как в ProCraft
//! (`let d = 3;`), без параметра ширины.

use crate::pixel::ONE;
use crate::tile::{Key, MaskMap};

/// ProCraft `stroke_pixel`: соседи на фиксированных трёх пикселях.
pub const EDGE_DISTANCE: i32 = 3;

/// Фаза вызова. В ProCraft у обычной кисти `preview: false`, поэтому пул плотности
/// применяется в каждом кадре; фаза оставлена ради API и отчётов.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Preview,
    Commit,
}

/// Параметры влажного края в шкале панели (сила 0…2, как у SAI; 100 % = полный пул ProCraft).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WetEdge {
    /// Раздел «Влажный край» включён переключателем; при выключенном значения сохраняются.
    pub on: bool,
    /// Ширина панели (0…5) — ProCraft V1 её не использует: расстояние до соседей фиксировано.
    pub width: f32,
    /// Сила (0…2): в ProCraft это `wet` 0…1, здесь берётся `clamp01(сила)`.
    pub strength: f32,
    /// Смягчение (0…1) — ProCraft V1 его не использует.
    pub softness: f32,
    /// «Затемнение» (0…1): кромка уходит в тёмный тон (×2 к светлоте, как C3).
    pub darken: f32,
    /// «Насыщенность +» (0…1): кромка уходит в насыщенный тон (×2, как C3).
    pub saturation: f32,
    /// «Мягкое покрытие» — ProCraft V1 не зажимает альфу.
    pub solid: bool,
}

impl Default for WetEdge {
    fn default() -> Self {
        Self { on: true, width: 1.0, strength: 1.0, softness: 0.0, darken: 0.4, saturation: 0.35, solid: false }
    }
}

/// ProCraft `pooled_over` (см. `blend.wgsl`): `1 - |sin(x)/x|` поверх `c`, x = 4,5c.
/// Для тонкой краски — тот же ряд Тейлора, иначе деление на `c` раздувает ошибку `sin`.
pub fn pooled_over(c: f32) -> f32 {
    let cc = c.max(0.0);
    let x = 4.5 * cc;
    if x < 0.5 {
        let x2 = x * x;
        4.5 * x * (1.0 / 6.0 - x2 / 120.0 + x2 * x2 / 5040.0)
    } else {
        (1.0 - (x.sin() / x).abs()) / cc.max(1e-6)
    }
}

/// Сетка `pooled_over` по 1/32768 — ровно та шкала, в которой приходят покрытия (`u16`).
/// Без таблицы на каждый пиксель кромки приходился бы `sin`.
const POOLED_GRID: usize = 32768;

fn pooled_table() -> &'static [f32] {
    static T: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    T.get_or_init(|| (0..=POOLED_GRID).map(|i| pooled_over(i as f32 / POOLED_GRID as f32)).collect())
}

/// `pooled_over` для покрытия в шкале 1/32768.
#[inline]
pub fn pooled_at(a: u16) -> f32 {
    pooled_table()[a as usize]
}

/// Вся таблица `pooled_at` (0..=32768) — для шейдера влажного края на видеокарте.
pub fn pooled_values() -> &'static [f32] {
    pooled_table()
}

impl WetEdge {
    pub fn active(&self) -> bool {
        self.on && self.strength > 0.0001
    }

    /// `wet` ProCraft: панель 100 % — полный пул, выше не добавляет.
    pub fn wet01(&self) -> f32 {
        self.strength.clamp(0.0, 1.0)
    }

    /// ProCraft `let d = 3;` — но у ProCraft «толщина» кромки задаётся профилем кисти, а у жёсткой
    /// кисти её нет. Поэтому, как в SAI, расстояние до соседей задаёт ширину полосы:
    /// `d = 3 + 2 × (ширина × 0,7)` (0 → 3 px, 5 → 10 px).
    pub fn edge_distance(&self) -> i32 {
        (3.0 + 2.0 * (self.width.clamp(0.0, 5.0) * 0.7)).round() as i32
    }

    /// Край = насколько плотность выше среднего четырёх соседей на `d` (×2, обрез по 0…1).
    pub fn edge(&self, a: f32, around: f32) -> f32 {
        ((a.clamp(0.0, 1.0) - around) * 2.0).clamp(0.0, 1.0)
    }

    /// Внутри ProCraft-пул, на распознанной кромке — возврат плотности к исходной (чуть выше):
    /// получается полоса шириной `d`, а не один пиксель на контуре `a ≈ 0,7`.
    /// `a` — плотность краски, `edge` — распознанная кромка.
    pub fn alpha(&self, a: f32, edge: f32, _phase: Phase) -> f32 {
        let a = a.clamp(0.0, 1.0);
        let e = edge.clamp(0.0, 1.0);
        let wet = self.wet01();
        let base = a * ((1.0 - wet) + wet * pooled_over(a));
        // подъём кромки в 5 раз сильнее прежнего: даже разреженные пиксели полосы
        // выходят на полную плотность, а не на +60 %
        let rim = (a * (1.0 + 3.0 * wet)).min(1.0);
        (base + e * (rim - base)).clamp(0.0, 1.0)
    }

    /// То же, но покрытие приходит в родной шкале `u16` (1/32768): `pooled_over` берётся из
    /// таблицы, без `sin` на пиксель.
    #[inline]
    pub fn alpha_q(&self, a_q: u16, edge: f32) -> f32 {
        let a = a_q as f32 * (1.0 / 32768.0);
        let e = edge.clamp(0.0, 1.0);
        let wet = self.wet01();
        let base = a * ((1.0 - wet) + wet * pooled_at(a_q));
        let rim = (a * (1.0 + 3.0 * wet)).min(1.0);
        (base + e * (rim - base)).clamp(0.0, 1.0)
    }

    /// C3 `weFilterColor`: на кромке цвет уходит в тон слоя под мазком — темнее и насыщеннее.
    /// Прозрачная база (alpha = 0) — тон берётся от самой краски, иначе на пустом слое
    /// затемнение/насыщенность не работали бы вовсе.
    pub fn color(&self, paint: [f32; 3], base: [f32; 4], edge: f32) -> [f32; 3] {
        let e = edge.clamp(0.0, 1.0);
        let wet = self.wet01();
        if e <= 0.002 || wet <= 0.0001 || (self.darken <= 1e-4 && self.saturation <= 1e-4) {
            return paint;
        }
        let c = if base[3] > 0.002 {
            [
                (base[0] / base[3]).clamp(0.0, 1.0),
                (base[1] / base[3]).clamp(0.0, 1.0),
                (base[2] / base[3]).clamp(0.0, 1.0),
            ]
        } else {
            paint
        };
        let hsl = rgb_to_hsl(c);
        let sat = (hsl[1] + self.saturation * 2.0).clamp(0.0, 1.0);
        let light = (hsl[2] - self.darken * 2.0).clamp(0.0, 1.0);
        let tone = hsl_to_rgb([hsl[0], sat, light]);
        // сила краски ×2: уже 50 % панели даёт полный тон (прежняя была слишком слабой)
        let effect = (e * (wet * 2.0).min(1.0)).clamp(0.0, 1.0);
        [
            (paint[0] + (tone[0] - paint[0]) * effect).min(paint[0]),
            (paint[1] + (tone[1] - paint[1]) * effect).min(paint[1]),
            (paint[2] + (tone[2] - paint[2]) * effect).min(paint[2]),
        ]
    }
}

/// RGB → HSL (как в шейдере C3 `weFilterColor`): тон в 0…1, насыщенность, светлота.
fn rgb_to_hsl(rgb: [f32; 3]) -> [f32; 3] {
    let maxc = rgb[0].max(rgb[1]).max(rgb[2]);
    let minc = rgb[0].min(rgb[1]).min(rgb[2]);
    let l = (maxc + minc) * 0.5;
    let d = maxc - minc;
    if d.abs() < 1e-6 {
        return [0.0, 0.0, l.clamp(0.0, 1.0)];
    }
    let s = if l > 0.5 { d / (2.0 - maxc - minc) } else { d / (maxc + minc) };
    let h = if maxc == rgb[0] {
        let mut h = (rgb[1] - rgb[2]) / d;
        if rgb[1] < rgb[2] {
            h += 6.0;
        }
        h
    } else if maxc == rgb[1] {
        (rgb[2] - rgb[0]) / d + 2.0
    } else {
        (rgb[0] - rgb[1]) / d + 4.0
    };
    [(h / 6.0).clamp(0.0, 1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0)]
}

fn hue_channel(p: f32, q: f32, t0: f32) -> f32 {
    let t = t0 - t0.floor();
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 0.5 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

/// HSL → RGB.
fn hsl_to_rgb(hsl: [f32; 3]) -> [f32; 3] {
    let h = hsl[0] - hsl[0].floor();
    let s = hsl[1].clamp(0.0, 1.0);
    let l = hsl[2].clamp(0.0, 1.0);
    if s <= 1e-6 {
        return [l, l, l];
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    [
        hue_channel(p, q, h + 1.0 / 3.0).clamp(0.0, 1.0),
        hue_channel(p, q, h).clamp(0.0, 1.0),
        hue_channel(p, q, h - 1.0 / 3.0).clamp(0.0, 1.0),
    ]
}

/// Плитки плюс их соседи (8 направлений), у которых есть покрытие: кромка распознаётся на
/// трёх пикселях, поэтому новая краска в соседней плитке меняет край и у старой — без
/// пересчёта на шве 64 px осталась бы устаревшая приподнятая полоска предпросмотра.
pub fn with_neighbours(keys: Vec<Key>, cov: &MaskMap) -> Vec<Key> {
    let mut seen: std::collections::HashSet<Key> = keys.iter().copied().collect();
    let mut out = keys;
    let base = out.len();
    for n in 0..base {
        let (x, y) = out[n];
        for dy in -1..=1 {
            for dx in -1..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let k = (x + dx, y + dy);
                if cov.tiles.contains_key(&k) && seen.insert(k) {
                    out.push(k);
                }
            }
        }
    }
    out
}

/// Край по карте покрытия в точке (`x`, `y`) — для проверок и отчётов (медленный путь).
pub fn edge_at(map: &MaskMap, x: i32, y: i32, d: i32, a: f32) -> f32 {
    let k = 1.0 / ONE as f32;
    let at = |x: i32, y: i32| map.get(x, y) as f32 * k;
    let around = 0.25 * (at(x + d, y) + at(x - d, y) + at(x, y + d) + at(x, y - d));
    ((a.clamp(0.0, 1.0) - around) * 2.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pooled_curve_is_procraft() {
        assert!((pooled_over(1.0) - 0.783).abs() < 0.002);
        assert!(pooled_over(0.7) > 0.99);
        // абсолютный пул 0,5 → ~0,654: `pooled_over` делит на c
        assert!((0.5 * pooled_over(0.5) - 0.654).abs() < 0.01);
        assert_eq!(pooled_over(0.0), 0.0);
    }

    #[test]
    fn alpha_is_the_same_in_preview_and_commit() {
        let wet = WetEdge { strength: 1.0, ..WetEdge::default() };
        let p = wet.alpha(1.0, 0.0, Phase::Preview);
        let c = wet.alpha(1.0, 0.0, Phase::Commit);
        assert!((p - 0.783).abs() < 0.002);
        assert_eq!(p, c);
        assert!((wet.alpha(0.7, 1.0, Phase::Preview) - 1.0).abs() < 0.01);
        assert_eq!(WetEdge { width: 0.0, ..wet }.edge_distance(), 3);
        assert_eq!(WetEdge { width: 5.0, ..wet }.edge_distance(), 10);
    }
}

