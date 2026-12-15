//! Замер показа: сколько стоит свести плитку 64×64 в кадр (`render_tile_with`) при разной
//! стопке слоёв. Кисть задевает десятки/сотни плиток за шаг — именно это видит рука, а не
//! только время самого штриха.
//! `cargo test --release -p paint-core --test display_probe -- --ignored --nocapture`

use paint_core::pixel::from_rgba8;
use paint_core::{tile::TILE, Document};
use std::time::Instant;

fn filled(w: u32, h: u32, layers: usize) -> Document {
    let mut doc = Document::new(w, h);
    let white = from_rgba8([255, 255, 255, 255]);
    doc.layer_mut(&[0]).unwrap().pixels.write_rect(0, 0, w as usize, h as usize, &vec![white; (w * h) as usize]);
    for i in 1..layers {
        let idx = doc.add_layer(&format!("l{i}"));
        let ink = from_rgba8([200, 120, 80, 255]);
        if let Some(l) = doc.layer_mut(&[idx]) {
            l.pixels.write_rect(0, 0, w as usize, h as usize, &vec![ink; (w * h) as usize]);
        }
    }
    doc
}

fn time_tiles(doc: &Document, n: usize) -> (f64, usize) {
    let dr = doc.display_render();
    let tw = (doc.width as i32 + TILE - 1) / TILE;
    // прогреваем кэш буфера и ветки
    let _ = doc.render_tile_with((0, 0), &dr);
    let t = Instant::now();
    let mut count = 0;
    for i in 0..n {
        let key = (i as i32 % tw, (i as i32 / tw) % 8 + 4);
        let out = doc.render_tile_with(key, &dr);
        count += out.len();
        std::hint::black_box(&out);
    }
    (t.elapsed().as_secs_f64() * 1000.0 / n as f64, count)
}

#[test]
#[ignore = "замер показа"]
fn display_cost() {
    let (w, h) = (2400u32, 1200u32);
    for layers in [1usize, 2, 4] {
        let doc = filled(w, h, layers);
        let (per, _) = time_tiles(&doc, 400);
        println!("layers={layers}: render_tile_with {per:.3} ms/плитка  -> 100 плиток = {:.1} ms", per * 100.0);
    }
    // сколько плиток задевает один шаг большой кисти
    for size in [200.0f32, 400.0, 800.0] {
        let reach = size * 0.72;
        let n = ((reach * 2.0 / TILE as f32).ceil() as i32 + 1).pow(2) as usize;
        println!("кисть {size:.0}px: задевает до {n} плиток за шаг");
    }
    // стоимость предрасчёта стопки на кадр
    let doc = filled(w, h, 4);
    let t = Instant::now();
    for _ in 0..1000 {
        std::hint::black_box(doc.display_render());
    }
    println!("display_render: {:.3} ms/кадр", t.elapsed().as_secs_f64() * 1000.0 / 1000.0);
}