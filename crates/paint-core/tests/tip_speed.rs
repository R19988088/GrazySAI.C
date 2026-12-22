//! Замер штриха с отпечатком-картинкой (笔尖): цена `add_point` и `live_update`.
//! `cargo test --release -p paint-core --test tip_speed -- --ignored --nocapture`

use paint_core::stroke::{Grain, Tip};
use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stamp, Stroke};
use std::sync::Arc;
use std::time::Instant;

/// Крупный «звезда» 256×256: у края много нулей, в центре — краска. Форма важна: у неё
/// нет плоской середины, поэтому покрытие считается на каждом пикселе, как у настоящих tips.
fn star(size: usize) -> Arc<Stamp> {
    let mut alpha = vec![0u8; size * size];
    let c = (size as f32 - 1.0) * 0.5;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let r = (dx * dx + dy * dy).sqrt() / c;
            let a = (1.0 - r).clamp(0.0, 1.0);
            let spoke = (dx.atan2(dy) * 5.0).cos().abs().powf(0.35);
            alpha[y * size + x] = (a * spoke * 255.0 + 0.5) as u8;
        }
    }
    Arc::new(Stamp::new(size, size, alpha, None))
}

fn grain(stamp: Arc<Stamp>) -> Grain {
    Grain {
        blot: None,
        texture: None,
        paper: false,
        by_min_density: false,
        noise: None,
        blot_flip: false,
        blot_flip_alpha: true,
        blot_sharpen: false,
        tex_flip: false,
        bristle: None,
        tip: Some(Tip::new(stamp)),
    }
}

fn params(size: f32) -> BrushParams {
    let mut p = BrushParams::default();
    p.size = size;
    p.spacing = 0.1;
    p.density = 1.0;
    p.density_by_pressure = false;
    p.size_by_pressure = false;
    p
}

fn mixing_params(size: f32) -> BrushParams {
    let mut p = params(size);
    p.mix = Some(paint_core::mix::MixParams::new(0.0, 0.0, 0.5));
    p
}

fn run(size: f32, points: usize, mix: bool) -> (f64, f64, f64) {
    let stamp = star(256);
    let mut doc = Document::new(2048, 1024);
    let mut stroke = Stroke::new(if mix { mixing_params(size) } else { params(size) });
    stroke.set_grain(Some(grain(stamp)));
    let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
    let mut add = 0.0;
    let mut upd = 0.0;
    let mut worst: f64 = 0.0;
    for i in 0..points {
        let t = i as f32 / (points - 1) as f32;
        let p = InputPoint { x: 40.0 + t * 1960.0, y: 512.0 + (t * 9.0).sin() * 220.0, pressure: 1.0 };
        let t0 = Instant::now();
        live.stroke.add_point(p);
        let a = t0.elapsed().as_secs_f64();
        let t1 = Instant::now();
        let _ = doc.live_update(&mut live);
        let u = t1.elapsed().as_secs_f64();
        add += a;
        upd += u;
        worst = worst.max(a + u);
    }
    doc.live_finish(live);
    (add * 1000.0 / points as f64, upd * 1000.0 / points as f64, worst * 1000.0)
}

#[test]
#[ignore = "замер"]
fn tip_stroke_speed() {
    for size in [80.0f32, 200.0, 400.0, 800.0] {
        let (add, upd, worst) = run(size, 120, false);
        eprintln!("笔尖 {size}: add {add:.2} ms, update {upd:.2} ms, worst {worst:.2} ms");
        let (add, upd, worst) = run(size, 120, true);
        eprintln!("笔尖+混色 {size}: add {add:.2} ms, update {upd:.2} ms, worst {worst:.2} ms");
    }
}
