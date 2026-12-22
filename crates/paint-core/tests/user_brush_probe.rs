//! Замер настоящей кисти пользователя: отпечаток-картинка «облако» + влажный край + смешивание
//! (Water, size 300, spacing 0.07, density 1, hardness 1, blending 0.36, wet width 3.82 /
//! strength 0.31). Разбираем, какая часть шага уходит в `add_points`, а какая — в `live_update`.
//! `cargo test --release -p paint-core --test user_brush_probe -- --ignored --nocapture`

use paint_core::stroke::{Grain, Stamp, Tip};
use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};
use std::sync::Arc;
use std::time::Instant;

/// Мягкое облако с рваным краем — как «облако» из набора кистей.
fn cloud(size: usize) -> Arc<Stamp> {
    let mut alpha = vec![0u8; size * size];
    let c = (size as f32 - 1.0) * 0.5;
    let mut seed = 0x1234_5678u32;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let r = (dx * dx + dy * dy).sqrt() / c;
            // рваный край: угол даёт «клочья», как у облака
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

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Full,
    WetOnly,
    MixOnly,
    TipOnly,
    RoundFull,
}

fn user_params(size: f32) -> BrushParams {
    let mut p = BrushParams::default();
    p.size = size;
    p.spacing = 0.07;
    p.density = 1.0;
    p.hardness = 1.0;
    p.density_by_pressure = true;
    p.size_by_pressure = true;
    p
}

fn run(size: f32, kind: Kind, points: usize) -> (f64, f64) {
    let mut doc = Document::new(2400, 1200);
    let mut p = user_params(size);
    let tip = if kind == Kind::RoundFull { None } else { Some(cloud(512)) };
    if matches!(kind, Kind::Full | Kind::WetOnly | Kind::RoundFull) {
        let mut w = paint_core::wetedge::WetEdge::default();
        w.width = 3.82;
        w.strength = 0.31;
        w.darken = 0.07;
        w.saturation = 0.18;
        p.wet = Some(w);
    }
    if matches!(kind, Kind::Full | Kind::MixOnly | Kind::RoundFull) {
        p.mix = Some(paint_core::mix::MixParams::new(0.36, 0.0, 0.0));
    }
    let mut stroke = Stroke::new(p);
    stroke.set_grain(Some(grain(tip)));
    let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
    let (mut add, mut upd) = (0.0, 0.0);
    for i in 0..points {
        let t = i as f32 / (points - 1) as f32;
        let pt = InputPoint { x: 200.0 + t * 2000.0, y: 600.0 + (t * 6.0).sin() * 180.0, pressure: 1.0 };
        let t0 = Instant::now();
        live.stroke.add_points(&[pt]);
        add += t0.elapsed().as_secs_f64();
        let t1 = Instant::now();
        let _ = doc.live_update(&mut live);
        upd += t1.elapsed().as_secs_f64();
    }
    doc.live_finish(live);
    (add * 1000.0 / points as f64, upd * 1000.0 / points as f64)
}

#[test]
#[ignore = "замер"]
fn user_brush() {
    for size in [300.0f32, 800.0] {
        for kind in [Kind::Full, Kind::WetOnly, Kind::MixOnly, Kind::TipOnly, Kind::RoundFull] {
            let (add, upd) = run(size, kind, 60);
            let name = match kind {
                Kind::Full => "облако+влажн+смеш",
                Kind::WetOnly => "облако+влажн",
                Kind::MixOnly => "облако+смеш",
                Kind::TipOnly => "облако",
                Kind::RoundFull => "круг+влажн+смеш",
            };
            eprintln!("{name:22} size {size:5.0}: add {add:6.2} ms/точка, update {upd:6.2} ms/точка, шаг {:.2} ms", add + upd);
        }
    }
}