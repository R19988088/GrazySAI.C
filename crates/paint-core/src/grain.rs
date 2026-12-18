//! Зерно (颗粒) кисти — процедурный шум в координатах холста, как в C3
//! (`BrushGrainMath.h` / `BrushGrainResolver.swift`).
//!
//! Поле шума зависит только от глобальных пикселей холста, размера зерна и разброса
//! размера — не от отпечатка, не от его seed и не от соседних плиток. Поэтому оно
//! **заранее выпекается** (预烘焙) плитками 64×64: CPU-путь кладёт плитки в кэш
//! штриха, GPU-путь считает те же плитки compute-шейдером в один буфер и читает их
//! из шейдеров отпечатков. Обе стороны используют одну формулу, одну целочисленную
//! хэш-функцию и одно квантование Q16, поэтому результаты совпадают побитно.
//!
//! Один пиксель плитки — два `u32`: `lo = base | (densityNoise << 16)`, `hi = cell`,
//! где `base` — основной шум, `densityNoise` — шум маски плотности (со сдвигом
//! +157,+89 px), `cell` — сглаженный случай яркости «зерна» (для разброса яркости).

use std::f32::consts::TAU;

/// Источник управления разбросом зерна (C3: control / brightnessControl / flowControl).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GrainControl {
    #[default]
    Off,
    Pressure,
    Direction,
    Tilt,
    Rotation,
}

impl GrainControl {
    /// Все варианты в порядке списка интерфейса.
    pub const ALL: [GrainControl; 5] = [
        GrainControl::Off,
        GrainControl::Pressure,
        GrainControl::Direction,
        GrainControl::Tilt,
        GrainControl::Rotation,
    ];

    pub fn code(self) -> u8 {
        match self {
            GrainControl::Off => 0,
            GrainControl::Pressure => 1,
            GrainControl::Direction => 2,
            GrainControl::Tilt => 3,
            GrainControl::Rotation => 4,
        }
    }

    pub fn from_code(v: u8) -> GrainControl {
        match v {
            1 => GrainControl::Pressure,
            2 => GrainControl::Direction,
            3 => GrainControl::Tilt,
            4 => GrainControl::Rotation,
            _ => GrainControl::Off,
        }
    }
}

/// Полные параметры зерна кисти в единицах панели (C3: BrushGrainConfig).
#[derive(Clone, Debug, PartialEq)]
pub struct ProcGrain {
    /// Раздел «Зерно» включён переключателем; при выключенном значения сохраняются.
    pub on: bool,
    /// Плотность зерна, 0..=100 %.
    pub density: f32,
    /// Размер зерна, 1..=300 % (100 — базовый).
    pub size: f32,
    /// Разброс размера (искажение поля), 0..=100 %.
    pub size_jitter: f32,
    /// Разброс плотности (вторая маска), 0..=100 %.
    pub density_jitter: f32,
    /// Разброс яркости (сдвиг на клетку зерна), 0..=100 %.
    pub brightness_jitter: f32,
    /// Разброс потока (случайная плотность каждого отпечатка), 0..=100 %.
    pub flow_jitter: f32,
    /// Управление плотностью.
    pub control: GrainControl,
    /// Управление разбросом яркости.
    pub brightness_control: GrainControl,
    /// Управление разбросом потока.
    pub flow_control: GrainControl,
}

impl Default for ProcGrain {
    fn default() -> Self {
        ProcGrain {
            on: true,
            density: 0.0,
            size: 100.0,
            size_jitter: 0.0,
            density_jitter: 0.0,
            brightness_jitter: 0.0,
            flow_jitter: 0.0,
            control: GrainControl::Off,
            brightness_control: GrainControl::Off,
            flow_control: GrainControl::Off,
        }
    }
}

/// Развёрнутые параметры зерна одного отпечатка (C3: BrushGrainParams + Resolved).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct ResolvedGrain {
    /// Плотность после управления и разброса потока, 0..=1.
    pub density: f32,
    /// Масштаб шума в пикселях холста, 0.7..=20.7.
    pub noise_scale: f32,
    /// Амплитуда искажения координат в пикселях; 0 — без искажения.
    pub warp_amplitude: f32,
    /// Сила маски плотности: pow(densityJitter, 1.15).
    pub density_amount: f32,
    /// Сила разброса яркости: pow(brightnessJitter, 1.15).
    pub brightness_amount: f32,
}

