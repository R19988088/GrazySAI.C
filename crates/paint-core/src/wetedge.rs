//! «Влажный край» (湿边) — перенос ProCraft `stroke_pixel` из `crates/gpu/src/shaders/composite.wgsl`
//! (ProCraft 0.0.8-beta; тот же стиль, что первый слот `WetStyle::Photoshop` в PhotoCraft):
//!
//! * край не «расширяется» маской ширины — рисунок даёт сама плотность краски:
//!   `pooled_over(a) = 1 - |sin(4,5a)/(4,5a)|` — сплошное 1,0 оседает до ~0,783, а там, где
//!   краска тоньше (~0,7), плотность возвращается к 1,0 и получается кромка;
//! * пул плотности применяется в каждом кадре (ProCraft рисует с `preview: false`), поэтому
//!   в момент подъёма пера картинка не меняется; отдельная ветка `preview` в шейдере ProCraft
//!   у обычной кисти не включается;
//! * цвет не трогается: альфа умножается на плотность, тон краски сохраняется.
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
    /// Ширина панели (0…5) — ProCraft V1 её не использует: расстояние до соседей фиксировано.
    pub width: f32,
    /// Сила (0…2): в ProCraft это `wet` 0…1, здесь берётся `clamp01(сила)`.
    pub strength: f32,
    /// Смягчение (0…1) — ProCraft V1 его не использует.
    pub softness: f32,
    /// «Затемнение» (0…1) — ProCraft V1 цвет не трогает.
    pub darken: f32,
    /// «Насыщенность +» (0…1) — ProCraft V1 цвет не трогает.
    pub saturation: f32,
    /// «Мягкое покрытие» — ProCraft V1 не зажимает альфу.
    pub solid: bool,
}

impl Default for WetEdge {
    fn default() -> Self {
        Self { width: 1.0, strength: 1.0, softness: 0.0, darken: 0.0, saturation: 0.0, solid: false }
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

impl WetEdge {
    pub fn active(&self) -> bool {
        self.strength > 0.0001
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
        let rim = (a * (1.0 + 0.6 * wet)).min(1.0);
        (base + e * (rim - base)).clamp(0.0, 1.0)
    }

    /// ProCraft V1 цвет краски не меняет: пул работает только по плотности.
    /// Параметры затемнения/насыщенности оставлены ради совместимости панели и пресетов.
    pub fn color(&self, paint: [f32; 3], _base: [f32; 4], _edge: f32) -> [f32; 3] {
        paint
    }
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

