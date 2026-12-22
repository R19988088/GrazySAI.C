//! Замер путей смешивающей кисти с картинкой-кончиком (облако): SAI, Акварель (blur),
//! «Размытие» (blur_only), «小p» (Xiaop) — с влажным краем и без.
//! `cargo test --release -p paint-core --test mix_blur_probe -- --ignored --nocapture`
//! Подробный разбор этапов: добавить `PAINT_STROKE_PROF=1`.

use paint_core::mix::{MixMode, MixParams};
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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    PlainMix,
    MixWet,
    Water,
    WaterWet,
    BlurOnly,
    Xiaop,
    XiaopBlur,
    WetOnly,
}

fn params(size: f32, kind: Kind) -> BrushParams {
    let mut p = BrushParams::default();
    p.size = size;
    p.spacing = 0.07;
    p.density = 1.0;
    p.hardness = 1.0;
    p.density_by_pressure = true;
    p.size_by_pressure = true;
    if matches!(kind, Kind::MixWet | Kind::Water | Kind::WaterWet | Kind::Xiaop | Kind::XiaopBlur | Kind::WetOnly) {
        let mut w = paint_core::wetedge::WetEdge::default();
        w.width = 3.82;
        w.strength = 0.31;
        w.darken = 0.07;
        w.saturation = 0.18;
        p.wet = Some(w);
    }
    match kind {
        Kind::PlainMix => p.mix = Some(MixParams::new(0.36, 0.0, 0.0)),
        Kind::MixWet => p.mix = Some(MixParams::new(0.36, 0.0, 0.0)),
        Kind::Water => p.mix = Some(MixParams { blur: true, ..MixParams::new(0.36, 0.0, 0.0) }),
        Kind::WaterWet => p.mix = Some(MixParams { blur: true, ..MixParams::new(0.36, 0.0, 0.0) }),
        Kind::BlurOnly => p.mix = Some(MixParams { blur: true, blur_only: true, ..MixParams::new(0.0, 0.0, 0.5) }),
        Kind::Xiaop => p.mix = Some(MixParams { mode: MixMode::Xiaop, ..MixParams::new(0.36, 0.0, 0.0) }),
        Kind::XiaopBlur => p.mix = Some(MixParams { mode: MixMode::Xiaop, blur: true, ..MixParams::new(0.36, 0.0, 0.0) }),
        Kind::WetOnly => {}
    }
    p
}

fn run(size: f32, kind: Kind, points: usize) -> (f64, f64, Vec<u64>) {
    let mut doc = Document::new(3000, 1400);
    let p = params(size, kind);
    let tip = cloud(512);
    let mut stroke = Stroke::new(p);
    stroke.set_grain(Some(grain(Some(tip))));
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
    let t2 = Instant::now();
    doc.live_finish(live);
    upd += t2.elapsed().as_secs_f64();
    let mut sum = vec![0u64; 4];
    for t in doc.layer(&[0]).map(|l| &l.pixels.tiles).into_iter().flatten().map(|(_, t)| t) {
        for px in t.0.iter() {
            for c in 0..4 {
                sum[c] = sum[c].wrapping_add(px[c] as u64);
            }
        }
    }
    (add * 1000.0 / points as f64, upd * 1000.0 / points as f64, sum)
}

#[test]
#[ignore = "замер"]
fn mix_blur_probe() {
    let kinds = [
        (Kind::PlainMix, "смеш"),
        (Kind::MixWet, "смеш+влажн"),
        (Kind::Water, "акварель"),
        (Kind::WaterWet, "акварель+влажн"),
        (Kind::BlurOnly, "размытие"),
        (Kind::Xiaop, "小p"),
        (Kind::XiaopBlur, "小p+blur"),
        (Kind::WetOnly, "влажн"),
    ];
    for size in [300.0f32, 800.0, 2500.0] {
        for (kind, name) in kinds {
            let prof = std::env::var_os("PAINT_STROKE_PROF").is_some();
            if prof {
                paint_core::prof::reset();
            }
            let (add, upd, _) = run(size, kind, 40);
            let mut extra = String::new();
            if prof {
                let ms = paint_core::prof::ms();
                let names = paint_core::prof::NAMES;
                let mut parts = Vec::new();
                for (i, v) in ms.iter().enumerate() {
                    if *v > 0.01 {
                        parts.push(format!("{} {:.1}", names[i], v));
                    }
                }
                extra = format!(" | {}", parts.join(", "));
            }
            println!("{name:16} size {size:5.0}: add {add:6.2} ms, update {upd:6.2} ms, шаг {:.2} ms{extra}", add + upd);
        }
    }
}