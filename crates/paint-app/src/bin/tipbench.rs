//! Замер «смешивающей кисти с картинкой-кончиком» без окна: один и тот же штрих на CPU и на
//! видеокарте. GPU-путь — тот же `paint-core` + зарегистрированный ускоритель `gpu_tip`.
//!
//! `cargo run --release -p paint-app --bin tipbench`

#[path = "../dlog.rs"]
mod dlog;
#[path = "../gpu_device.rs"]
mod gpu_device;
#[path = "../gpu_tip.rs"]
mod gpu_tip;

use paint_core::pixel::Px;
use paint_core::selection::Selection;
use paint_core::stroke::{Grain, Stamp, Tip};
use paint_core::tile::{Key, Tile};
use paint_core::tip_gpu::{LayJob, TipDab, TipGpu};
use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};
use std::collections::HashMap;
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
    Grain { blot: None, noise: None, texture: None, paper: false, by_min_density: false, blot_flip: false, blot_flip_alpha: true, blot_sharpen: false, tex_flip: false, bristle: None, tip: tip.map(Tip::new), proc: None }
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

/// Плитки на видеопамяти (слой A): одна пачка 19×19 = 361 плитка под одним большим
/// отпечатком. Сравниваем обычный путь `gpu.lay` (заливка + счёт + выгрузка каждый раз)
/// с постоянным слябом: заливка один раз, счёт без выгрузки, выгрузка одной пачкой.
fn resident_bench(tip: &Arc<Stamp>, side: i32) {
    let Some(gpu) = gpu_tip::current() else { return };
    // контроль: столько же стоит сам разбор байтов в плитки на обычной памяти
    if side == 19 {
        let raw = vec![7u8; 1521 * 32768];
        let t0 = Instant::now();
        let mut out: HashMap<Key, Tile<Px>> = HashMap::with_capacity(1521);
        for j in 0..1521 {
            let src = &raw[j * 32768..(j + 1) * 32768];
            let mut px: Vec<Px> = Vec::with_capacity(4096);
            for c in src.chunks_exact(8) {
                let v = u64::from_le_bytes(c.try_into().unwrap());
                px.push([v as u16, (v >> 16) as u16, (v >> 32) as u16, (v >> 48) as u16]);
            }
            out.insert((j as i32, 0), Tile(px.into_boxed_slice()));
        }
        println!("  разбор 1521 плитки из обычной памяти: {:.2} ms ({} плиток)", t0.elapsed().as_secs_f64() * 1000.0, out.len());
        // то же самое, но в уже готовые плитки (без новых выделений памяти)
        let mut warm: Vec<Tile<Px>> = (0..1521).map(|_| Tile::filled([0u16; 4])).collect();
        let t1 = Instant::now();
        for (j, tile) in warm.iter_mut().enumerate() {
            let src = &raw[j * 32768..(j + 1) * 32768];
            for (i, c) in src.chunks_exact(8).enumerate() {
                let v = u64::from_le_bytes(c.try_into().unwrap());
                tile.0[i] = [v as u16, (v >> 16) as u16, (v >> 32) as u16, (v >> 48) as u16];
            }
        }
        println!("  разбор в готовые плитки: {:.2} ms (контроль {})", t1.elapsed().as_secs_f64() * 1000.0, warm[0].0[0][0]);
    }
    let keys: Vec<Key> = (0..side)
        .flat_map(|dy| (0..side).map(move |dx| (10 + dx, 10 + dy)))
        .collect();
    let n = keys.len();
    let mut tiles: Vec<Tile<Px>> = Vec::with_capacity(n);
    for _ in 0..n {
        let mut t = Tile::filled([0u16; 4]);
        for p in t.0.iter_mut() {
            *p = [8000, 12000, 6000, 32768];
        }
        tiles.push(t);
    }
    let cx = (10.0 + side as f32 / 2.0) * 64.0;
    let cy = cx;
    let r = side as f32 * 64.0 / 2.0;
    let dabs = vec![TipDab {
        stamp: tip.clone(),
        analytic: None,
        x: cx,
        y: cy,
        r,
        cos: 1.0,
        sin: 0.0,
        ratio: 1.0,
        opacity: 0.7,
        cap: 32768,
        clip_r: r * std::f32::consts::SQRT_2 + 1.0,
        x0: (cx - r).floor() as i32,
        y0: (cy - r).floor() as i32,
        x1: (cx + r).ceil() as i32,
        y1: (cy + r).ceil() as i32,
        grain: None,
        gpu_grain: None,
        paint: None,
        dual: None,
    }];
    let job_list: Vec<(Key, Vec<usize>)> = keys.iter().map(|k| (*k, vec![0usize])).collect();
    let sel = Selection::default();
    let paint = [0.2f64, 0.4, 0.8, 0.9];

    // Один проход эталонным путём и один проход на слябе — сверяем пиксели.
    let mut jobs: Vec<LayJob> = keys
        .iter()
        .zip(tiles.iter())
        .map(|(k, t)| LayJob { key: *k, pixels: Some(t.clone()), cov: None, dabs: vec![0], hit: false })
        .collect();
    let ok_plain = gpu.lay(&dabs, &mut jobs, paint, false, &sel);
    let plain_once: Vec<Tile<Px>> = jobs.into_iter().filter_map(|j| j.pixels).collect();
    let cap = side as u32 * side as u32 + 128;
    let ok_begin = gpu.resident_begin(cap);
    let pairs: Vec<(Key, &Tile<Px>)> = keys.iter().zip(tiles.iter()).map(|(k, t)| (*k, t)).collect();
    let ok_up = ok_begin && gpu.resident_upload(&pairs);
    let ok_lay = ok_up && gpu.resident_lay(&dabs, &job_list, paint, false, &sel);
    let got = if ok_lay { gpu.resident_flush(&keys) } else { None };
    let _ = gpu.resident_end();
    let mut worst = 0i32;
    if let (Some(got), ok_plain) = (&got, ok_plain) {
        for (k, want) in keys.iter().zip(plain_once.iter()) {
            if let Some(g) = got.get(k) {
                for i in 0..4096 {
                    for c in 0..4 {
                        worst = worst.max((g.0[i][c] as i32 - want.0[i][c] as i32).abs());
                    }
                }
            }
        }
    }
    println!(
        "resident: плиток={} эталон={} заливка={} счёт={} выгрузка={} | макс. разница пикселей {}",
        n,
        ok_plain,
        ok_begin,
        ok_lay,
        got.is_some(),
        if got.is_some() { worst.to_string() } else { "—".into() }
    );
    if !(ok_plain && ok_lay && got.is_some()) {
        return;
    }

    let reps = 5usize;
    // обычный путь: каждый проход заливает пиксели заново и выгружает результат
    let mut plain_ms = 0.0;
    for _ in 0..reps {
        let mut jobs: Vec<LayJob> = keys
            .iter()
            .zip(tiles.iter())
            .map(|(k, t)| LayJob { key: *k, pixels: Some(t.clone()), cov: None, dabs: vec![0], hit: false })
            .collect();
        let t0 = Instant::now();
        let ok = gpu.lay(&dabs, &mut jobs, paint, false, &sel);
        plain_ms += t0.elapsed().as_secs_f64() * 1000.0;
        assert!(ok);
    }
    plain_ms /= reps as f64;

    // сляб: заливка один раз на «кадр», два счёта подряд, одна выгрузка на кадр
    let mut up_ms = 0.0;
    let mut targets: HashMap<Key, Tile<Px>> = keys.iter().zip(tiles.iter()).map(|(k, t)| (*k, t.clone())).collect();
    let mut lay_ms = 0.0;
    let mut empty_ms = 0.0;
    let mut empty2_ms = 0.0;
    let mut sync_ms = 0.0;
    let mut flush_ms = 0.0;
    for _ in 0..reps {
        assert!(gpu.resident_begin(cap));
        let t0 = Instant::now();
        assert!(gpu.resident_upload(&pairs));
        up_ms += t0.elapsed().as_secs_f64() * 1000.0;
        // первая выгрузка сразу после заливки включает и саму заливку (она ещё в очереди)
        let te = Instant::now();
        assert!(gpu.resident_flush_into(&keys, &mut targets));
        empty_ms += te.elapsed().as_secs_f64() * 1000.0;
        // вторая — чистое чтение, без ожидания заливки
        let te2 = Instant::now();
        assert!(gpu.resident_flush_into(&keys, &mut targets));
        empty2_ms += te2.elapsed().as_secs_f64() * 1000.0;
        for _ in 0..2 {
            let t1 = Instant::now();
            assert!(gpu.resident_lay(&dabs, &job_list, paint, false, &sel));
            lay_ms += t1.elapsed().as_secs_f64() * 1000.0;
        }
        let ts = Instant::now();
        assert!(gpu.resident_flush_into(&keys[..1], &mut targets));
        sync_ms += ts.elapsed().as_secs_f64() * 1000.0;
        let t2 = Instant::now();
        assert!(gpu.resident_flush_into(&keys, &mut targets));
        flush_ms += t2.elapsed().as_secs_f64() * 1000.0;
        let _ = gpu.resident_end();
    }
    up_ms /= reps as f64;
    lay_ms /= (reps * 2) as f64;
    empty_ms /= reps as f64;
    empty2_ms /= reps as f64;
    sync_ms /= reps as f64;
    flush_ms /= reps as f64;
    let frame = lay_ms * 2.0 + sync_ms + flush_ms;
    println!(
        "  сляб {n} плиток: заливка {up_ms:.2} ms однократно; счёт {lay_ms:.2} ms/проход (отправка); ожидание счёта (1 плитка) {sync_ms:.2} ms; чистое чтение всех {empty2_ms:.2} ms; чтение после 2 проходов {flush_ms:.2} ms; кадр {frame:.2} ms | обычный путь {plain_ms:.2} ms/проход",
    );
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
        if let Some(g) = gpu_tip::current() {
            paint_core::tip_gpu::set(Some(Arc::new(g)));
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
    if let Some(g) = gpu_tip::current() {
        paint_core::tip_gpu::set(Some(Arc::new(g)));
    }
    if gpu {
        resident_bench(&tip, 19);
        resident_bench(&tip, 39);
    }
}