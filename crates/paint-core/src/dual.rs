//! Двойная кисть: режимы смешивания покрытий первой и второй кисти.
//! Режимы, коды и формулы соответствуют C3 `dualCombineCoverage`
//! (`Sources/Shaders/SimpleShaders.metal`, 9 режимов 0/1/2/3/4/8/11/17/28).

use std::sync::Arc;

/// Режим смешивания покрытий первой и второй кисти — 9 режимов C3
/// (`DualBrushBlendMode` / `dualCombineCoverage` в SimpleShaders.metal).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DualMode {
    Normal,
    #[default]
    Multiply,
    Darken,
    ColorBurn,
    LinearBurn,
    ColorDodge,
    Overlay,
    HardMix,
    LinearHeight,
}

impl DualMode {
    pub const ALL: [DualMode; 9] = [
        Self::Normal,
        Self::Multiply,
        Self::Darken,
        Self::ColorBurn,
        Self::LinearBurn,
        Self::ColorDodge,
        Self::Overlay,
        Self::HardMix,
        Self::LinearHeight,
    ];

    /// Код режима для шейдера: точные значения C3 `dualBlendMode`.
    pub fn code(self) -> u8 {
        match self {
            Self::Normal => 0,
            Self::Multiply => 1,
            Self::Darken => 2,
            Self::ColorBurn => 3,
            Self::LinearBurn => 4,
            Self::ColorDodge => 8,
            Self::Overlay => 11,
            Self::HardMix => 17,
            Self::LinearHeight => 28,
        }
    }

    pub fn from_code(v: u8) -> Self {
        match v {
            0 => Self::Normal,
            2 => Self::Darken,
            3 => Self::ColorBurn,
            4 => Self::LinearBurn,
            8 => Self::ColorDodge,
            11 => Self::Overlay,
            17 => Self::HardMix,
            28 => Self::LinearHeight,
            _ => Self::Multiply,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Multiply => "multiply",
            Self::Darken => "darken",
            Self::ColorBurn => "color_burn",
            Self::LinearBurn => "linear_burn",
            Self::ColorDodge => "color_dodge",
            Self::Overlay => "overlay",
            Self::HardMix => "hard_mix",
            Self::LinearHeight => "linear_height",
        }
    }

