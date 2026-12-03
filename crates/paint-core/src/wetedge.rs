//! «Влажный край» (湿边), вариант V1 — watercolor — перенесён из C3.
//!
//! Формулы — дословный перенос композитного прохода C3 (`SimpleShaders.metal`):
//! `weColorMask`, `weSoftnessMask`, `weRemappedAlpha`, `weFilterColor` для стиля 1
//! (watercolor), с множителями панели `WetEdgeGPUScale` (сила ×1,4, ширина ×0,7,
//! цветовые добавки ×2). Край затемняется и насыщается по HSL, но никогда не светлее
//! краски; на прозрачной основе цвет не меняется (как в C3).

/// Параметры влажного края в шкале панели C3.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WetEdge {
    /// Ширина (0…5, панель C3): множитель 0,7 уходит в шейдерные кривые.
    pub width: f32,
    /// Сила (0…2, панель C3): множитель 1,4, в шейдере обрезается по 2,8.
    pub strength: f32,
    /// Смягчение края (0…5, в кривой обрезается по 1).
    pub softness: f32,
    /// «Затемнение» (0…1): в шейдере добавляет к спаду светлоты до 2,0.
    pub darken: f32,
    /// «Насыщенность +» (0…1): в шейдере добавляет к приросту насыщенности до 2,0.
    pub saturation: f32,
    /// `true` — край заменяет покрытие, `false` — расширяет его (`max`, как в C3).
    pub solid: bool,
}

impl Default for WetEdge {
    fn default() -> Self {
        Self { width: 1.0, strength: 0.6, softness: 0.0, darken: 0.1, saturation: 0.0, solid: false }
    }
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if (e1 - e0).abs() < 1e-9 {
        return if x < e0 { 0.0 } else { 1.0 };
    }
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// C3: плавное продолжение шкалы за 0,75 — большие значения не обрезаются в единицу.
fn continuous01(v: f32) -> f32 {
    if v <= 0.75 {
        v
    } else {
        1.0 - 0.25 / (1.0 + 4.0 * (v - 0.75))
    }
}

/// C3: сила стиля 1 — мягкий порог и плавная шкала, предел 2,8 (после множителя 1,4).
fn strength01(s: f32) -> f32 {
    let s = s.clamp(0.0, 2.8);
    let gate = smoothstep(0.3, 0.7, s);
    continuous01(s * (0.6 + 0.4 * gate))
}

/// C3: ширина стиля 1 — 0…5 в параметр кривых 0…1.
fn width01(w: f32) -> f32 {
    continuous01(w.clamp(0.0, 5.0))
}

/// C3: максимум подъёма покрытия на краю (стиль 1).
fn lift_max(w: f32) -> f32 {
    let t = width01(w);
    0.40 + (0.70 - 0.40) * t
}

/// C3: маска цвета — полоса покрытия, где край затемняется (стиль 1).
fn color_mask(a: f32, w: f32) -> f32 {
    let a = a.clamp(0.0, 1.0);
    let t = width01(w);
    let hi = 0.04 + (0.12 - 0.04) * t;
    let lo = 0.45 + (0.72 - 0.45) * t;
    let hi2 = 0.78 + (0.96 - 0.78) * t;
    (smoothstep(0.008, hi, a) * (1.0 - smoothstep(lo, hi2, a))).clamp(0.0, 1.0)
}

/// C3: маска смягчения — у самого края покрытие приподнимается (стиль 1).
fn softness_mask(a: f32, w: f32) -> f32 {
    let a = a.clamp(0.0, 1.0);
    let t = width01(w);
    let hi = 0.03 + (0.10 - 0.03) * t;
    let lo = 0.24 + (0.42 - 0.24) * t;
    let hi2 = 0.42 + (0.68 - 0.42) * t;
    (smoothstep(0.008, hi, a) * (1.0 - smoothstep(lo, hi2, a))).clamp(0.0, 1.0)
}

impl WetEdge {
    pub fn active(&self) -> bool {
        self.strength > 0.0001
    }

    /// Панельные значения в шкалу шейдера C3 (watercolor).
    pub fn gpu(&self) -> (f32, f32) {
        ((self.strength.clamp(0.0, 2.0)) * 1.4, (self.width.clamp(0.0, 5.0)) * 0.7)
    }

    /// Покрытие после влажного края и маска цвета для этого покрытия.
    /// Возвращает `(покрытие, маска края)`: покрытие в 0…1 — сколько краски ляжет.
    pub fn coverage(&self, alpha: f32) -> (f32, f32) {
        let a = alpha.clamp(0.0, 1.0);
        let (s, w) = self.gpu();
        let edge = color_mask(a, w);
        let soft = softness_mask(a, w);
        let lift = strength01(s) * lift_max(w) * edge;
        // C3: плотность растёт от уже набранного покрытия — прозрачные хвосты не прыгают.
        let wet = 1.0 - (1.0 - a).powf(1.0 + 3.0 * lift);
        let transparency = (self.softness.clamp(0.0, 1.0) * soft * 0.75).clamp(0.0, 1.0);
        let filtered = (wet * (1.0 - transparency)).min(1.0).max(0.0);
        let out = if self.solid { filtered } else { a.max(filtered) };
        (out.clamp(0.0, 1.0), edge)
    }

