//! Быстрый путь для отпечатков-картинок (笔尖) на видеокарте.
//!
//! `paint-core` остаётся чистым CPU-кодом: он лишь собирает плитки и отдаёт их
//! зарегистрированному ускорителю (`TipGpu`). Если ускорителя нет или он вернул `false`,
//! работает прежний путь на процессоре — он остаётся запасным и эталонным.
//!
//! Ускоритель обязан менять `jobs` только при успехе: при `false` плитки остаются ровно
//! такими, какими были, и вызывающий продолжает счёт на CPU.

use crate::pixel::Px;
use crate::selection::Selection;
use crate::stroke::Stamp;
use crate::tile::{Key, Tile};
use std::sync::{Arc, Mutex};

/// Один отпечаток-картинка, подготовленный для видеокарты.
#[derive(Clone)]
pub struct TipDab {
    pub stamp: Arc<Stamp>,
    pub x: f32,
    pub y: f32,
    /// Половина ширины кисти в точках холста.
    pub r: f32,
    pub cos: f32,
    pub sin: f32,
    /// Сжатие поперёк направления (у отпечатка).
    pub ratio: f32,
    /// Непрозрачность обычного штриха (`Placed::opacity`).
    pub opacity: f32,
    /// Потолок покрытия (`Placed::cap`, 1/32768).
    pub cap: u32,
    /// Плотность отпечатка смешивающей кисти. Не используется: непрозрачность уже решена
    /// по шагу и диаметру в `opacity`; поле оставлено ради раскладки буфера ускорителя.
    pub density: f32,
    /// Прямоугольник отпечатка на холсте, включительно.
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

/// Плитка покрытия обычного (несмешивающего) штриха.
pub struct MaskJob {
    pub key: Key,
    /// Старое покрытие; после успеха — новое.
    pub tile: Option<Tile<u16>>,
    /// Номера отпечатков из общего списка, в порядке наложения.
    pub dabs: Vec<usize>,
    /// Был ли хотя бы один пиксель с ненулевым вкладом.
    pub hit: bool,
}

/// Плитка смешивающего штриха: пиксели слоя и карта потолка плотности.
pub struct LayJob {
    pub key: Key,
    /// Старые пиксели; после успеха — новые.
    pub pixels: Option<Tile<Px>>,
    /// Не используется: раньше — карта потолка плотности; оставлено ради ABI ускорителя.
    pub cov: Option<Tile<u16>>,
    pub dabs: Vec<usize>,
    pub hit: bool,
}

/// Ускоритель отпечатков-картинок. Реализация — `paint-app::gpu_tip` (wgpu).
pub trait TipGpu: Send + Sync {
    /// Наложить отпечатки в покрытие. `false` — не смог, нужен путь на CPU.
    fn mask(&self, dabs: &[TipDab], jobs: &mut [MaskJob]) -> bool;
    /// Наложить отпечатки смешивающей кисти в пиксели слоя.
    fn lay(&self, dabs: &[TipDab], jobs: &mut [LayJob], paint: [f64; 4], preserve: bool, sel: &Selection) -> bool;
}

static ACCEL: Mutex<Option<Arc<dyn TipGpu>>> = Mutex::new(None);

/// Поставить ускоритель (один раз при запуске). `None` — выключить.
pub fn set(accel: Option<Arc<dyn TipGpu>>) {
    *ACCEL.lock().unwrap_or_else(|e| e.into_inner()) = accel;
}

pub fn get() -> Option<Arc<dyn TipGpu>> {
    ACCEL.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Включён ли GPU-путь для этого отпечатка: только чистая картинка без текстуры/пятна,
/// без собственных цветов и без маски формы. Всё остальное считает CPU.
pub fn pure_tip(stamp: &Stamp, grain: Option<&crate::stroke::Grain>, has_mask: bool) -> bool {
    if stamp.color.is_some() || has_mask {
        return false;
    }
    match grain {
        None => true,
        Some(g) => g.blot.is_none() && g.texture.is_none() && g.bristle.is_none(),
    }
}
