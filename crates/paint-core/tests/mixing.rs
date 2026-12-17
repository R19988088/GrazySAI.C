//! Смешивающая кисть: краска берёт цвет холста и тянет его за собой (`src/mix.rs`).

use paint_core::mix::MixParams;
use paint_core::pixel::{from_rgba8, to_rgba8};
use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};

const BLUE: [u8; 3] = [0, 0, 255];

/// Холст 200×60: белый слой, на нём красная полоса x 40..60. Синий мазок слева направо по y = 30.
fn smear(mix: MixParams, pressure: f32) -> Document {
    let mut doc = Document::new(200, 60);
    let red = from_rgba8([255, 0, 0, 255]);
    let white = from_rgba8([255, 255, 255, 255]);
    for y in 0..60 {
        for x in 0..200 {
            doc.layers[0].pixels.set(x, y, if (40..60).contains(&x) { red } else { white });
        }
    }
    let params = BrushParams { size: 16.0, hardness: 1.0, size_by_pressure: false, mix: Some(mix), ..Default::default() };
    let mut live = LiveStroke::new(vec![0], Stroke::new(params), BLUE);
    for i in 0..=160 {
        live.stroke.add_point(InputPoint { x: 20.0 + i as f32, y: 30.0, pressure });
        doc.live_update(&mut live);
    }
    doc.live_finish(live);
    doc
}

fn at(doc: &Document, x: i32) -> [u8; 4] {
    to_rgba8(doc.layers[0].pixels.get(x, 30))
}

#[test]
fn no_blending_paints_the_brush_colour() {
    let doc = smear(MixParams { blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.0, 0.0, 0.0) }, 1.0);
    for x in [30, 50, 100, 170] {
        assert_eq!(at(&doc, x), [0, 0, 255, 255], "x = {x}");
    }
}

#[test]
fn blending_drags_the_stripe_colour_along_the_stroke() {
    let doc = smear(MixParams { blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.8, 0.0, 0.8) }, 1.0);
    let after = at(&doc, 70);
    let far = at(&doc, 170);
    assert!(after[0] > 100 && after[0] > after[2] / 2, "сразу за полосой краска красноватая: {after:?}");
    assert!(far[0] < after[0], "дальше красного меньше: {far:?} против {after:?}");
    assert_eq!(at(&doc, 5), [255, 255, 255, 255], "вне мазка холст не тронут");
}

#[test]
fn light_pressure_smudges_without_adding_colour() {
    let doc = smear(MixParams::new(0.0, 0.0, 0.5), 0.3);
    let px = at(&doc, 30);
    assert!(px[2] < 10 || (px[0] > 200 && px[1] > 200), "до полосы синего нет: {px:?}");
    assert!(at(&doc, 70)[0] > 200, "красный размазан вправо: {:?}", at(&doc, 70));
}

#[test]
fn mixed_stroke_is_one_undo_step() {
    let mut doc = smear(MixParams::new(0.3, 0.3, 0.5), 1.0);
    assert!(doc.undo().is_some());
    assert_eq!(at(&doc, 100), [255, 255, 255, 255]);
    assert_eq!(at(&doc, 50), [255, 0, 0, 255]);
}

/// «小p» (PhotoCraft mix v1): перенос краски тянет красную полосу за мазком.
#[test]
fn xiaop_drags_the_stripe_colour_along_the_stroke() {
    let mix = MixParams { mode: paint_core::mix::MixMode::Xiaop, blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.8, 0.0, 0.5) };
    let doc = smear(mix, 1.0);
    let after = at(&doc, 70);
    let far = at(&doc, 170);
    assert!(after[0] > 100 && after[0] > after[2] / 2, "сразу за полосой краска красноватая: {after:?}");
    assert!(far[0] < after[0], "дальше красного меньше: {far:?} против {after:?}");
    assert_eq!(at(&doc, 5), [255, 255, 255, 255], "вне мазка холст не тронут");
}

/// «小p» без смешивания (0 %) кладёт чистый цвет кисти, как SAI.
#[test]
fn xiaop_zero_strength_paints_the_brush_colour() {
    let mix = MixParams { mode: paint_core::mix::MixMode::Xiaop, blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.0, 0.0, 0.5) };
    let doc = smear(mix, 1.0);
    for x in [30, 50, 100, 170] {
        assert_eq!(at(&doc, x), [0, 0, 255, 255], "x = {x}");
    }
}

/// Размывающая кисть (water, `blur`) «小p»: ниже порога размытия — только размытие, как в SAI
/// (перенос запаса не стирает холст); выше порога цвет кисти перекрывает размытие.
#[test]
fn xiaop_water_blur_only_below_threshold_and_colour_above() {
    let mix = MixParams { mode: paint_core::mix::MixMode::Xiaop, blur: true, blur_by_pressure: true, blur_pressure: 0.5, ..MixParams::new(0.5, 0.0, 0.5) };
    let light = smear(mix, 0.3);
    let l = at(&light, 50);
    assert!(l[0] > 200 && l[2] < 80, "ниже порога — только размытие красной полосы, без синего и без стирания: {l:?}");
    let heavy = smear(mix, 1.0);
    let h = at(&heavy, 50);
    assert!(h[2] > 200 && h[0] < 80, "выше порога цвет кисти перекрывает размытие: {h:?}");
    // Верх порога (100 %): цвет не выходит ни при каком нажиме, только размытие.
    let max = MixParams { blur_pressure: 1.0, ..mix };
    let m = at(&smear(max, 1.0), 50);
    assert!(m[0] > 200 && m[2] < 80, "порог 100 % — только размытие: {m:?}");
}

