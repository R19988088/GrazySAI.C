//! «Влажный край» (湿边) по ProCraft `stroke_pixel` (composite.wgsl): пул плотности,
//! предпросмотр — только приподнятая кромка, цвет краски не меняется.

use paint_core::layer::mask_into_tile_wet;
use paint_core::pixel::{to_rgba8, Px, ONE};
use paint_core::tile::{MaskMap, Tile, TILE};
use paint_core::wetedge::{pooled_over, Phase, WetEdge};

/// Сплошной диск радиуса 20 в плитке (0,0); снаружи покрытия нет.
fn disc() -> MaskMap {
    let mut map = MaskMap::new();
    for y in 0..TILE {
        for x in 0..TILE {
            let (dx, dy) = (x as f32 + 0.5 - 32.0, y as f32 + 0.5 - 32.0);
            let inside = dx * dx + dy * dy <= 20.0 * 20.0;
            map.set(x, y, if inside { ONE as u16 } else { 0 });
        }
    }
    map
}

fn alpha_of(tile: &Tile<Px>, x: i32, y: i32) -> f32 {
    tile.0[y as usize * TILE as usize + x as usize][3] as f32 / ONE as f32
}

fn paint_one(key: (i32, i32), cov: &MaskMap, wet: WetEdge, phase: Phase) -> Tile<Px> {
    let mut tile = Tile::filled([0, 0, 0, 0]);
    mask_into_tile_wet(&mut tile, key, cov, [200, 40, 40], false, None, &wet, phase);
    tile
}

/// ProCraft `pooled_over`: 1,0 → 0,783; 0,7 → ~0,997 (кромка возвращается к полному).
#[test]
fn pooled_curve_matches_procraft() {
    assert!((pooled_over(1.0) - 0.783).abs() < 0.002, "{}", pooled_over(1.0));
    assert!(pooled_over(0.7) > 0.99, "{}", pooled_over(0.7));
    // тонкая краска гаснет: абсолютный пул `a × pooled_over(a)` → 0 при a → 0
    assert!(0.05 * pooled_over(0.05) < 0.01);
}

/// Запись в слой пулит плотность: сплошное 1,0 → 0,783. Показ в процессе мазка — то же
/// значение (ProCraft рисует с `preview: false`), поэтому при подъёме пера нет прыжка.
#[test]
fn commit_pools_solid_interior() {
    let cov = disc();
    let wet = WetEdge { strength: 1.0, ..WetEdge::default() };
    let preview = paint_one((0, 0), &cov, wet, Phase::Preview);
    let commit = paint_one((0, 0), &cov, wet, Phase::Commit);
    let center = alpha_of(&preview, 32, 32);
    assert!((center - 0.783).abs() < 0.004, "пул идёт сразу: {center}");
    let center = alpha_of(&commit, 32, 32);
    assert!((center - 0.783).abs() < 0.004, "pooled_over(1) = 0,783, получено {center}");
    assert_eq!(preview.0, commit.0, "кадр мазка и запись совпадают");
}

/// Кромка возвращается к полному уже в кадре мазка, не только при записи: a=0,7 → 1,0.
#[test]
fn rim_returns_to_full_while_drawing() {
    let wet = WetEdge { strength: 1.0, ..WetEdge::default() };
    let rim = wet.alpha(0.7, 1.0, Phase::Preview);
    assert!((rim - 1.0).abs() < 0.01, "кромка в мазке: {rim}");
    assert_eq!(rim, wet.alpha(0.7, 1.0, Phase::Commit));
    let middle = wet.alpha(1.0, 0.0, Phase::Preview);
    assert!((middle - 0.783).abs() < 0.002, "середина пулится сразу: {middle}");
}

/// Сила выше 100 % ничего не добавляет: `wet01` режется по 1.
#[test]
fn strength_above_full_adds_nothing() {
    let a = WetEdge { strength: 1.0, ..WetEdge::default() };
    let b = WetEdge { strength: 2.0, ..WetEdge::default() };
    for x in [0.2f32, 0.5, 1.0] {
        assert!((a.alpha(x, 0.5, Phase::Commit) - b.alpha(x, 0.5, Phase::Commit)).abs() < 1e-6);
    }
}

/// Соседние плитки участвуют: без окна пиксель у шва видел бы пустоту и получал ложный край.
#[test]
fn neighbours_across_tile_seam() {
    let mut cov = MaskMap::new();
    for y in 0..TILE {
        for x in 0..100 {
            cov.set(x, y, ONE as u16);
        }
    }
    let wet = WetEdge { strength: 1.0, ..WetEdge::default() };
    // (72, 32) — вторая плитка, слева соседи в первой; при d = 3 все соседи внутри
    let tile = paint_one((1, 0), &cov, wet, Phase::Commit);
    let a = tile.0[(32 * TILE + (72 - 64)) as usize][3] as f32 / ONE as f32;
    assert!((a - 0.783).abs() < 0.01, "у шва не должно быть ложного края: {a}");
}

/// Цвет без «Затемнения»/«Насыщенности» не меняется: кромка той же краски.
#[test]
fn colour_stays_the_paint() {
    let cov = disc();
    let wet = WetEdge { strength: 1.0, darken: 0.0, saturation: 0.0, ..WetEdge::default() };
    let tile = paint_one((0, 0), &cov, wet, Phase::Commit);
    let px = tile.0[(32 * TILE + 14) as usize];
    let a = px[3] as f32;
    let r = px[0] as f32 / a;
    let g = px[1] as f32 / a;
    assert!((r - 200.0 / 255.0).abs() < 0.01, "край должен остаться краской: {r}");
    assert!((r / g - 5.0).abs() < 0.15, "тон не сдвигается: r/g = {}", r / g);
}

