//! Двойная кисть (как в PhotoCraft): вторая форма маскирует покрытие первой.
//! Формула совпадает с `dual_blend` из PhotoCraft (`crates/paint/src/render.rs`).

use std::sync::Arc;

/// Режим смешивания покрытий первой и второй кисти.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DualMode {
    Normal,
    #[default]
    Multiply,
    Subtract,
    Darken,
    Overlay,
    ColorDodge,
    ColorBurn,
    LinearBurn,
    HardMix,
    LinearHeight,
    Height,
}

impl DualMode {
    pub const ALL: [DualMode; 11] = [
        Self::Normal,
        Self::Multiply,
        Self::Subtract,
        Self::Darken,
        Self::Overlay,
        Self::ColorDodge,
        Self::ColorBurn,
        Self::LinearBurn,
        Self::HardMix,
        Self::LinearHeight,
        Self::Height,
    ];

    pub fn code(self) -> u8 {
        match self {
            Self::Normal => 0,
            Self::Multiply => 1,
            Self::Subtract => 2,
            Self::Darken => 3,
            Self::Overlay => 4,
            Self::ColorDodge => 5,
            Self::ColorBurn => 6,
            Self::LinearBurn => 7,
            Self::HardMix => 8,
            Self::LinearHeight => 9,
            Self::Height => 10,
        }
    }

    pub fn from_code(v: u8) -> Self {
        *Self::ALL.get(v as usize).unwrap_or(&Self::Multiply)
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Multiply => "multiply",
            Self::Subtract => "subtract",
            Self::Darken => "darken",
            Self::Overlay => "overlay",
            Self::ColorDodge => "color_dodge",
            Self::ColorBurn => "color_burn",
            Self::LinearBurn => "linear_burn",
            Self::HardMix => "hard_mix",
            Self::LinearHeight => "linear_height",
            Self::Height => "height",
        }
    }

    pub fn from_key(s: &str) -> Self {
        Self::ALL.into_iter().find(|m| m.key() == s).unwrap_or(Self::Multiply)
    }
}

/// Параметры двойной кисти, уже разрешённые для движка (картинка вторая — `tip`).
#[derive(Clone)]
pub struct DualParams {
    pub enabled: bool,
    pub mode: DualMode,
    pub primary_strength: f32,
    pub secondary_strength: f32,
    /// Размер второй кисти относительно диаметра первой (0.05..=4.0).
    pub size_ratio: f32,
    pub hardness: f32,
    /// Шаг второй кисти в долях её диаметра (как `DualBrush::spacing` PhotoCraft).
    pub spacing: f32,
    /// Разброс по обеим осям (`bothAxes`); иначе сдвиг только поперёк направления мазка.
    pub both_axes: bool,
    /// Максимальный вклад второй кисти (`opacity`), умножается на `secondary_strength`.
    pub opacity: f32,
    /// Вклад каждого отпечатка второй кисти (`flow`).
    pub flow: f32,
    /// Толщина второй формы (вторая ось).
    pub ratio: f32,
    /// Поворот второй формы, радианы (по часовой).
    pub angle: f32,
    pub follow: bool,
    /// Разброс второй формы — доля её радиуса (0..=2).
    pub scatter: f32,
    /// Сколько форм второй кисти на один отпечаток (1..=16).
    pub count: u8,
    pub flip: bool,
    /// Картинка второй кисти (None — круг с `hardness`).
    pub stamp: Option<Arc<crate::stroke::Stamp>>,
}

impl DualParams {
    pub fn is_active(&self) -> bool {
        self.enabled && (self.primary_strength > 0.0 || self.secondary_strength > 0.0)
    }

    /// Вторая форма для отпечатка с центром `(cx, cy)` и диаметром первой `diameter`.
    pub fn make_dab(&self, cx: f32, cy: f32, diameter: f32, heading: f32, seed: u64) -> crate::tip_gpu::DualDab {
        self.make_dab_active(cx, cy, diameter, heading, seed, true)
    }