impl ResolvedGrain {
    /// Зерно вообще влияет на отпечаток.
    pub fn active(&self) -> bool {
        self.density > 0.0001
    }

    /// Параметры поля (только от них зависит выпеченная плитка): ключ кэша.
    pub fn field_key(&self) -> (u32, u32) {
        (self.noise_scale.to_bits(), self.warp_amplitude.to_bits())
    }

    /// Масштаб шума по размеру зерна (C3 `noiseScale`).
    pub fn scale_of_size(size: f32) -> f32 {
        let logical = size.clamp(1.0, 300.0);
        let normalized = ((logical - 1.0) / 199.0).clamp(0.0, 1.0);
        0.7 + normalized.powf(1.35) * 20.0
    }

    /// Амплитуда искажения по разбросу размера (C3 `warpAmplitude`).
    pub fn warp_of_jitter(noise_scale: f32, size_jitter: f32) -> f32 {
        let jitter = size_jitter.clamp(0.0, 1.0).powf(1.35);
        if jitter <= 0.0001 {
            0.0
        } else {
            noise_scale * 0.55 * jitter
        }
    }
}

/// Значение источника управления 0..=1 (C3 `BrushDynamics.controlValue`).
pub fn control_value(c: GrainControl, pressure: f32, heading: f32, pen: [f32; 3]) -> f32 {
    match c {
        GrainControl::Off => 1.0,
        GrainControl::Pressure => pressure.clamp(0.0, 1.0),
        GrainControl::Direction => (heading / TAU).rem_euclid(1.0),
        GrainControl::Tilt => pen[0].clamp(0.0, 1.0),
        GrainControl::Rotation => pen[2].rem_euclid(1.0),
    }
}

impl ProcGrain {
    /// Развернуть параметры для одного отпечатка.
    /// `flow_unit` — случайное число 0..1 этого отпечатка (разброс потока).
    pub fn resolve(&self, pressure: f32, heading: f32, pen: [f32; 3], flow_unit: f32) -> ResolvedGrain {
        let clampf = |v: f32, lo: f32, hi: f32| if v.is_finite() { v.clamp(lo, hi) } else { lo };
        let density_weight = if self.control == GrainControl::Off {
            1.0
        } else {
            control_value(self.control, pressure, heading, pen).clamp(0.0, 1.0)
        };
        let bright_weight = if self.brightness_control == GrainControl::Off {
            1.0
        } else {
            control_value(self.brightness_control, pressure, heading, pen).clamp(0.0, 1.0)
        };
        let flow_weight = if self.flow_control == GrainControl::Off {
            1.0
        } else {
            control_value(self.flow_control, pressure, heading, pen).clamp(0.0, 1.0)
        };
        let base_density = clampf(self.density, 0.0, 100.0) / 100.0 * density_weight;
        let flow_jitter = clampf(self.flow_jitter, 0.0, 100.0) / 100.0 * flow_weight;
        // C3 BrushDynamics.applyJitter(density, flowJitter): value + (u*2-1)*value*jitter.
        let density = (base_density + (flow_unit * 2.0 - 1.0) * base_density * flow_jitter).clamp(0.0, 1.0);
        let size = clampf(self.size, 1.0, 300.0);
        let noise_scale = ResolvedGrain::scale_of_size(size);
        let warp_amplitude = ResolvedGrain::warp_of_jitter(noise_scale, clampf(self.size_jitter, 0.0, 100.0) / 100.0);
        let density_amount = (clampf(self.density_jitter, 0.0, 100.0) / 100.0).powf(1.15);
        let brightness_jitter = (clampf(self.brightness_jitter, 0.0, 100.0) / 100.0 * bright_weight).clamp(0.0, 1.0);
        let brightness_amount = brightness_jitter.powf(1.15);
        ResolvedGrain {
            density,
            noise_scale,
            warp_amplitude,
            density_amount,
            brightness_amount,
        }
    }
}

