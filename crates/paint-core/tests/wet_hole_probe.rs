//! Прогрев против повторного проигрывания: рисуем штрих по кадру (как приложение) и тем же
//! набором точек разом — результат обязан совпасть. Расхождение = «дыра» в предпросмотре
//! (во время штриха участок пропадает, после отпускания пера появляется).
//! `cargo test --release -p paint-core --test wet_hole_probe -- --ignored --nocapture`

use paint_core::pixel::from_rgba8;
use paint_core::stroke::{Grain, Stamp, Tip};
use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};
use std::sync::Arc;

/// Мягкий круглый отпечаток.
fn disc(size: usize) -> Arc<Stamp> {
    let mut alpha = vec![0u8; size * size];
    let c = (size as f32 - 1.0) * 0.5;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let r = (dx * dx + dy * dy).sqrt() / c;
            let a = (1.0 - r).clamp(0.0, 1.0).powf(0.6);
            alpha[y * size + x] = (a * 255.0 + 0.5) as u8;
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

fn brush(size: f32, mix: bool) -> Stroke {
    let mut p = BrushParams::default();
    p.size = size;
    p.spacing = 0.05;
    p.density = 1.0;
    p.wet = Some(paint_core::wetedge::WetEdge::default());
    if mix {
        p.mix = Some(paint_core::mix::MixParams::new(0.0, 0.0, 0.5));
    }
    let mut st = Stroke::new(p);
    st.set_grain(Some(grain(disc(256))));
    st
}

fn points(w: u32, h: u32, n: usize) -> Vec<InputPoint> {
    (0..n)
        .map(|i| {
            let t = i as f32 / (n - 1) as f32;
            InputPoint { x: w as f32 * 0.15 + t * w as f32 * 0.7, y: h as f32 * 0.5 + (t * 5.0).sin() * h as f32 * 0.18, pressure: 1.0 }
        })
        .collect()
}

fn fresh(w: u32, h: u32) -> Document {
    let mut doc = Document::new(w, h);
    let white = from_rgba8([255, 255, 255, 255]);
    doc.layer_mut(&[0]).unwrap().pixels.write_rect(0, 0, w as usize, h as usize, &vec![white; (w * h) as usize]);
    doc
}

#[test]
#[ignore = "поиск дефекта"]
fn incremental_equals_replay() {
    let mut bad = 0;
    for &mix in &[false, true] {
        for &size in &[300.0f32, 500.0, 700.0] {
            for &(w, h) in &[(800u32, 600u32), (2000, 1200)] {
                let pts = points(w, h, 30);
                // по кадру
                let mut a = fresh(w, h);
                let mut live = LiveStroke::new(vec![0], brush(size, mix), [30, 60, 200]);
                for p in &pts {
                    live.stroke.add_point(*p);
                    let _ = a.live_update(&mut live);
                }
                // разом
                let mut b = fresh(w, h);
                let mut live2 = LiveStroke::new(vec![0], brush(size, mix), [30, 60, 200]);
                for p in &pts {
                    live2.stroke.add_point(*p);
                }
                let _ = b.live_update(&mut live2);
                // сравнение по плиткам
                let la = a.layer(&[0]).unwrap();
                let lb = b.layer(&[0]).unwrap();
                let mut keys: Vec<_> = la.pixels.tiles.keys().chain(lb.pixels.tiles.keys()).copied().collect();
                keys.sort();
                keys.dedup();
                let mut diff_tiles = 0;
                let mut diff_px = 0;
                let mut sample = None;
                for k in keys {
                    let ta = la.pixels.tiles.get(&k);
                    let tb = lb.pixels.tiles.get(&k);
                    let mut d = 0;
                    for i in 0..4096 {
                        let pa = ta.map_or([0u16; 4], |t| t.0[i]);
                        let pb = tb.map_or([0u16; 4], |t| t.0[i]);
                        if pa != pb {
                            d += 1;
                        }
                    }
                    if d > 0 {
                        diff_tiles += 1;
                        diff_px += d;
                        if sample.is_none() {
                            sample = Some((k, d));
                        }
                    }
                }
                let tag = format!("size {size} canvas {w}x{h} mix={mix}");
                if diff_tiles == 0 {
                    println!("OK    {tag}");
                } else {
                    bad += 1;
                    println!("РАСХОЖДЕНИЕ {tag}: плиток {diff_tiles}, пикселей {diff_px}, пример {sample:?}");
                }
            }
        }
    }
    assert_eq!(bad, 0, "сценариев с расхождением: {bad}");
}
#[test]
#[ignore = "замер"]
fn canvas_scaling() {
    use std::time::Instant;
    for &size in &[200.0f32, 400.0, 700.0] {
        for &(w, h) in &[(800u32, 600u32), (2000, 1200), (4000, 3000)] {
            let mut doc = fresh(w, h);
            let mut live = LiveStroke::new(vec![0], brush(size, false), [30, 60, 200]);
            let pts = points(w, h, 24);
            let mut worst = 0.0f64;
            let mut total = 0.0f64;
            for p in &pts {
                live.stroke.add_point(*p);
                let t = Instant::now();
                let _ = doc.live_update(&mut live);
                let d = t.elapsed().as_secs_f64();
                total += d;
                worst = worst.max(d);
            }
            println!("size {size} canvas {w}x{h}: всего {:.2} ms, худший кадр {:.2} ms", total * 1000.0, worst * 1000.0);
        }
    }
}

/// Живой предпросмотр края: сравниваем кадр на лету с тем, что получается после отпускания
/// пера. Большая разница = край «догоняет» штрих только в конце.
#[test]
#[ignore = "замер"]
fn wet_edge_live_vs_finish() {
    for &mix in &[false, true] {
        for &size in &[300.0f32, 600.0] {
            let (w, h) = (1400u32, 900u32);
            let mut doc = fresh(w, h);
            let mut live = LiveStroke::new(vec![0], brush(size, mix), [30, 60, 200]);
            let pts = points(w, h, 20);
            for p in &pts {
                live.stroke.add_point(*p);
                let _ = doc.live_update(&mut live);
            }
            let before: Vec<((i32, i32), Vec<[u16; 4]>)> = {
                let l = doc.layer(&[0]).unwrap();
                l.pixels.tiles.iter().map(|(&k, t)| (k, t.0.to_vec())).collect()
            };
            doc.live_finish(live);
            let l = doc.layer(&[0]).unwrap();
            let mut tiles = 0;
            let mut px = 0;
            let mut worst = 0i32;
            for (k, old) in &before {
                let Some(t) = l.pixels.tiles.get(k) else { continue };
                let mut d = 0;
                for i in 0..4096 {
                    let dd = (0..4).map(|c| (old[i][c] as i32 - t.0[i][c] as i32).abs()).max().unwrap();
                    if dd > 64 {
                        d += 1;
                        worst = worst.max(dd);
                    }
                }
                if d > 0 {
                    tiles += 1;
                    px += d;
                }
            }
            println!("mix={mix} size {size}: после пера изменилось плиток {tiles}, пикселей {px}, макс. сдвиг {worst}/32768");
        }
    }
}

/// Один отпечаток: кадр на лету против отпускания пера.
#[test]
#[ignore = "замер"]
fn one_dab_live_vs_finish() {
    let (w, h) = (900u32, 900u32);
    let mut doc = fresh(w, h);
    let mut live = LiveStroke::new(vec![0], brush(300.0, true), [30, 60, 200]);
    live.stroke.add_point(InputPoint { x: 450.0, y: 450.0, pressure: 1.0 });
    let _ = doc.live_update(&mut live);
    let before: Vec<((i32, i32), Vec<[u16; 4]>)> = {
        let l = doc.layer(&[0]).unwrap();
        l.pixels.tiles.iter().map(|(&k, t)| (k, t.0.to_vec())).collect()
    };
    doc.live_finish(live);
    let l = doc.layer(&[0]).unwrap();
    let mut px = 0;
    let mut worst = 0i32;
    for (k, old) in &before {
        let Some(t) = l.pixels.tiles.get(k) else { continue };
        for i in 0..4096 {
            let dd = (0..4).map(|c| (old[i][c] as i32 - t.0[i][c] as i32).abs()).max().unwrap();
            if dd > 64 {
                px += 1;
                worst = worst.max(dd);
            }
        }
    }
    println!("один отпечаток: изменено {px} пикселей, макс {worst}/32768");
}

/// Мелкие кисти с влажным краем: цена кадра в зависимости от размера.
#[test]
#[ignore = "замер"]
fn wet_small_sizes() {
    use std::time::Instant;
    for &mix in &[false, true] {
        for &size in &[24.0f32, 48.0, 96.0, 192.0] {
            let (w, h) = (1200u32, 900u32);
            let mut doc = fresh(w, h);
            let mut live = LiveStroke::new(vec![0], brush(size, mix), [30, 60, 200]);
            let pts = points(w, h, 60);
            let mut worst = 0.0f64;
            let mut total = 0.0f64;
            for p in &pts {
                live.stroke.add_point(*p);
                let t = Instant::now();
                let _ = doc.live_update(&mut live);
                let d = t.elapsed().as_secs_f64();
                total += d;
                worst = worst.max(d);
            }
            let t = Instant::now();
            doc.live_finish(live);
            println!("mix={mix} size {size}: кадр средн {:.3} ms, худший {:.3} ms, finish {:.2} ms", total * 1000.0 / 60.0, worst * 1000.0, t.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

/// Сколько стоит именно живой край: смешивание без края и с краем.
#[test]
#[ignore = "замер"]
fn wet_preview_cost() {
    use std::time::Instant;
    for &size in &[24.0f32, 48.0, 96.0, 192.0] {
        let mut row = String::new();
        for &wet in &[false, true] {
            let (w, h) = (1200u32, 900u32);
            let mut doc = fresh(w, h);
            let mut p = BrushParams::default();
            p.size = size;
            p.spacing = 0.05;
            p.density = 1.0;
            p.mix = Some(paint_core::mix::MixParams::new(0.0, 0.0, 0.5));
            if wet {
                p.wet = Some(paint_core::wetedge::WetEdge::default());
            }
            let mut st = Stroke::new(p);
            st.set_grain(Some(grain(disc(256))));
            let mut live = LiveStroke::new(vec![0], st, [30, 60, 200]);
            let pts = points(w, h, 60);
            let mut total = 0.0f64;
            for pt in &pts {
                live.stroke.add_point(*pt);
                let t = Instant::now();
                let _ = doc.live_update(&mut live);
                total += t.elapsed().as_secs_f64();
            }
            row.push_str(&format!(" wet={wet} {:.2} ms", total * 1000.0 / 60.0));
        }
        println!("size {size}:{row}");
    }
}
