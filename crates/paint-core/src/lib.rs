//! Ядро редактора: пиксели, плитки, слои, наложение, кисть, штрих, документ.
//! От интерфейса и планшета не зависит — всё проверяется тестами и рендером в файл.

pub mod adjust;
mod adjust_fast;
mod adjust_fx;
mod adjust_simd;
pub mod anim;
pub mod color;
pub mod colorize;
pub mod curve;
pub mod curves;
pub mod dynamics;
pub mod dual;
pub mod blend;
pub mod brush;
pub mod canvas_ops;
pub mod canvas_paper;
pub mod dab;
pub mod document;
pub mod enclose_fill;
pub mod effects;
pub mod filters;
pub mod grain;
pub mod gridwarp;
pub mod io;
pub mod layer;
pub mod mix;
pub mod history_disk;
pub mod history_pack;
pub mod paper;
pub mod par;
pub mod pattern;
pub mod pixel;
pub mod prof;
pub mod puppet;
pub mod resample;
pub mod scatter;
pub mod selection;
pub mod stabilizer;
pub mod stroke;
pub mod style;
pub mod tile;
pub mod tip_gpu;
pub mod vector;
pub mod vectorize;
pub mod wetedge;

pub use blend::BlendMode;
pub use adjust_fx::chromatic_apply;
pub use adjust_fx::details_apply;
pub use adjust_fx::{details_build_field, details_build_luma, details_combine_tile, details_field_from_luma};
pub use brush::BrushParams;
pub use document::{Change, Document, LiveStroke, StepInfo, StepKind};
pub use layer::Layer;
pub use pattern::ColorPattern;
pub use stabilizer::Stabilizer;
pub use stroke::{InputPoint, Mirror, Radial, Stamp, Stroke, Tip};

/// Число потоков для параллельного счёта (ядра машины). Запоминается при первом вызове:
/// `available_parallelism` в Linux читает cgroup при каждом вызове — это десятки микросекунд,
/// а горячие места (каждое движение пера) спрашивают его постоянно.
pub fn threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        // PAINT_THREADS — только для замеров: сравнить счёт в одном потоке с многопоточным.
        if let Some(n) = std::env::var("PAINT_THREADS").ok().and_then(|v| v.parse::<usize>().ok()) {
            if n >= 1 {
                return n;
            }
        }
        std::thread::available_parallelism().map_or(4, |n| n.get())
    })
}

/// Подробный разбор горячих путей в stderr (`PAINT_STROKE_DEBUG=1`). Только для замеров.
pub fn debug_timing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PAINT_STROKE_DEBUG").is_some())
}