    /// Цвет края: HSL-затемнение и насыщение основы под краской, как `weFilterColor` C3.
    /// `paint` и `base` — непреумноженные цвета 0…1, `base_alpha` — альфа основы.
    pub fn color(&self, paint: [f32; 3], base: [f32; 3], base_alpha: f32, edge: f32) -> [f32; 3] {
        let paint = [paint[0].clamp(0.0, 1.0), paint[1].clamp(0.0, 1.0), paint[2].clamp(0.0, 1.0)];
        let base_alpha = base_alpha.clamp(0.0, 1.0);
        // на прозрачной основе цвета нет — остаётся краска (C3)
        if base_alpha <= 0.0001 {
            return paint;
        }
        let (s, _w) = self.gpu();
        let mut effect = strength01(s) * edge.clamp(0.0, 1.0) * base_alpha;
        if effect <= 0.0001 {
            return paint;
        }
        let c = [
            (base[0].clamp(0.0, 1.0) / base_alpha).clamp(0.0, 1.0),
            (base[1].clamp(0.0, 1.0) / base_alpha).clamp(0.0, 1.0),
            (base[2].clamp(0.0, 1.0) / base_alpha).clamp(0.0, 1.0),
        ];
        let hsl = rgb_to_hsl(c);
        let max_sat = 0.27 + (self.saturation * 2.0).clamp(0.0, 2.0);
        let max_drop = 0.45 + (self.darken * 2.0).clamp(0.0, 2.0);
        let tone = hsl_to_rgb([
            hsl[0],
            (hsl[1] + max_sat).clamp(0.0, 1.0),
            (hsl[2] - max_drop).clamp(0.0, 1.0),
        ]);
        effect = effect.clamp(0.0, 1.0);
        let mixed = [
            paint[0] + (tone[0] - paint[0]) * effect,
            paint[1] + (tone[1] - paint[1]) * effect,
            paint[2] + (tone[2] - paint[2]) * effect,
        ];
        // C3: `min(mixed, paint)` — край никогда не светлее краски.
        [mixed[0].min(paint[0]), mixed[1].min(paint[1]), mixed[2].min(paint[2])]
    }
}

/// RGB → HSL (h в 0…1, s и l в 0…1), как в шейдере C3.
pub fn rgb_to_hsl(rgb: [f32; 3]) -> [f32; 3] {
    let (r, g, b) = (rgb[0], rgb[1], rgb[2]);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d.abs() < 1e-6 {
        return [0.0, 0.0, l];
    }
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [(h / 6.0).clamp(0.0, 1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0)]
}

/// HSL → RGB (обратное к [`rgb_to_hsl`]).
pub fn hsl_to_rgb(hsl: [f32; 3]) -> [f32; 3] {
    let h = hsl[0].rem_euclid(1.0);
    let s = hsl[1].clamp(0.0, 1.0);
    let l = hsl[2].clamp(0.0, 1.0);
    if s <= 1e-6 {
        return [l, l, l];
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let channel = |t: f32| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0)].map(|v| v.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_base_keeps_paint() {
        let w = WetEdge { width: 1.0, strength: 1.0, darken: 0.5, saturation: 0.5, ..WetEdge::default() };
        let paint = [0.9, 0.2, 0.2];
        assert_eq!(w.color(paint, [0.0, 0.0, 0.0], 0.0, 0.8), paint);
    }

    #[test]
    fn edge_darkens_but_never_brighter() {
        let w = WetEdge { width: 1.0, strength: 1.0, darken: 0.3, saturation: 0.1, ..WetEdge::default() };
        let paint = [0.8, 0.3, 0.3];
        let edge = w.color(paint, [1.0, 1.0, 1.0], 1.0, 1.0);
        assert!(edge[1] <= paint[1] + 1e-6 && edge[2] <= paint[2] + 1e-6, "{edge:?}");
        let l0 = rgb_to_hsl(paint)[2];
        let l1 = rgb_to_hsl(edge)[2];
        assert!(l1 < l0, "край должен темнеть: {l0} -> {l1}");
    }

    #[test]
    fn saturation_grows_on_grey_base() {
        let w = WetEdge { width: 1.0, strength: 2.0, saturation: 1.0, darken: 0.0, ..WetEdge::default() };
        let paint = [0.2, 0.6, 0.2];
        let base = [0.5, 0.5, 0.5];
        let edge = w.color(paint, base, 1.0, 0.9);
        let s0 = rgb_to_hsl(paint)[1];
        let s1 = rgb_to_hsl(edge)[1];
        assert!(s1 >= s0, "насыщенность не должна падать: {s0} -> {s1}");
    }

    #[test]
    fn coverage_lifts_soft_edge_and_keeps_full_center() {
        let w = WetEdge { width: 1.0, strength: 1.0, ..WetEdge::default() };
        let (a_soft, edge_soft) = w.coverage(0.35);
        assert!(a_soft > 0.35, "полукрай приподнимается: {a_soft}");
        assert!(edge_soft > 0.5, "маска края на 0,35 сильная: {edge_soft}");
        let (a_full, edge_full) = w.coverage(1.0);
        assert!((a_full - 1.0).abs() < 1e-6);
        assert!(edge_full < 0.01, "внутри краски края нет: {edge_full}");
    }

    #[test]
    fn hsl_roundtrip() {
        for c in [[0.2, 0.4, 0.8], [1.0, 0.0, 0.0], [0.5, 0.5, 0.5], [0.1, 0.9, 0.3]] {
            let back = hsl_to_rgb(rgb_to_hsl(c));
            for i in 0..3 {
                assert!((back[i] - c[i]).abs() < 1e-4, "{c:?} -> {back:?}");
            }
        }
    }
}
