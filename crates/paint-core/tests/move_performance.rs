//! Reproducible manual probe for the large-layer move reported in issue #117.

use paint_core::{
    document::Document,
    layer::Layer,
    pixel::from_rgba8,
    selection::Selection,
    tile::{ColorMap, Tile, TILE},
};
use std::{hint::black_box, time::Instant};

#[test]
fn parallel_snapshot_matches_clone() {
    let mut original = ColorMap::new();
    for y in 0..20 {
        for x in 0..20 {
            original.tiles.insert((x, y), Tile::filled(from_rgba8([(x * 11) as u8, (y * 9) as u8, 80, 255])));
        }
    }
    assert_eq!(original.clone_parallel(), original.clone());
}

#[test]
#[ignore = "manual performance probe: cargo test -p paint-core --release --test move_performance -- --ignored --nocapture"]
fn dense_2480x3508_move() {
    let mut original = ColorMap::new();
    let fill = from_rgba8([80, 120, 180, 255]);
    for y in 0..(3508 + TILE - 1) / TILE {
        for x in 0..(2480 + TILE - 1) / TILE {
            original.tiles.insert((x, y), Tile::filled(fill));
        }
    }
    for (name, clone) in [
        ("sequential clone", ColorMap::clone as fn(&ColorMap) -> ColorMap),
        ("parallel clone", ColorMap::clone_parallel as fn(&ColorMap) -> ColorMap),
    ] {
        let mut times = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            black_box(clone(&original));
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        println!("{name}: median {:.1} ms", times[2]);
    }
    let selection = Selection::default();
    for (dx, dy) in [(1, 0), (12, 8), (123, 45)] {
        let start = Instant::now();
        let shifted = paint_core::selection::shift_pixels(&original, &selection, dx, dy);
        println!("shift ({dx},{dy}): {:.1} ms, {} tiles", start.elapsed().as_secs_f64() * 1000.0, shifted.tiles.len());
        black_box(shifted);
    }
    let mut doc = Document::new(2480, 3508);
    let mut layer = Layer::new("dense");
    layer.pixels = original.clone();
    doc.layers = vec![layer];
    let start = Instant::now();
    let keys = doc.move_preview(&[0], &original, None, &selection, 10, 10);
    println!("move_preview: {:.1} ms, {} invalidated tiles", start.elapsed().as_secs_f64() * 1000.0, keys.len());
}