    /// То же с признаком `active`: пропущенный по шагу второй кисти отпечаток даёт нулевое
    /// покрытие второй формы (`count = 0`), но первая кисть всё равно проходит через формулу режима.
    pub fn make_dab_active(&self, cx: f32, cy: f32, diameter: f32, heading: f32, _seed: u64, active: bool) -> crate::tip_gpu::DualDab {
        let d2 = (diameter * self.size_ratio).max(0.5);
        let angle = self.angle + if self.follow { heading } else { 0.0 };
        crate::tip_gpu::DualDab {
            x: cx,
            y: cy,
            radius: d2 * 0.5,
            hardness: self.hardness.clamp(0.0, 1.0),
            ratio: self.ratio.clamp(0.05, 1.0),
            cos: angle.cos(),
            sin: angle.sin(),
            dir_x: heading.cos(),
            dir_y: heading.sin(),
            mode: self.mode.code(),
            primary_strength: self.primary_strength.clamp(0.0, 1.0),
            secondary_strength: self.secondary_strength.clamp(0.0, 1.0),
            opacity: self.opacity.clamp(0.0, 1.0),
            flow: self.flow.clamp(0.0, 1.0),
            scatter: self.scatter.clamp(0.0, 2.0),
            both_axes: self.both_axes,
            count: if active { self.count.clamp(1, 16) } else { 0 },
            flip: self.flip,
            stamp: self.stamp.clone(),
        }
    }
}

impl Default for DualParams {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: DualMode::Multiply,
            primary_strength: 1.0,
            secondary_strength: 1.0,
            size_ratio: 0.55,
            hardness: 0.8,
            spacing: 0.25,
            both_axes: false,
            opacity: 1.0,
            flow: 1.0,
            ratio: 1.0,
            angle: 0.0,
            follow: false,
            scatter: 0.0,
            count: 1,
            flip: false,
            stamp: None,
        }
    }
}

/// Объединение покрытий готовой кисти и второй формы (точно как `dual_blend` PhotoCraft).
pub fn dual_blend(mode: DualMode, p: f32, s: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    let s = s.clamp(0.0, 1.0);
    let lifts = matches!(mode, DualMode::Normal | DualMode::Darken | DualMode::Overlay | DualMode::LinearBurn | DualMode::HardMix);
    if p <= 0.001 {
        return if lifts { s } else { 0.0 };
    }
    let alpha = match mode {
        DualMode::Normal => p + s - p * s,
        DualMode::Multiply => p * s,
        DualMode::Darken => p.min(s),
        DualMode::Overlay => {
            if p < 0.5 {
                2.0 * p * s
            } else {
                1.0 - 2.0 * (1.0 - p) * (1.0 - s)
            }
        }
        DualMode::ColorDodge => {
            if s >= 1.0 {
                1.0
            } else {
                (p / (1.0 - s).max(0.0001)).min(1.0)
            }
        }
        DualMode::ColorBurn => {
            if s <= 0.0 {
                0.0
            } else {
                (1.0 - (1.0 - p) / s.max(0.0001)).max(0.0)
            }
        }
        DualMode::LinearBurn => (p + s - 1.0).max(0.0),
        DualMode::HardMix => {
            if p + s >= 1.0 {
                1.0
            } else {
                0.0
            }
        }
        DualMode::LinearHeight => p * (0.5 + 0.5 * s),
        DualMode::Subtract => (p - (1.0 - s)).max(0.0),
        DualMode::Height => {
            if s >= 1.0 - p * 1.0 {
                p
            } else {
                0.0
            }
        }
    };
    let out = if lifts { alpha } else { alpha.min(p) };
    out.clamp(0.0, 1.0)
}

/// Маска второй кисти поверх покрытия первой по точной формуле `mask_combine` PhotoCraft:
/// `v` — покрытие первой, `t` — покрытие второй, `d` — её сила (`opacity * secondary_strength`).
pub fn mask_combine(mode: DualMode, v: f32, t: f32, d: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let v = v.clamp(0.0, 1.0);
    let t = t.clamp(0.0, 1.0);
    let d = d.clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * d;
    let r = match mode {
        DualMode::Normal => v + d * t - v * d * t,
        DualMode::Multiply => v * (1.0 - d + d * t),
        DualMode::Subtract => (v - d * (1.0 - t)).max(0.0),
        DualMode::Darken => v.min(1.0 - d + d * t),
        DualMode::Overlay => {
            let o = if v < 0.5 { 2.0 * v * t } else { 1.0 - 2.0 * (1.0 - v) * (1.0 - t) };
            lerp(v, o)
        }
        DualMode::ColorDodge => lerp(v, (v / (1.0 - t).max(1e-3)).min(1.0)),
        DualMode::ColorBurn => lerp(v, 1.0 - ((1.0 - v) / t.max(1e-3)).min(1.0)),
        DualMode::LinearBurn => lerp(v, (v + t - 1.0).max(0.0)),
        DualMode::HardMix => lerp(v, if v + t > 1.0 { 1.0 } else { 0.0 }),
        DualMode::LinearHeight => v * ((t - (1.0 - d * v)) * 4.0 + 0.5).clamp(0.0, 1.0),
        DualMode::Height => {
            if t >= 1.0 - d * v {
                v
            } else {
                0.0
            }
        }
    };
    r.clamp(0.0, 1.0)
}

