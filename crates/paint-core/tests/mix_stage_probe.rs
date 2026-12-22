//! Разбивка времени `paint_mixed` по этапам для большой кисти-картинки с влажным краем и смешиванием.
//! `$env:PAINT_STROKE_PROF="1"; cargo test --release -p paint-core --test mix_stage_probe -- --ignored --nocapture`

use paint_core::stroke::{Grain, Stamp, Tip};
use paint_core::{prof, BrushParams, Document, InputPoint, LiveStroke, Stroke};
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

/// Возвращает суммарное время обновлений (мс) на одну точку.
fn run(size: f32, points: usize, wet: bool, mix: bool) -> f64 {
    let mut doc = Document::new(3000, 1400);
    let mut p = BrushParams::default();
    p.size = size;
    p.spacing = 0.07;
    p.density = 1.0;
    p.hardness = 1.0;
    p.density_by_pressure = true;
    p.size_by_pressure = true;
    if wet {
        let mut w = paint_core::wetedge::WetEdge::default();
        w.width = 3.82;
        w.strength = 0.31;
        w.darken = 0.07;
        w.saturation = 0.18;
        p.wet = Some(w);
    }
    if mix {
        p.mix = Some(paint_core::mix::MixParams::new(0.36, 0.0, 0.0));
    }
    let mut stroke = Stroke::new(p);
    stroke.set_grain(Some(grain(Some(cloud(512)))));
    let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
    let mut upd = 0.0;
    for i in 0..points {
        let t = i as f32 / (points - 1) as f32;
        let pt = InputPoint { x: 250.0 + t * 2400.0, y: 700.0 + (t * 6.0).sin() * 160.0, pressure: 1.0 };
        live.stroke.add_points(&[pt]);
        let t1 = Instant::now();
        let _ = doc.live_update(&mut live);
        upd += t1.elapsed().as_secs_f64();
    }
    prof::reset();
    let tf = Instant::now();
    doc.live_finish(live);
    let fin = tf.elapsed().as_secs_f64();
    upd * 1000.0 / points as f64 + fin * 1000.0 / points as f64
}

#[test]
#[ignore = "замер"]
fn mix_stage() {
    let prof_on = prof::on();
    for (wet, mix, label) in [(false, true, "только смешивание"), (true, true, "смешивание + влажный край"), (true, false, "только влажный край")] {
        for size in [800.0f32, 1500.0, 2500.0] {
            // прогрев один раз, потом меряем со счётчиками
            let _ = run(size, 8, wet, mix);
            prof::reset();
            let mut best = f64::MAX;
            let mut best_ms = [0.0; prof::N];
            let mut best_calls = 0u64;
            for _ in 0..3 {
                let mut doc = Document::new(3000, 1400);
                let mut p = BrushParams::default();
                p.size = size;
                p.spacing = 0.07;
                p.density = 1.0;
                p.hardness = 1.0;
                p.density_by_pressure = true;
                p.size_by_pressure = true;
                if wet {
                    let mut w = paint_core::wetedge::WetEdge::default();
                    w.width = 3.82;
                    w.strength = 0.31;
                    w.darken = 0.07;
                    w.saturation = 0.18;
                    p.wet = Some(w);
                }
                if mix {
                    p.mix = Some(paint_core::mix::MixParams::new(0.36, 0.0, 0.0));
                }
                let mut stroke = Stroke::new(p);
                stroke.set_grain(Some(grain(Some(cloud(512)))));
                let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
                let points = 30usize;
                let mut upd = 0.0;
                prof::reset();
                if prof_on {
                    // счётчики накопительные — сбрасываем на каждом прогоне
                }
                for i in 0..points {
                    let t = i as f32 / (points - 1) as f32;
                    let pt = InputPoint { x: 250.0 + t * 2400.0, y: 700.0 + (t * 6.0).sin() * 160.0, pressure: 1.0 };
                    live.stroke.add_points(&[pt]);
                    let t1 = Instant::now();
                    let _ = doc.live_update(&mut live);
                    upd += t1.elapsed().as_secs_f64();
                }
                let tf = Instant::now();
                doc.live_finish(live);
                upd += tf.elapsed().as_secs_f64();
                let per = upd * 1000.0 / points as f64;
                let ms = prof::ms();
                if per < best {
                    best = per;
                    best_ms = ms;
                    best_calls = prof::calls();
                }
            }
            let calls = best_calls.max(1) as f64;
            eprintln!("[{label}] size {size:5.0}: {best:6.2} ms/точка (вызовов paint_mixed {})", best_calls);
            let mut parts = String::new();
            for i in 1..prof::N {
                parts.push_str(&format!("  {} {:.2}", prof::NAMES[i], best_ms[i] / calls));
            }
            eprintln!("   на вызов (мс): total {:.2} |{}", best_ms[0] / calls, parts);
            // итог прогона в мс
            let _ = run(size, 4, wet, mix);
        }
    }
}