/// «Затемнение»/«Насыщенность» красят только кромку: пиксель полосы темнее, середина та же.
#[test]
fn darken_and_saturation_tint_the_rim_only() {
    let plain = WetEdge { strength: 1.0, darken: 0.0, saturation: 0.0, ..WetEdge::default() };
    let tinted = WetEdge { strength: 1.0, darken: 1.0, saturation: 1.0, ..WetEdge::default() };
    let a = paint_one((0, 0), &disc(), plain, Phase::Commit);
    let b = paint_one((0, 0), &disc(), tinted, Phase::Commit);
    let rim = |t: &Tile<Px>| t.0[(32 * TILE + 14) as usize];
    let (ra, rb) = (rim(&a), rim(&b));
    assert_eq!(ra[3], rb[3], "полоса той же плотности");
    assert!(rb[0] < ra[0] - 20, "кромка должна стать темнее: {} → {}", ra[0], rb[0]);
    // середина мазка не красится
    let mid = (32 * TILE + 32) as usize;
    assert_eq!(a.0[mid][0], b.0[mid][0], "внутри мазка цвет не меняется");
    assert_eq!(a.0[mid][3], b.0[mid][3]);
}

/// Ширина панели задаёт толщину полосы кромки: 0 → d = 3, 5 → d = 10; пиксели у края
/// возвращаются к полной плотности, поэтому полоса шире и в картинке.
#[test]
fn width_widens_the_rim() {
    let narrow = WetEdge { width: 0.0, strength: 1.0, ..WetEdge::default() };
    let wide = WetEdge { width: 5.0, strength: 1.0, ..WetEdge::default() };
    assert_eq!(narrow.edge_distance(), 3);
    assert_eq!(wide.edge_distance(), 10);
    let a = paint_one((0, 0), &disc(), narrow, Phase::Commit);
    let b = paint_one((0, 0), &disc(), wide, Phase::Commit);
    assert_ne!(a.0, b.0, "ширина должна менять полосу кромки");
    // по строке через центр: у широкого края больше пикселей на полной плотности
    let solid = |t: &Tile<Px>| {
        (12..20).filter(|x| alpha_of(t, *x, 32) > 0.99).count()
    };
    assert!(solid(&b) > solid(&a), "полоса 10 px шире полосы 3 px");
}

/// Сквозной путь: настоящий мазок кистью (предпросмотр → отпускание) — середина 0,783,
/// тон краски не сдвигается, ширина панели ничего не меняет.
#[test]
fn real_stroke_pools_and_keeps_colour() {
    use paint_core::{BrushParams, Document, InputPoint, LiveStroke, Stroke};

    let paint = |width: f32| -> (Document, [u8; 4], [u8; 4]) {
        let mut doc = Document::new(220, 180);
        let mut stroke = Stroke::new(BrushParams {
            size: 60.0,
            hardness: 1.0,
            size_by_pressure: false,
            wet: Some(WetEdge { width, strength: 1.0, ..WetEdge::default() }),
            ..Default::default()
        });
        for x in [40.0, 80.0, 120.0, 160.0] {
            stroke.add_point(InputPoint { x, y: 90.0, pressure: 1.0 });
        }
        let mut live = LiveStroke::new(vec![0], stroke, [200, 40, 40]);
        doc.live_update(&mut live);
        let preview = to_rgba8(doc.layers[0].pixels.get(100, 90));
        doc.live_finish(live);
        let commit = to_rgba8(doc.layers[0].pixels.get(100, 90));
        (doc, preview, commit)
    };

    let (clear, preview, commit) = paint(0.0);
    assert!((preview[3] as i32 - 199).abs() <= 5, "уже в мазке ~0,783: {preview:?}");
    assert!((commit[3] as i32 - 199).abs() <= 5, "середина должна быть ~0,783: {commit:?}");
    assert_eq!(preview, commit, "подъём пера не меняет картинку");
    assert!(commit[0] > 150 && commit[1] < 45 && commit[2] < 45, "тон краски сохранён: {commit:?}");

    let (wide, _, _) = paint(5.0);
    let a = to_rgba8(clear.layers[0].pixels.get(100, 90));
    let b = to_rgba8(wide.layers[0].pixels.get(100, 90));
    assert_eq!(a, b, "ширина не должна менять пиксели");
}

/// Пока перо не поднято, соседняя плитка с покрытием тоже пересчитывается: кромка смотрит
/// на d пикселей через шов, иначе на стыке 64 px остаётся старая полоска предпросмотра.
#[test]
fn preview_refreshes_neighbour_tiles() {
    let mut cov = MaskMap::new();
    cov.set(32, 32, ONE as u16); // плитка (0,0)
    cov.set(96, 32, ONE as u16); // плитка (1,0)
    let keys = paint_core::wetedge::with_neighbours(vec![(0, 0)], &cov);
    assert!(keys.contains(&(1, 0)), "соседняя плитка с покрытием должна войти в пересчёт");
    assert!(!keys.contains(&(4, 4)), "пустые плитки в пересчёт не попадают");
}