/// CPU-аналог шейдерной второй формы. `flip` отражает картину по X (сам пиксель формы задаёт
/// вызывающий), на саму формулу маски он не влияет — как в PhotoCraft.
pub fn dual_apply(primary: f32, secondary: f32, mode: DualMode, ps: f32, ss: f32, _flip: bool) -> f32 {
    mask_combine(mode, (primary * ps).clamp(0.0, 1.0), secondary.clamp(0.0, 1.0), ss.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_blend_matches_photocraft_formulas() {
        assert!((dual_blend(DualMode::Multiply, 0.8, 0.5) - 0.4).abs() < 1e-6);
        assert!((dual_blend(DualMode::Normal, 0.5, 0.5) - 0.75).abs() < 1e-6);
        assert!((dual_blend(DualMode::LinearBurn, 0.8, 0.5) - 0.3).abs() < 1e-6);
        assert_eq!(dual_blend(DualMode::Multiply, 0.0, 1.0), 0.0);
        assert_eq!(dual_blend(DualMode::Normal, 0.0, 0.5), 0.5);
    }

    #[test]
    fn mask_combine_matches_photocraft_legacy_dual() {
        // Тот же случай, что в тесте PhotoCraft dual_brush_opacity_controls_mask_strength:
        // opacity = 0.25, secondary_strength = 1, v = 0.8, t = 0.2 → 0.8 * (1 - 0.25 + 0.25*0.2).
        assert!((mask_combine(DualMode::Multiply, 0.8, 0.2, 0.25) - 0.64).abs() < 1e-6);
        // Нулевая сила второй кисти оставляет первую без изменений в обычных режимах.
        for mode in [
            DualMode::Normal,
            DualMode::Multiply,
            DualMode::Subtract,
            DualMode::Darken,
            DualMode::Overlay,
            DualMode::ColorDodge,
            DualMode::ColorBurn,
            DualMode::LinearBurn,
            DualMode::HardMix,
        ] {
            assert!((mask_combine(mode, 0.6, 0.7, 0.0) - 0.6).abs() < 1e-6, "{mode:?}");
        }
        // LinearHeight / Height в самой формуле PhotoCraft зависят от t даже при d = 0.
        let expect = 0.6_f32 * ((0.7_f32 - 1.0) * 4.0 + 0.5).clamp(0.0, 1.0);
        assert!((mask_combine(DualMode::LinearHeight, 0.6, 0.7, 0.0) - expect).abs() < 1e-6);
        // Нулевое покрытие первой кисти всегда даёт 0.
        assert_eq!(mask_combine(DualMode::Normal, 0.0, 1.0, 1.0), 0.0);
        assert_eq!(mask_combine(DualMode::Multiply, 0.8, 0.5, 1.0), 0.4);
        assert!((mask_combine(DualMode::Normal, 0.25, 0.5, 0.5) - (0.25 + 0.5 * 0.5 - 0.25 * 0.5 * 0.5)).abs() < 1e-6);
    }

    #[test]
    fn dual_params_defaults_and_counts_match_photocraft() {
        let d = DualParams::default();
        assert_eq!(d.mode, DualMode::Multiply);
        assert_eq!(d.count.clamp(1, 16), 1);
        assert_eq!(d.spacing, 0.25);
        assert_eq!(d.opacity, 1.0);
        assert_eq!(d.flow, 1.0);
        let mut d = DualParams { enabled: true, count: 20, ..d };
        let dab = d.make_dab(0.0, 0.0, 100.0, 0.0, 1);
        assert_eq!(dab.count, 16);
        d.count = 4;
        let off = d.make_dab_active(0.0, 0.0, 100.0, 0.0, 1, false);
        assert_eq!(off.count, 0);
    }
}
