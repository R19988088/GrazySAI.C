//! Замер «крупной кисти» при разном размере плитки: сколько стоит шаг, если плитка 64 или 128.
//! `cargo test --release -p paint-core --test tile_grain_probe -- --ignored --nocapture`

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
    Grain { blot: None, noise: None, texture: None, paper: false, by_min_density: false, blot_flip: false, blot_flip_alpha: true, blot_sharpen: false, tex_flip: false, bristle: None, tip: tip.map(Tip::new) }
}

fn run(size: f32, points: usize) -> (f64, f64, usize, f64) {
    let t_all = Instant::now();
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
    stroke.set_grain(Some(grain(Some(cloud(512)))));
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
    let (add, upd) = (add * 1000.0 / points as f64, upd * 1000.0 / points as f64);
    doc.live_finish(live);
    let total = t_all.elapsed().as_secs_f64() * 1000.0 / points as f64;
    let tiles: usize = 0;
    (add, upd, tiles, total)
}

#[test]
#[ignore = "замер"]
fn tile_grain() {
    eprintln!("TILE = {}", paint_core::tile::TILE);
    for size in [800.0f32, 1500.0, 2500.0] {
        let mut best = f64::MAX;
        let mut best_parts = (0.0, 0.0, 0.0);
        for _ in 0..2 {
            let (add, upd, _, total) = run(size, 40);
            // «шаг» — сумма;次取最优, чтобы шум машины не выдавал себя за разницу
            if add + upd < best {
                best = add + upd;
                best_parts = (add, upd, total);
            }
        }
        eprintln!("size {size:5.0}: шаг {:6.2} ms/точка (add {:6.2}, update {:6.2}, весь {:6.2})", best, best_parts.0, best_parts.1, best_parts.2);
    }
}