/// Размер плитки поля зерна (совпадает с плиткой холста).
pub const GRAIN_TILE: i32 = 64;
/// Пикселей в плитке поля.
pub const GRAIN_TILE_PX: usize = (GRAIN_TILE * GRAIN_TILE) as usize;
/// Сколько `u32` занимает один пиксель выпеченной плитки.
pub const GRAIN_PIXEL_WORDS: usize = 2;
/// Сколько `u32` занимает одна выпеченная плитка.
pub const GRAIN_TILE_WORDS: usize = GRAIN_TILE_PX * GRAIN_PIXEL_WORDS;

/// Целочисленный хэш решётки → 0..1 (кратно 2^-24, точно представимо в f32).
/// Одинаковая формула на CPU и в WGSL — поле выпекается побитно одинаково.
#[inline]
pub fn hash21(ix: i32, iy: i32) -> f32 {
    let mut h = (ix as u32).wrapping_mul(374_761_393) ^ (iy as u32).wrapping_mul(668_265_263);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    (h >> 8) as f32 * (1.0 / 16_777_216.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Гладкий value-noise (C3 `valueNoise`, хэш — целочисленный).
#[inline]
pub fn value_noise(px: f32, py: f32) -> f32 {
    let bx = px.floor();
    let by = py.floor();
    let tx = px - bx;
    let ty = py - by;
    let ix = bx as i32;
    let iy = by as i32;
    let sx = tx * tx * (3.0 - 2.0 * tx);
    let sy = ty * ty * (3.0 - 2.0 * ty);
    let n00 = hash21(ix, iy);
    let n10 = hash21(ix + 1, iy);
    let n01 = hash21(ix, iy + 1);
    let n11 = hash21(ix + 1, iy + 1);
    lerp(lerp(n00, n10, sx), lerp(n01, n11, sx), sy)
}

/// Фрактальный шум из трёх октав (C3 `fbmNoise`: амплитуды 0.56/0.28/0.14, шаг 2.07).
#[inline]
pub fn fbm_noise(px: f32, py: f32) -> f32 {
    let mut amp = 0.56f32;
    let mut freq = 1.0f32;
    let mut sum = 0.0f32;
    let mut norm = 0.0f32;
    for _ in 0..3 {
        sum += value_noise(px * freq, py * freq) * amp;
        norm += amp;
        freq *= 2.07;
        amp *= 0.5;
    }
    if norm > 0.0 { sum / norm } else { 0.5 }
}

/// Искажённые координаты пикселя: `(pixel + warp) / scale`.
#[inline]
fn field_point(gx: i32, gy: i32, scale: f32, warp: f32) -> (f32, f32) {
    let px = gx as f32;
    let py = gy as f32;
    if warp <= 0.0 {
        return (px / scale, py / scale);
    }
    let wx = (fbm_noise(px * 0.013 + 3.1, py * 0.013 + 7.2) - 0.5) * warp;
    let wy = (fbm_noise(px * 0.013 + 11.3, py * 0.013 + 17.5) - 0.5) * warp;
    ((px + wx) / scale, (py + wy) / scale)
}

/// Основной шум поля в глобальном пикселе холста (C3 `sampleNoiseResolved`).
#[inline]
pub fn sample_noise(gx: i32, gy: i32, scale: f32, warp: f32) -> f32 {
    let scale = scale.max(0.0001);
    let (qx, qy) = field_point(gx, gy, scale, warp);
    fbm_noise(qx, qy)
}

/// Случай яркости клетки зерна (C3 `grainCellRandom`).
#[inline]
pub fn cell_random(gx: i32, gy: i32, scale: f32, warp: f32) -> f32 {
    let scale = scale.max(0.0001);
    let (qx, qy) = field_point(gx, gy, scale, warp);
    value_noise(qx + 37.0, qy + 53.0)
}

/// Три канала поля в одном пикселе: `(base, density_noise, cell)`, 0..=1.
#[inline]
pub fn bake_pixel(gx: i32, gy: i32, scale: f32, warp: f32) -> [f32; 3] {
    let base = sample_noise(gx, gy, scale, warp).clamp(0.0, 1.0);
    let dn = sample_noise(gx + 157, gy + 89, scale, warp).clamp(0.0, 1.0);
    let cell = cell_random(gx, gy, scale, warp).clamp(0.0, 1.0);
    [base, dn, cell]
}

/// Упаковать `(base, density_noise, cell)` в два `u32` (Q16, то же округление, что в WGSL).
#[inline]
pub fn pack_grain(base: f32, density_noise: f32, cell: f32) -> [u32; 2] {
    let q = |v: f32| -> u32 { ((v.clamp(0.0, 1.0) * 65535.0 + 0.5) as i64).clamp(0, 65535) as u32 };
    [q(base) | (q(density_noise) << 16), q(cell)]
}

/// Выпечь плитку поля `(tx, ty)` целиком (64×64 пикселей, 2 `u32` на пиксель).
pub fn bake_tile(tx: i32, ty: i32, scale: f32, warp: f32) -> Vec<u32> {
    let mut out = vec![0u32; GRAIN_TILE_WORDS];
    let x0 = tx * GRAIN_TILE;
    let y0 = ty * GRAIN_TILE;
    for ly in 0..GRAIN_TILE {
        for lx in 0..GRAIN_TILE {
            let [b, d, c] = bake_pixel(x0 + lx, y0 + ly, scale, warp);
            let [lo, hi] = pack_grain(b, d, c);
            let o = ((ly * GRAIN_TILE + lx) as usize) * GRAIN_PIXEL_WORDS;
            out[o] = lo;
            out[o + 1] = hi;
        }
    }
    out
}

/// Q16 → f32, как в шейдере (`* (1.0 / 65535.0)`).
#[inline]
pub fn unpack_q(v: u32) -> f32 {
    (v & 65535) as f32 * (1.0 / 65535.0)
}

/// Наложить зерно на покрытие отпечатка (C3 `alphaFromSamplesResolved`).
/// `packed` — два `u32` выпеченного пикселя, `g` — развёрнутые параметры отпечатка.
#[inline]
pub fn apply_grain(alpha: f32, packed: [u32; 2], g: &ResolvedGrain) -> f32 {
    let density = g.density.clamp(0.0, 1.0);
    if density <= 0.0001 {
        return alpha;
    }
    let base = unpack_q(packed[0]);
    let mut noise = base;
    if g.brightness_amount > 0.0001 {
        let cell = unpack_q(packed[1]);
        noise = (noise + (cell - 0.5) * 1.5 * g.brightness_amount).clamp(0.0, 1.0);
    }
    let over = if alpha < 0.5 {
        2.0 * alpha * noise
    } else {
        1.0 - 2.0 * (1.0 - alpha) * (1.0 - noise)
    };
    let blended = alpha + (over - alpha) * density;
    if g.density_amount <= 0.0001 {
        return blended.clamp(0.0, 1.0);
    }
    let dn = unpack_q(packed[0] >> 16);
    let mask = 1.0 - g.density_amount + dn * g.density_amount;
    (blended * mask).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_scale_matches_c3_curve() {
        assert!((ResolvedGrain::scale_of_size(1.0) - 0.7).abs() < 1e-6);
        assert!((ResolvedGrain::scale_of_size(300.0) - 20.7).abs() < 1e-5);
        let s100 = ResolvedGrain::scale_of_size(100.0);
        assert!((s100 - (0.7 + (99.0f32 / 199.0).powf(1.35) * 20.0)).abs() < 1e-6);
        assert_eq!(ResolvedGrain::warp_of_jitter(s100, 0.0), 0.0);
        assert!((ResolvedGrain::warp_of_jitter(s100, 1.0) - s100 * 0.55).abs() < 1e-5);
    }

    #[test]
    fn control_values() {
        let p = 0.25;
        let heading = std::f32::consts::FRAC_PI_2;
        let pen = [0.4, 0.9, 0.75];
        assert_eq!(control_value(GrainControl::Off, p, heading, pen), 1.0);
        assert_eq!(control_value(GrainControl::Pressure, p, heading, pen), 0.25);
        assert!((control_value(GrainControl::Direction, p, heading, pen) - 0.25).abs() < 1e-6);
        assert_eq!(control_value(GrainControl::Tilt, p, heading, pen), 0.4);
        assert!((control_value(GrainControl::Rotation, p, heading, pen) - 0.75).abs() < 1e-6);
    }

    #[test]
    fn resolve_applies_control_and_flow() {
        let g = ProcGrain {
            on: true,
            density: 80.0,
            size: 100.0,
            size_jitter: 50.0,
            density_jitter: 50.0,
            brightness_jitter: 50.0,
            flow_jitter: 50.0,
            control: GrainControl::Pressure,
            brightness_control: GrainControl::Off,
            flow_control: GrainControl::Pressure,
        };
        let r = g.resolve(0.5, 0.0, [0.0; 3], 1.0);
        // плотность 0.8 * 0.5 = 0.4; поток: flowJitter = 0.5 * 0.5 = 0.25; u = 1 → 0.4 * 1.25 = 0.5
        assert!((r.density - 0.5).abs() < 1e-6);
        assert!((r.density_amount - 0.5f32.powf(1.15)).abs() < 1e-6);
        assert!((r.brightness_amount - 0.5f32.powf(1.15)).abs() < 1e-6);
        let r0 = g.resolve(0.5, 0.0, [0.0; 3], 0.0);
        assert!((r0.density - 0.3).abs() < 1e-6);
    }

    #[test]
    fn baked_field_is_deterministic_and_bounded() {
        let a = bake_tile(-2, 3, 4.2, 0.0);
        let b = bake_tile(-2, 3, 4.2, 0.0);
        assert_eq!(a, b);
        assert_eq!(a.len(), GRAIN_TILE_WORDS);
        for px in a.chunks(2) {
            assert_eq!(px[0] >> 16, px[0] >> 16);
            assert!(unpack_q(px[0]) <= 1.0 && unpack_q(px[0] >> 16) <= 1.0 && unpack_q(px[1]) <= 1.0);
        }
        // соседние плитки считают поле по глобальным координатам: пиксель (64, 0) лежит в
        // плитке (1,0) с lx=0, а (63, 0) — в плитке (0,0) с lx=63; формула одна и та же
        let t0 = bake_tile(0, 0, 3.0, 0.0);
        let t1 = bake_tile(1, 0, 3.0, 0.0);
        let [b, d, c] = bake_pixel(64, 0, 3.0, 0.0);
        let [lo, hi] = pack_grain(b, d, c);
        assert_eq!((t1[0], t1[1]), (lo, hi));
        let [b, d, c] = bake_pixel(63, 0, 3.0, 0.0);
        let [lo, hi] = pack_grain(b, d, c);
        assert_eq!((t0[126], t0[127]), (lo, hi));
    }

    #[test]
    fn grain_alpha_matches_c3_formula() {
        let g = ResolvedGrain {
            density: 1.0,
            noise_scale: 2.0,
            warp_amplitude: 0.0,
            density_amount: 0.0,
            brightness_amount: 0.0,
        };
        let [lo, hi] = pack_grain(0.25, 1.0, 0.5);
        let noise = unpack_q(lo);
        for &alpha in &[0.0f32, 0.2, 0.5, 0.9, 1.0] {
            let over = if alpha < 0.5 { 2.0 * alpha * noise } else { 1.0 - 2.0 * (1.0 - alpha) * (1.0 - noise) };
            let want = over.clamp(0.0, 1.0);
            assert!((apply_grain(alpha, [lo, hi], &g) - want).abs() < 2e-6);
        }
        // density = 0 — зерно не трогает покрытие
        let off = ResolvedGrain { density: 0.0, ..g };
        assert_eq!(apply_grain(0.37, [lo, hi], &off), 0.37);
        // разброс плотности: маска = 1 - da + dn*da
        let gd = ResolvedGrain { density: 1.0, density_amount: 0.5, ..g };
        let [lo2, hi2] = pack_grain(0.5, 0.2, 0.5);
        let a = 0.25;
        let over = 2.0 * a * unpack_q(lo2);
        let want = (over * (1.0 - 0.5 + unpack_q(lo2 >> 16) * 0.5)).clamp(0.0, 1.0);
        assert!((apply_grain(a, [lo2, hi2], &gd) - want).abs() < 1e-5);
    }
}