/// Лист для глаза: `MIX_SHEET=файл.png cargo test -p paint-core --test mixing -- sheet`.
#[test]
fn sheet() {
    let Ok(out) = std::env::var("MIX_SHEET") else { return };
    let rows = [
        MixParams { blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.0, 0.0, 0.5) },
        MixParams { blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.5, 0.0, 0.5) },
        MixParams { blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.8, 0.0, 0.8) },
        MixParams { blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.3, 0.3, 0.5) },
        MixParams { blend_by_pressure: false, blur_by_pressure: false, ..MixParams::new(0.5, 0.8, 0.5) },
        MixParams::new(0.0, 0.0, 0.5),
    ];
    let mut img = vec![0u8; 200 * 60 * rows.len() * 4];
    for (r, mix) in rows.iter().enumerate() {
        let doc = smear(*mix, if r == 5 { 0.6 } else { 1.0 });
        for y in 0..60 {
            for x in 0..200i32 {
                let i = ((r * 60 + y) * 200 + x as usize) * 4;
                img[i..i + 4].copy_from_slice(&to_rgba8(doc.layers[0].pixels.get(x, y as i32)));
            }
        }
    }
    paint_core::io::save_png(std::path::Path::new(&out), 200, 60 * rows.len() as u32, &img).unwrap();
}

/// Как в SAI: при «нажиме на смешивание» и пороге размытия 50 % сильный нажим
/// выводит цвет кисти поверх смешивания (混色 50 % не удерживает холст),
/// а слабый нажим ниже порога только тянет цвет холста.
#[test]
fn sai_heavy_pressure_colour_overrides_mixing() {
    let mix = MixParams::new(0.5, 0.0, 0.5);
    let heavy = smear(mix, 1.0);
    let light = smear(mix, 0.3);
    let h = at(&heavy, 100);
    let l = at(&light, 100);
    assert!(h[2] > 240 && h[0] < 140, "сильный нажим выводит цвет кисти: {h:?}");
    assert!(l[0] > 240 && l[2] > 240, "слабый нажим — только размазывает, без синего: {l:?}");
}

/// «小p»: нажим как в SAI — сильный выводит цвет кисти поверх смешивания,
/// слабый тянет цвет холста (перенос сильнее, своего цвета почти нет).
#[test]
fn xiaop_heavy_pressure_colour_overrides_mixing() {
    let mix = MixParams { mode: paint_core::mix::MixMode::Xiaop, ..MixParams::new(0.5, 0.0, 0.5) };
    let heavy = smear(mix, 1.0);
    let light = smear(mix, 0.3);
    let h = at(&heavy, 100);
    let l = at(&light, 100);
    assert!(h[2] > 240 && h[0] < 140, "сильный нажим выводит цвет кисти: {h:?}");
    assert!(l[0] > 240 && l[2] > 240, "слабый нажим — только размазывает, без синего: {l:?}");
}

/// «小p»: включённый «模糊笔压» при пороге 0 % ведёт себя так же, как один «нажим на
/// смешивание» (раньше порог и кривая перемножались, и нажим снова усиливал смешивание).
#[test]
fn xiaop_blur_pressure_zero_threshold_matches_mixing_pressure() {
    let off = MixParams { mode: paint_core::mix::MixMode::Xiaop, blur_by_pressure: false, ..MixParams::new(0.5, 0.0, 0.5) };
    let on = MixParams { mode: paint_core::mix::MixMode::Xiaop, blur_by_pressure: true, blur_pressure: 0.0, ..MixParams::new(0.5, 0.0, 0.5) };
    for p in [0.4, 0.9, 1.0] {
        let a = smear(off, p);
        let b = smear(on, p);
        for x in [30, 50, 70, 100, 170] {
            assert_eq!(at(&a, x), at(&b, x), "p = {p}, x = {x}");
        }
    }
    let light = smear(on, 0.3);
    let l = at(&light, 100);
    assert!(l[0] > 120, "при слабом нажиме цвет кисти едва виден: {l:?}");
}

/// «小p»: с порогом размытия 50 % сильный нажим выводит цвет кисти поверх смешивания,
/// слабый (ниже порога) — только тянет холст.
#[test]
fn xiaop_blur_pressure_threshold_keeps_sai_falloff() {
    let mix = MixParams { mode: paint_core::mix::MixMode::Xiaop, blur_by_pressure: true, blur_pressure: 0.5, ..MixParams::new(0.5, 0.0, 0.5) };
    let heavy = smear(mix, 1.0);
    let light = smear(mix, 0.3);
    let h = at(&heavy, 100);
    let l = at(&light, 100);
    assert!(h[2] > 240 && h[0] < 140, "сильный нажим выводит цвет кисти: {h:?}");
    assert!(l[0] > 240 && l[2] > 240, "слабый нажим — только размазывает, без синего: {l:?}");
}
