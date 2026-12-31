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
    /// Толщина второй формы (вторая ось).
    pub ratio: f32,
    /// Поворот второй формы, радианы (по часовой).
    pub angle: f32,
    pub follow: bool,
    /// Разброс второй формы — доля её диаметра (0..=2).
    pub scatter: f32,
    /// Сколько форм второй кисти на один отпечаток (1..=8).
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
        let d2 = (diameter * self.size_ratio).max(0.5);
        let mut angle = self.angle + if self.follow { heading } else { 0.0 };
        if seed != 0 {
            // лёгкий детерминированный доворот, чтобы повторяющиеся отпечатки не были штампом
            let r = crate::dynamics::hash01(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            angle += (r - 0.5) * 0.35;
        }
        crate::tip_gpu::DualDab {
            x: cx,
            y: cy,
            radius: d2 * 0.5,
            hardness: self.hardness.clamp(0.0, 1.0),
            ratio: self.ratio.clamp(0.05, 1.0),
            cos: angle.cos(),
            sin: angle.sin(),
            mode: self.mode.code(),
            primary_strength: self.primary_strength.clamp(0.0, 1.0),
            secondary_strength: self.secondary_strength.clamp(0.0, 1.0),
            scatter: self.scatter.max(0.0).min(2.0),
            count: self.count.clamp(1, 8),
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

/// CPU-аналог шейдерной второй формы: `u,v` — координаты точки в системе второй кисти.
/// `covered` вычисляется вызывающим по форме (круг/картинка).
pub fn dual_apply(primary: f32, secondary: f32, mode: DualMode, ps: f32, ss: f32, flip: bool) -> f32 {
    let p = (primary * ps).clamp(0.0, 1.0);
    let s = (secondary * ss).clamp(0.0, 1.0);
    let mut out = dual_blend(mode, p, s);
    if flip {
        out = p * (1.0 - out);
    }
    out.clamp(0.0, 1.0)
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
}
