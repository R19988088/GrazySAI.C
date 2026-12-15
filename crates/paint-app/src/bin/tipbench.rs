//! Замер «смешивающей кисти с картинкой-кончиком» без окна: один и тот же штрих на CPU и на
//! видеокарте. GPU-путь — тот же `paint-core` + зарегистрированный ускоритель `gpu_tip`.
//!
//! `cargo run --release -p paint-app --bin tipbench`

#[path = "../gpu_device.rs"]
mod gpu_device;
#[path = "../gpu_tip.rs"]
mod gpu_tip;

use paint_core::stroke::{Grain, Stamp, Tip};
use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};
use std::sync::Arc;
use std::time::Instant;

fn cloud(size: usize) -> Arc<Stamp> {
    let mut alpha = vec![0u8; size * size];
    let c = (size as f32 - 1.0) * 0.5;
    let mut seed = 0x1234_5678u32;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let r = (dx * dx + dy * dy).sqrt() / c;
            let th = dy.atan2(dx);
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = ((seed >> 16) & 0xff) as f32 / 255.0;
            let edge = 0.78 + 0.16 * (th * 7.0).sin() * (th * 3.0).cos() + 0.06 * n;
            let a = ((edge - r) * 3.2).clamp(0.0, 1.0);
            alpha[y * size + x] = (a * 255.0 + 0.5) as u8;
        }
    }
    Arc::new(Stamp::new(size, size, alpha, None))
}

fn grain(tip: Option<Arc<Stamp>>) -> Grain {
    Grain { blot: None, texture: None, paper: false, by_min_density: false, blot_flip: false, tex_flip: false, bristle: None, tip: tip.map(Tip::new) }
}

/// Штрих как в `tile_grain_probe`: та же кисть, те же точки, тот же кончик.
fn run(size: f32, points: usize, tip: &Arc<Stamp>) -> (f64, f64, [u64; 4]) {
    let mut doc = Document::new(3000, 1400);
    let mut p = BrushParams::default();
    p.size = size;
    p.spacing = 0.07;
    p.density = 1.0;
    p.hardness = 1.0;
    p.density_by_pressure = true;
    p.size_by_pressure = true;
    let mut w = paint_core::wetedge::WetEdge::default();
    w.width = 3.82;
    w.strength = 0.31;
    w.darken = 0.07;
    w.saturation = 0.18;
    p.wet = Some(w);
    p.mix = Some(paint_core::mix::MixParams::new(0.36, 0.0, 0.0));
    let mut stroke = Stroke::new(p);
    stroke.set_grain(Some(grain(Some(tip.clone()))));
    let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
    let (mut add, mut upd) = (0.0, 0.0);
    for i in 0..points {
        let t = i as f32 / (points - 1) as f32;
        let pt = InputPoint { x: 250.0 + t * 2400.0, y: 700.0 + (t * 6.0).sin() * 160.0, pressure: 1.0 };
        let t0 = Instant::now();
        live.stroke.add_points(&[pt]);
        add += t0.elapsed().as_secs_f64();
        let t1 = Instant::now();
        let _ = doc.live_update(&mut live);
        upd += t1.elapsed().as_secs_f64();
    }
    doc.live_finish(live);
    // контрольная сумма рисунка (не зависит от порядка обхода плиток): GPU обязан дать то же
    // самое, что и CPU, с точностью до младших бит округления
    let mut sum = [0u64; 4];
    for t in doc.layer(&[0]).map(|l| &l.pixels.tiles).into_iter().flatten().map(|(_, t)| t) {
        for px in t.0.iter() {
            for c in 0..4 {
                sum[c] = sum[c].wrapping_add(px[c] as u64);
            }
        }
    }
    let (add, upd, _) = (add, upd, sum);
    (add * 1000.0 / points as f64, upd * 1000.0 / points as f64, sum)
}

fn main() {
    // видеокарта: то же устройство, что и у приложения (без окна)
    if let Some((device, queue)) = gpu_device::device() {
        gpu_tip::set_current(&device, &queue);
    }
    let gpu = paint_core::tip_gpu::get().is_some();
    println!("ускоритель: {}", if gpu { "видеокарта" } else { "нет (только CPU)" });
    if gpu {
        println!("внимание: смешивающий путь ходит на видеокарту только при PAINT_TIP_MIX_GPU=1; \
                  иначе колонка GPU — это тот же CPU");
    }
    let tip = cloud(512);
    for size in [800.0f32, 1500.0, 2500.0] {
        // сначала видеокарта, затем CPU на том же штрихе — так шум машины виден сразу
        let (a1, u1, s1) = run(size, 40, &tip);
        paint_core::tip_gpu::set(None);
        let (a2, u2, s2) = run(size, 40, &tip);
        if let Some((device, queue)) = gpu_device::device() {
            gpu_tip::set_current(&device, &queue);
        }
        let diff = s1.iter().zip(s2.iter()).map(|(a, b)| (*a as i128 - *b as i128).unsigned_abs()).max().unwrap_or(0);
        let total: u64 = s2.iter().map(|v| *v).sum();
        let rel = if total > 0 { diff as f64 / total as f64 } else { 0.0 };
        let same = if !gpu {
            "—".to_string()
        } else if rel < 1e-6 {
            format!("пиксели совпали (сумма {rel:.2e})")
        } else {
            format!("ПИКСЕЛИ РАЗОШЛИСЬ (сумма {rel:.2e})")
        };
        println!(
            "size {size:5.0}: GPU {:6.2} ms/точка (add {:5.2}, update {:6.2}) | CPU {:6.2} ms/точка (add {:5.2}, update {:6.2}) | {same}",
            a1 + u1, a1, u1, a2 + u2, a2, u2
        );
    }
}