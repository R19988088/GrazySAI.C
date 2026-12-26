//! Замер скорости штриха с «渗化» (blot) и без неё: круглый отпечаток и отпечаток-картинка.
//! `cargo test --release -p paint-core --test blot_speed -- --ignored --nocapture`

use paint_core::paper::PaperTexture;
use paint_core::stroke::{Grain, Stamp, Tip};
use paint_core::{BrushParams, InputPoint, Stroke};
use std::sync::Arc;
use std::time::Instant;

/// Облачная серая текстура 256×256 (как blotmap): детерминированная, без файлов.
fn blot_tex() -> Arc<PaperTexture> {
    let n = 256usize;
    let mut gray = vec![0u8; n * n];
    let mut seed = 0x9e37_79b9u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((seed >> 16) & 0xff) as f32 / 255.0
    };
    // сумма нескольких октав «value noise» — похожая на настоящую спектральная картина
    let lattice = |gw: usize, s: &mut u32| -> Vec<f32> {
        (0..gw * gw).map(|_| {
            *s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((*s >> 16) & 0xff) as f32 / 255.0
        }).collect()
    };
    let mut s = 0x1234_5678u32;
    let mut layers = Vec::new();
    for &(g, w) in &[(4usize, 0.5f32), (8, 0.25), (16, 0.15), (32, 0.10)] {
        layers.push((g, w, lattice(g, &mut s)));
    }
    for y in 0..n {
        for x in 0..n {
            let mut v = 0.0f32;
            for (g, w, lat) in &layers {
                let fx = x as f32 / n as f32 * *g as f32;
                let fy = y as f32 / n as f32 * *g as f32;
                let (x0, y0) = (fx.floor() as usize % g, fy.floor() as usize % g);
                let (x1, y1) = ((x0 + 1) % g, (y0 + 1) % g);
                let (tx, ty) = (fx - fx.floor(), fy - fy.floor());
                let a = lat[y0 * g + x0] * (1.0 - tx) + lat[y0 * g + x1] * tx;
                let b = lat[y1 * g + x0] * (1.0 - tx) + lat[y1 * g + x1] * tx;
                v += w * (a * (1.0 - ty) + b * ty);
            }
            let _ = rnd();
            gray[y * n + x] = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
    Arc::new(PaperTexture { width: n, height: n, gray, rgb: None })
}

/// Отпечаток-картинка: пятно с рваным краем (как кисти `tips`).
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

fn grain(blot: bool, tip: Option<Arc<Stamp>>) -> Option<Grain> {
    if !blot && tip.is_none() {
        return None;
    }
    Some(Grain {
        blot: blot.then(|| (blot_tex(), 0.75, 100)),
        noise: None,
        texture: None,
        paper: false,
        by_min_density: false,
        blot_flip: false,
        blot_flip_alpha: true,
        blot_sharpen: false,
        tex_flip: false,
        bristle: None,
        tip: tip.map(Tip::new),
        proc: None,
    })
}

fn run(size: f32, points: usize, blot: bool, tip: Option<Arc<Stamp>>) -> f64 {
    let mut p = BrushParams::default();
    p.size = size;
    p.spacing = 0.07;
    p.density = 1.0;
    p.hardness = 0.41;
    p.density_by_pressure = true;
    p.size_by_pressure = true;
    let mut stroke = Stroke::new(p);
    stroke.set_grain(grain(blot, tip));
    let mut total = 0.0;
    for i in 0..points {
        let t = i as f32 / (points - 1) as f32;
        let pt = InputPoint { x: 80.0 + t * 2400.0, y: 700.0 + (t * 6.0).sin() * 160.0, pressure: 1.0 };
        let t0 = Instant::now();
        stroke.add_points(&[pt]);
        total += t0.elapsed().as_secs_f64();
    }
    total * 1000.0 / points as f64
}

#[test]
#[ignore = "замер"]
fn blot_speed() {
    let cases: Vec<(&str, f32, usize, bool, Option<Arc<Stamp>>)> = vec![
        ("круг 400, без渗化", 400.0, 40, false, None),
        ("круг 400, 渗化 75", 400.0, 40, true, None),
        ("картинка 400, без渗化", 400.0, 40, false, Some(cloud(512))),
        ("картинка 400, 渗化 75", 400.0, 40, true, Some(cloud(512))),
        ("круг 1200, 渗化 75", 1200.0, 12, true, None),
    ];
    for (name, size, points, blot, tip) in cases {
        let mut best = f64::MAX;
        for _ in 0..2 {
            let v = run(size, points, blot, tip.clone());
            if v < best {
                best = v;
            }
        }
        eprintln!("{name:28}: {best:8.3} ms/точка");
    }
}