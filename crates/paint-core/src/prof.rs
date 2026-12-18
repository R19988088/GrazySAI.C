//! Счётчики времени по этапам горячего цикла (для замеров, `PAINT_STROKE_PROF=1`).
//! По умолчанию выключены: один раз проверяется переменная среды, дальше — чтение флага.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;

pub const TOTAL: usize = 0;
pub const SAMPLE: usize = 1;
pub const LAY: usize = 2;
pub const PIGMENT: usize = 3;
pub const PREVIEW: usize = 4;
pub const RESTORE: usize = 5;
pub const BLUR: usize = 6;
pub const FINISH: usize = 7;
pub const COV: usize = 8;
pub const OTHER: usize = 9;
pub const N: usize = 10;

pub const NAMES: [&str; N] = ["mix total", "avg sample", "lay", "pigment save", "wet preview", "pigment restore", "water blur", "wet finish", "cov queue", "unaccounted"];

static STAGES: [AtomicU64; N] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static CALLS: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PAINT_STROKE_PROF").is_some())
}

#[inline]
pub fn add(stage: usize, ns: u64) {
    if on() {
        STAGES[stage].fetch_add(ns, Relaxed);
    }
}

pub fn reset() {
    for s in &STAGES {
        s.store(0, Relaxed);
    }
    CALLS.store(0, Relaxed);
}

/// Вызовы `paint_mixed` (для «на точку/вызов»).
pub fn bump_calls() {
    if on() {
        CALLS.fetch_add(1, Relaxed);
    }
}

pub fn calls() -> u64 {
    CALLS.load(Relaxed)
}

/// Миллисекунды по этапам.
pub fn ms() -> [f64; N] {
    let mut out = [0.0; N];
    for (i, s) in STAGES.iter().enumerate() {
        out[i] = s.load(Relaxed) as f64 / 1e6;
    }
    out
}

/// `T` меряет время жизни и на выходе прибавляет его к этапу.
pub struct T {
    stage: usize,
    t0: std::time::Instant,
}

impl T {
    #[inline]
    pub fn new(stage: usize) -> Self {
        T { stage, t0: std::time::Instant::now() }
    }
}

impl Drop for T {
    #[inline]
    fn drop(&mut self) {
        if on() {
            STAGES[self.stage].fetch_add(self.t0.elapsed().as_nanos() as u64, Relaxed);
        }
    }
}