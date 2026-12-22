//! Замер путей отпечатка-картинки: обычная краска, цветной кончик, смешивание, влажный край.
//! `cargo test --release -p paint-core --test tip_paths_probe -- --ignored --nocapture`

use paint_core::stroke::{Grain, Stamp, Tip};
use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};
use std::sync::Arc;
use std::time::Instant;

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

/// Цветной отпечаток: цвет точки зависит от её места в картинке.
fn star_color(size: usize) -> Arc<Stamp> {
    let base = star(size);
    let mut color = Vec::with_capacity(size * size);
    for y in 0..size {
        for x in 0..size {
            color.push([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8]);
        }
    }
    Arc::new(Stamp::new(size, size, base.alpha.clone(), Some(color)))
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

fn params(size: f32, spacing: f32) -> BrushParams {
    let mut p = BrushParams::default();
    p.size = size;
    p.spacing = spacing;
    p.density = 1.0;
    p.density_by_pressure = false;
    p.size_by_pressure = false;
    p
}

#[derive(Clone, Copy, PartialEq)]
enum Path {
    Plain,
    ColorTip,
    Mix,
    Wet,
    MixWet,
}

fn run(size: f32, spacing: f32, path: Path, points: usize) -> (f64, f64, f64, f64) {
    let mut doc = Document::new(2000, 1200);
    let stamp = if path == Path::ColorTip { star_color(256) } else { star(256) };
    let mut p = params(size, spacing);
    match path {
        Path::Mix => p.mix = Some(paint_core::mix::MixParams::new(0.0, 0.0, 0.5)),
        Path::Wet => p.wet = Some(paint_core::wetedge::WetEdge::default()),
        Path::MixWet => {
            p.mix = Some(paint_core::mix::MixParams::new(0.0, 0.0, 0.5));
            p.wet = Some(paint_core::wetedge::WetEdge::default());
        }
        _ => {}
    }
    let mut stroke = Stroke::new(p);
    stroke.set_grain(Some(grain(stamp)));
    let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
    let mut add = 0.0;
    let mut upd = 0.0;
    let mut worst: f64 = 0.0;
    for i in 0..points {
        let t = i as f32 / (points - 1) as f32;
        let pt = InputPoint { x: 60.0 + t * 1880.0, y: 600.0 + (t * 9.0).sin() * 260.0, pressure: 1.0 };
        let t0 = Instant::now();
        live.stroke.add_point(pt);
        let a = t0.elapsed().as_secs_f64();
        let t1 = Instant::now();
        let _ = doc.live_update(&mut live);
        let u = t1.elapsed().as_secs_f64();
        add += a;
        upd += u;
        worst = worst.max(a + u);
    }
    let t2 = Instant::now();
    doc.live_finish(live);
    let fin = t2.elapsed().as_secs_f64();
    (add * 1000.0 / points as f64, upd * 1000.0 / points as f64, worst * 1000.0, fin * 1000.0)
}

/// Один отпечаток на чистом холсте: цена выборки без насыщения.
#[test]
#[ignore = "замер"]
fn one_dab() {
    // круглые кисти для сравнения
    for size in [400.0f32, 800.0] {
        for hardness in [1.0f32, 0.0] {
            let mut doc = Document::new(2000, 1200);
            let mut p = params(size, 0.08);
            p.hardness = hardness;
            let mut stroke = Stroke::new(p);
            stroke.set_grain(None);
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            let t = Instant::now();
            live.stroke.add_point(InputPoint { x: 200.0, y: 600.0, pressure: 1.0 });
            let add = t.elapsed().as_secs_f64() * 1000.0;
            let t = Instant::now();
            let _ = doc.live_update(&mut live);
            let upd = t.elapsed().as_secs_f64() * 1000.0;
            eprintln!("круг {size} hardness {hardness}: один add {add:.2} ms, update {upd:.2} ms");
        }
    }
    for size in [200.0f32, 400.0, 800.0] {
        for n in [1, 2, 4, 8, 16] {
            let mut doc = Document::new(2000, 1200);
            let mut p = params(size, 0.08);
            p.size_by_pressure = false;
            let mut stroke = Stroke::new(p);
            stroke.set_grain(Some(grain(star(512))));
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            let t = Instant::now();
            for i in 0..n {
                live.stroke.add_point(InputPoint { x: 200.0 + i as f32 * 1.0, y: 600.0, pressure: 1.0 });
            }
            let add = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
            eprintln!("один отпечаток {size}, n={n}: {add:.2} ms/точка");
        }
    }
}

/// Сравнение с круглой кистью того же размера (мягкой и жёсткой).
#[test]
#[ignore = "замер"]
fn sai_vs_tip() {
    for size in [400.0f32, 800.0] {
        for hardness in [1.0f32, 0.0] {
            let mut doc = Document::new(2000, 1200);
            let mut p = params(size, 0.08);
            p.hardness = hardness;
            let mut stroke = Stroke::new(p);
            stroke.set_grain(None);
            let mut live = LiveStroke::new(vec![0], stroke, [30, 60, 200]);
            let t = Instant::now();
            let n = 8;
            for i in 0..n {
                live.stroke.add_point(InputPoint { x: 200.0 + i as f32 * 0.5, y: 600.0, pressure: 1.0 });
            }
            let add = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
            let t = Instant::now();
            let _ = doc.live_update(&mut live);
            let upd = t.elapsed().as_secs_f64() * 1000.0;
            eprintln!("круг size {size} hardness {hardness}: add {add:.2} ms/точка, update {upd:.2} ms");
        }
    }
}

#[test]
#[ignore = "замер"]
fn paths_speed() {
    // PAINT_PROBE="800,0.08,3" — только один случай: размер, шаг, номер пути (0..4).
    let only: Option<(f32, f32, usize)> = std::env::var("PAINT_PROBE").ok().and_then(|v| {
        let p: Vec<&str> = v.split(',').collect();
        Some((p.first()?.parse().ok()?, p.get(1)?.parse().ok()?, p.get(2)?.parse().ok()?))
    });
    for size in [200.0f32, 400.0, 800.0] {
        for spacing in [0.08f32, 0.03] {
            for path in [Path::Plain, Path::ColorTip, Path::Mix, Path::Wet, Path::MixWet] {
                if let Some((s, sp, pi)) = only {
                    if (size - s).abs() > 0.5 || (spacing - sp).abs() > 1e-6 || path as usize != pi {
                        continue;
                    }
                }
                let (add, upd, worst, fin) = run(size, spacing, path, 100);
                eprintln!(
                    "{} size {size} spacing {spacing}: add {add:.2} ms, update {upd:.2} ms, worst {worst:.2} ms, finish {fin:.2} ms",
                    match path {
                        Path::Plain => "краска",
                        Path::ColorTip => "цветной",
                        Path::Mix => "смешивание",
                        Path::Wet => "влажный",
                        Path::MixWet => "смеш+влажн",
                    }
                );
            }
        }
    }
}