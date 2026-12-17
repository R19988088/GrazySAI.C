//! Дробление большой пачки смешивающей кисти на части (переход с 1.5.0): укладка краски и
//! «влажный край» дорисовываются следующими вызовами `paint_mixed`. Проверяем то, что важно для
//! картинки: штрих воспроизводим (один и тот же вход — один и тот же результат) и внутри мазка нет
//! незакрашенных плиток (та самая «белая дыра» из жалобы).

use paint_core::mix::MixParams;
use paint_core::pixel::{from_rgba8, to_rgba8};
use paint_core::wetedge::WetEdge;
use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};

/// Настройки дробления глобальные (как в окне) — тесты не должны пересекаться.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const W: i32 = 640;
const H: i32 = 400;

const ONE: u32 = 32768;

/// Холст с цветными пятнами: смешивающей кисти есть что тянуть за собой.
fn canvas() -> Vec<[u8; 4]> {
    let mut out = Vec::with_capacity((W * H) as usize);
    for y in 0..H {
        for x in 0..W {
            let stripe = ((x / 37 + y / 29) % 3) as u8;
            out.push(match stripe {
                0 => [220, 60, 40, 255],
                1 => [250, 240, 200, 255],
                _ => [40, 90, 180, 255],
            });
        }
    }
    out
}

fn stroke_once(size: f32) -> (Vec<[u8; 4]>, Vec<u16>) {
    let mut doc = Document::new(W as u32, H as u32);
    for (i, p) in canvas().into_iter().enumerate() {
        doc.layers[0].pixels.set(i as i32 % W, i as i32 / W, from_rgba8(p));
    }
    let params = BrushParams {
        size,
        hardness: 0.55,
        size_by_pressure: false,
        wet: Some(WetEdge { width: 3.8, strength: 0.31, darken: 0.07, saturation: 0.18, ..WetEdge::default() }),
        mix: Some(MixParams { blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.36, 0.0, 0.5) }),
        ..Default::default()
    };
    let mut live = LiveStroke::new(vec![0], Stroke::new(params), [30, 160, 220]);
    for i in 0..=90 {
        let t = i as f32 / 90.0;
        let x = 80.0 + t * 480.0;
        let y = 200.0 + (t * std::f32::consts::PI * 2.0).sin() * 90.0;
        live.stroke.add_point(InputPoint { x, y, pressure: 1.0 });
        doc.live_update(&mut live);
    }
    // покрытие мазка — до `live_finish` (он забирает штрих)
    let mut cover = vec![0u16; (W * H) as usize];
    for (key, tile) in live.stroke.mask.tiles.iter() {
        for (i, v) in tile.0.iter().enumerate() {
            let x = key.0 * 64 + (i as i32 % 64);
            let y = key.1 * 64 + (i as i32 / 64);
            if (0..W).contains(&x) && (0..H).contains(&y) {
                cover[(y * W + x) as usize] = *v;
            }
        }
    }
    doc.live_finish(live);
    let mut out = Vec::with_capacity((W * H) as usize);
    for y in 0..H {
        for x in 0..W {
            out.push(to_rgba8(doc.layers[0].pixels.get(x, y)));
        }
    }
    (out, cover)
}

fn run(size: f32, chunked: bool) -> (Vec<[u8; 4]>, Vec<u16>) {
    paint_core::stroke::set_mix_atomic_for_tests(!chunked);
    // порог площади 0 — дробить любую пачку; 8 плиток в части
    paint_core::stroke::set_mix_chunk_for_tests(0, 8);
    stroke_once(size)
}

#[test]
fn shared_sample_and_blur_weights_match_separate_pass() {
    let _guard = LOCK.lock().unwrap();
    let run_with = |share: bool| {
        paint_core::stroke::set_mix_atomic_for_tests(true); // чистый путь без дробления
        paint_core::stroke::set_blur_share_for_tests(share);
        stroke_once(180.0).0
    };
    let separate = run_with(false);
    let shared = run_with(true);
    paint_core::stroke::set_blur_share_for_tests(true);
    let diff = separate.iter().zip(shared.iter()).filter(|(a, b)| a != b).count();
    assert_eq!(diff, 0, "общий проход со средним цветом дал {diff} других пикселей");
}

#[test]
fn chunked_big_batch_is_reproducible() {
    let _guard = LOCK.lock().unwrap();
    let (a, _) = run(180.0, true);
    let (b, _) = run(180.0, true);
    let diff = a.iter().zip(b.iter()).filter(|(x, y)| x != y).count();
    assert_eq!(diff, 0, "дроблённый штрих не воспроизводится: {diff} пикселей");
}

#[test]
fn chunked_big_batch_leaves_no_holes() {
    let _guard = LOCK.lock().unwrap();
    let (atomic, _) = run(180.0, false);
    let (chunked, _) = run(180.0, true);
    let base = canvas();
    // всё, что неделимая пачка закрасила, дроблённая обязана закрасить тоже
    let mut holes = 0usize;
    let mut painted = 0usize;
    for i in 0..atomic.len() {
        if atomic[i] == base[i] {
            continue;
        }
        painted += 1;
        if chunked[i] == base[i] {
            holes += 1;
        }
    }
    assert!(painted > 10_000, "мазок слишком мал для проверки: {painted}");
    assert_eq!(holes, 0, "дробление оставило незакрашенных точек: {holes} из {painted}");
}

#[test]
fn chunked_big_batch_covers_same_area_as_atomic() {
    let _guard = LOCK.lock().unwrap();
    let (atomic, _) = run(180.0, false);
    let (chunked, _) = run(180.0, true);
    let base = canvas();
    let painted = |img: &[[u8; 4]]| img.iter().zip(base.iter()).filter(|(p, b)| p != b).count();
    let (a, c) = (painted(&atomic), painted(&chunked));
    // площадь мазка не должна «съёживаться» от дробления (допуск — кромка в пару пикселей)
    assert!(c * 100 >= a * 97, "дробление потеряло площадь мазка: {a} → {c}");
}