    pub fn from_key(s: &str) -> Self {
        if let Some(m) = Self::ALL.into_iter().find(|m| m.key() == s) {
            return m;
        }
        match s {
            // Старые сохранения GrazySAI: «Вычитание» по формуле совпадало с LinearBurn,
            // «Высота» — ближайший C3-режим LinearHeight.
            "subtract" => Self::LinearBurn,
            "height" => Self::LinearHeight,
            _ => Self::Multiply,
        }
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

fn c3_sixth(v: f32) -> f32 {
    let q = v * v;
    q * q * q
}

/// C3 `dualHeight`: тонкий край второй кисти поднимает покрытие первой.
fn c3_dual_height(primary: f32, secondary: f32) -> f32 {
    let a = primary.clamp(0.0, 1.0);
    let b = secondary.clamp(0.0, 1.0);
    let middle = 2.0 * (0.5 - (a - 0.5).abs());
    let rise = 40.0 * (0.2 - b).max(0.0) * (c3_sixth(a) + c3_sixth(middle));
    (rise + 0.5 * a).max((rise - a) * b + 2.0 * a).clamp(0.0, 1.0)
}

fn c3_burn(d: f32, s: f32) -> f32 {
    if s <= 0.0001 {
        0.0
    } else {
        (1.0 - (1.0 - d) / s).min(1.0)
    }
}

fn c3_dodge(d: f32, s: f32) -> f32 {
    if s >= 0.9999 {
        1.0
    } else {
        (d / (1.0 - s).max(0.0001)).min(1.0)
    }
}

fn c3_overlay(d: f32, s: f32) -> f32 {
    if d < 0.5 {
        2.0 * d * s
    } else {
        1.0 - 2.0 * (1.0 - d) * (1.0 - s)
    }
}

/// Точная копия C3 `dualCombineCoverage(primary, secondary, mode)`
/// (`Sources/Shaders/SimpleShaders.metal`): 9 режимов с кодами 0/1/2/3/4/8/11/17/28.
pub fn dual_combine(mode: DualMode, primary: f32, secondary: f32) -> f32 {
    let p = primary.clamp(0.0, 1.0);
    let s = secondary.clamp(0.0, 1.0);
    let r = match mode {
        DualMode::Normal => p + (1.0 - p) * s,
        DualMode::Multiply => p * s,
        DualMode::Darken => p.min(s),
        DualMode::ColorBurn => c3_burn(p, s),
        DualMode::LinearBurn => (p + s - 1.0).max(0.0),
        DualMode::ColorDodge => c3_dodge(p, s),
        DualMode::Overlay => c3_overlay(p, s),
        DualMode::HardMix => if p + s >= 1.0 { 1.0 } else { 0.0 },
        DualMode::LinearHeight => c3_dual_height(p, s),
    };
    r.clamp(0.0, 1.0)
}

/// Объединение покрытий готовой кисти и второй формы (C3 `dualCombineCoverage`).
pub fn dual_blend(mode: DualMode, p: f32, s: f32) -> f32 {
    dual_combine(mode, p, s)
}

/// Маска второй кисти поверх покрытия первой. `v` — покрытие первой, `t` — покрытие
/// второй, `d` — её вес (`secondary_strength * flow`, как в шейдере GrazySAI).
/// При `d <= 0` вторая кисть выключена (C3 `dualEnabled`), первая остаётся без изменений.
pub fn mask_combine(mode: DualMode, v: f32, t: f32, d: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    // Как C3 `dualCombineCoverage`: не обрезаем вторую кисть по первой. В Normal
    // (`p + (1-p)*s`) и HardMix (`p+s >= 1`) она видна и там, где первая не покрыла;
    // остальные режимы при `v = 0` сами дают 0 по формуле.
    if d <= 0.0 {
        return v;
    }
    dual_combine(mode, v, (t * d).clamp(0.0, 1.0))
}

/// CPU-аналог шейдерной второй формы: силы обеих кистей масштабируют покрытия,
/// затем действует C3-режим. `flip` на формулу не влияет (как в C3).
pub fn dual_apply(primary: f32, secondary: f32, mode: DualMode, ps: f32, ss: f32, _flip: bool) -> f32 {
    let p = (primary * ps).clamp(0.0, 1.0);
    if ss <= 0.0 {
        return p;
    }
    dual_combine(mode, p, (secondary * ss).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_modes_match_c3_codes_and_formulas() {
        let codes: Vec<u8> = DualMode::ALL.iter().map(|m| m.code()).collect();
        assert_eq!(codes, vec![0, 1, 2, 3, 4, 8, 11, 17, 28]);
        for m in DualMode::ALL {
            assert_eq!(DualMode::from_code(m.code()), m);
        }
        assert_eq!(DualMode::from_key("subtract"), DualMode::LinearBurn);
        assert_eq!(DualMode::from_key("height"), DualMode::LinearHeight);
        assert!((dual_combine(DualMode::Multiply, 0.8, 0.5) - 0.4).abs() < 1e-6);
        assert!((dual_combine(DualMode::Normal, 0.5, 0.5) - 0.75).abs() < 1e-6);
        assert!((dual_combine(DualMode::LinearBurn, 0.8, 0.5) - 0.3).abs() < 1e-6);
        assert!((dual_combine(DualMode::Darken, 0.8, 0.3) - 0.3).abs() < 1e-6);
        assert!((dual_combine(DualMode::ColorBurn, 0.8, 0.5) - 0.6).abs() < 1e-6);
        assert!((dual_combine(DualMode::ColorDodge, 0.2, 0.5) - 0.4).abs() < 1e-6);
        assert!((dual_combine(DualMode::Overlay, 0.25, 0.5) - 0.25).abs() < 1e-6);
        assert_eq!(dual_combine(DualMode::HardMix, 0.6, 0.3), 0.0);
        assert_eq!(dual_combine(DualMode::HardMix, 0.6, 0.4), 1.0);
        assert_eq!(dual_combine(DualMode::Multiply, 0.0, 1.0), 0.0);
        assert_eq!(dual_combine(DualMode::Normal, 0.0, 0.5), 0.5);
    }

    #[test]
    fn mask_combine_matches_c3_dual_coverage() {
        assert!((mask_combine(DualMode::Multiply, 0.8, 0.2, 0.25) - 0.8 * 0.05).abs() < 1e-6);
        for mode in [
            DualMode::Normal,
            DualMode::Multiply,
            DualMode::Darken,
            DualMode::ColorBurn,
            DualMode::LinearBurn,
            DualMode::ColorDodge,
            DualMode::Overlay,
            DualMode::HardMix,
            DualMode::LinearHeight,
        ] {
            assert!((mask_combine(mode, 0.6, 0.7, 0.0) - 0.6).abs() < 1e-6, "{mode:?}");
        }
        assert_eq!(mask_combine(DualMode::Normal, 0.0, 1.0, 1.0), 1.0);
        assert_eq!(mask_combine(DualMode::Multiply, 0.0, 1.0, 1.0), 0.0);
        assert_eq!(mask_combine(DualMode::Multiply, 0.8, 0.5, 1.0), 0.4);
        assert!((mask_combine(DualMode::Normal, 0.25, 0.5, 0.5) - (0.25 + 0.75 * 0.25)).abs() < 1e-6);
        let expect = c3_dual_height(0.6, 0.7);
        assert!((mask_combine(DualMode::LinearHeight, 0.6, 0.7, 1.0) - expect).abs() < 1e-6);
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
