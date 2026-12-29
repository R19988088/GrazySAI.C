//! Самопроверка без окна: `GrazySAI --self-test [отчёт.txt]`. Прогоняет то, что зависит от
//! системы (пути с не-латинскими именами, папка настроек, запись и чтение всех форматов, SQLite
//! для кистей CSP, шрифты, отпечатки), и пишет текстовый отчёт — его можно прислать вместо
//! снимков экрана. Файлы пользователя не трогаются: всё пишется во временную папку и удаляется.

use paint_core::pixel::from_rgba8;
use paint_core::{BrushParams, Document, InputPoint, Layer, Stroke};
use std::path::{Path, PathBuf};
use std::time::Instant;

type Res = Result<String, Box<dyn std::error::Error>>;
/// Проверка: имя и действие над временной папкой.
type Check = (&'static str, Box<dyn Fn(&Path) -> Res>);

/// Запустить проверки и записать отчёт; возвращает, прошли ли все.
pub fn run(report: Option<PathBuf>) -> bool {
    let dir = std::env::temp_dir().join(format!("GrazySAI-проверка-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut lines = vec![
        format!("GrazySAI {} — самопроверка / self-test", env!("CARGO_PKG_VERSION")),
        format!("{} {}, потоков: {}", std::env::consts::OS, std::env::consts::ARCH, paint_core::threads()),
        format!("папка проверки: {}", dir.display()),
        String::new(),
    ];
    let mut failed = 0;
    let checks: Vec<Check> = vec![
        ("временная папка с русским именем", Box::new(|d| {
            std::fs::create_dir_all(d)?;
            std::fs::write(d.join("проба.txt"), "ок")?;
            Ok(std::fs::read_to_string(d.join("проба.txt"))?)
        })),
        ("папка настроек", Box::new(|_| {
            let s = crate::settings::dir().ok_or("не найдена")?;
            std::fs::create_dir_all(&s)?;
            let probe = s.join(".self-test");
            std::fs::write(&probe, "x")?;
            std::fs::remove_file(&probe)?;
            Ok(s.display().to_string())
        })),
        ("мазок кистью и сведение", Box::new(|_| {
            let doc = sample();
            let px = doc.flatten();
            let dark = px.as_chunks::<4>().0.iter().filter(|p| p[0] < 128).count();
            if dark < 50 {
                return Err(format!("мазок почти пуст: {dark} тёмных точек").into());
            }
            Ok(format!("{dark} тёмных точек"))
        })),
        ("форматы: запись и чтение", Box::new(formats)),
        ("выбор формата сохранения", Box::new(|_| {
            let mut one = Document::new(64, 64);
            // пустой новый холст — PSD: слои важнее, чем «картинка одним файлом»
            if crate::default_doc_ext(&one) != "psd" {
                return Err("пустой холст должен предлагать PSD".into());
            }
            let layer = &mut one.layers[0];
            let px = [paint_core::pixel::from_rgba8([200, 100, 50, 255]); 4];
            layer.pixels.write_rect(0, 0, 2, 2, &px);
            if crate::default_doc_ext(&one) != "tif" {
                return Err("картинка одним слоем должна предлагать TIFF".into());
            }
            one.layers.push(Layer::new("второй"));
            if crate::default_doc_ext(&one) != "psd" {
                return Err("несколько слоёв должны предлагать PSD".into());
            }
            one.layers[0].effect = Some(paint_core::effects::Effect::Fringe {
                kind: *b"watr",
                width: 10,
                strength: 50,
            });
            if crate::default_doc_ext(&one) != "sai2" {
                return Err("водяной край должен требовать .sai2".into());
            }
            Ok("psd → tif → psd → sai2".into())
        })),
        ("сведение холста 4K, 8 слоёв (скорость)", Box::new(|_| {
            // около 130 МБ памяти: проверка идёт и на слабых машинах
            let mut doc = Document::new(3840, 2160);
            for n in 0..8 {
                let mut l = paint_core::Layer::new(&n.to_string());
                for y in (n * 200)..(n * 200 + 512) {
                    for x in 0..3840 {
                        l.pixels.set(x, y, paint_core::pixel::from_rgba8([(n * 12) as u8, 120, 200, 180]));
                    }
                }
                doc.layers.push(l);
            }
            let t = std::time::Instant::now();
            let px = doc.flatten();
            let ms = t.elapsed().as_secs_f32() * 1000.0;
            if px.len() != 3840 * 2160 * 4 {
                return Err("не тот размер".into());
            }
            Ok(format!("{ms:.0} мс на весь холст"))
        })),
        ("марионетка: две булавки поворачивают всю сетку", Box::new(|_| {
            use paint_core::puppet::{Pin, PinKind, PinPose, Puppet};
            let mut src = paint_core::tile::ColorMap::new();
            for y in 400..700 {
                for x in 100..1700 {
                    src.set(x, y, paint_core::pixel::from_rgba8([200, 50, 50, 255]));
                }
            }
            let mut pp = Puppet::new(src);
            let mut b = Pin::new(PinKind::Position, [1650.0, 550.0]);
            b.keys.insert(0, PinPose { pos: [150.0, 2050.0], rot: 0.0, scale: 1.0 });
            pp.pins = vec![Pin::new(PinKind::Position, [150.0, 550.0]), b];
            let t = std::time::Instant::now();
            let mesh = pp.mesh();
            let pos = pp.deform(&mesh, 0, None);
            let ms = t.elapsed().as_secs_f32() * 1000.0;
            // поворот на 90° вокруг первой булавки (150, 550): дальний угол сетки — туда же
            let (r, p) = mesh.rest.iter().zip(&pos).max_by(|a, b| (a.0[0] + a.0[1]).total_cmp(&(b.0[0] + b.0[1]))).ok_or("пустая сетка")?;
            let want = [150.0 - (r[1] - 550.0), 550.0 + (r[0] - 150.0)];
            let off = ((p[0] - want[0]).powi(2) + (p[1] - want[1]).powi(2)).sqrt();
            if off > 5.0 {
                return Err(format!("угол сетки ушёл на {off:.1} точек").into());
            }
            Ok(format!("{} вершин, {ms:.0} мс", mesh.rest.len()))
        })),
        ("сохранение поверх прежнего файла", Box::new(|d| {
            std::fs::create_dir_all(d)?;
            let p = d.join("поверх.sai2");
            let mut doc = sample();
            paint_formats::sai2_write::save(&doc, &p)?;
            doc.layers[1].name = "Второй раз".into();
            paint_formats::sai2_write::save(&doc, &p)?;
            let back = paint_formats::sai2_doc::load(&p)?.document;
            if back.layers[1].name != "Второй раз" {
                return Err("остался прежний файл".into());
            }
            if d.join("поверх.sai2.tmp").exists() {
                return Err("остался временный файл".into());
            }
            Ok("ок".into())
        })),
        ("кисти CSP (SQLite)", Box::new(|d| {
            let p = d.join("кисть.sut");
            let db = rusqlite::Connection::open(&p)?;
            db.execute_batch(
                "CREATE TABLE Manager(ToolType INTEGER); INSERT INTO Manager VALUES(0);
                 CREATE TABLE Node(NodeName TEXT, NodeVariantID INTEGER, NodeInitVariantID INTEGER); INSERT INTO Node VALUES('Проба', 1, 2);
                 CREATE TABLE Variant(VariantID INTEGER, BrushSize REAL, Opacity INTEGER); INSERT INTO Variant VALUES(1, 25.0, 50);",
            )?;
            drop(db);
            let b = paint_formats::csp::load(&p)?;
            Ok(format!("«{}», {} px", b[0].name, b[0].size))
        })),
        ("отпечаток кисти", Box::new(|d| {
            let s = paint_core::Stamp::new(3, 2, vec![0, 128, 255, 255, 128, 0], None);
            paint_core::paper::set_user_dir(Some(d.to_path_buf()));
            let name = paint_core::paper::save_tip("проба", &s)?;
            let back = paint_core::paper::stamp_of(&name).ok_or("не прочитан")?;
            paint_core::paper::set_user_dir(crate::settings::dir());
            if back.alpha != s.alpha {
                return Err("значения изменились".into());
            }
            Ok(name)
        })),
        ("пресеты: JSON и PNG одним архивом", Box::new(|d| {
            let dir = d.join("presets");
            let mut store = crate::presets::Store::at(dir.clone());
            let mut b = paint_brush::ToolKind::Brush.new_brush();
            b.params.size = 42.0;
            let id = store.create("проба", &b)?;
            let file = dir.join(format!("{id}.{}", crate::presets::EXT));
            let files = paint_formats::pack::read(&file)?;
            if files.len() != 2 {
                return Err(format!("в архиве {} файлов вместо 2", files.len()).into());
            }
            let (_, json) = files.iter().find(|(n, _)| n == "preset.json").ok_or("в архиве нет preset.json")?;
            let text = String::from_utf8(json.clone())?;
            if !text.contains("\"tool\": \"brush\"") || text.contains("data:image") {
                return Err("JSON не тот: вид или картинка внутри".into());
            }
            if !files.iter().any(|(n, _)| n == "preview.png") {
                return Err("в архиве нет preview.png".into());
            }
            store.rename(&id, "проба 2")?;
            let out = d.join("share.gspreset");
            store.export(&store.get(&id).cloned().ok_or("пресет пропал")?, &out)?;
            let mut other = crate::presets::Store::at(d.join("presets-import"));
            let id2 = other.import(&out)?;
            if other.get(&id2).map(|p| p.name.as_str()) != Some("проба 2") {
                return Err("имя после импорта не то".into());
            }
            Ok(format!("{} байт", std::fs::metadata(&file)?.len()))
        })),
        ("пресеты холста: текстура и параметры одним файлом", Box::new(|d| {
            let dir = d.join("canvas-presets");
            let mut store = crate::canvas_presets::Store::at(dir.clone());
            let mut p = paint_core::paper::Paper::new("проба", 42, 150, 0);
            p.texture = Some(std::sync::Arc::new(paint_core::paper::PaperTexture {
                width: 2,
                height: 2,
                gray: vec![0, 85, 170, 255],
                rgb: None,
            }));
            p.rotation = -25.0;
            p.tex_color = paint_core::paper::TexColorMode::Original;
            p.color_mode = paint_core::paper::PaperColorMode::XiaoP;
            let id = store.create("холст-проба", &p)?;
            let file = dir.join(format!("{id}.{}", crate::canvas_presets::EXT));
            let files = paint_formats::pack::read(&file)?;
            if !files.iter().any(|(n, _)| n == "preset.json")
                || !files.iter().any(|(n, _)| n.starts_with("texture."))
            {
                return Err("в архиве нет preset.json или картинки текстуры".into());
            }
            let again = crate::canvas_presets::Store::at(dir.clone());
            let it = again.get(&id).ok_or("пресет не перечитан")?;
            if it.paper.scale != 150 || it.paper.curve.master.len() != 4 {
                return Err("параметры пресета не сохранились".into());
            }
            let tex = it.paper.texture.as_ref().ok_or("текстура не сохранилась")?;
            if tex.gray != vec![0, 85, 170, 255] {
                return Err("пиксели текстуры изменились".into());
            }
            let out = d.join("share.gscanvas");
            store.export(it, &out)?;
            let mut other = crate::canvas_presets::Store::at(dir.join("import"));
            let ids = other.import_any(&out)?;
            if ids.len() != 1 || other.get(&ids[0]).map(|x| x.name.as_str()) != Some("холст-проба") {
                return Err("импорт пресета холста не удался".into());
            }
            Ok(format!("{} байт", std::fs::metadata(&file)?.len()))
        })),
        ("плагин Luau в песочнице", Box::new(|_| {
            let p = paint_plugin::parse("id=selftest\ncommand.0.menu=x\ncommand.0.function=f\n", "function f(p) canvas.map(function(r, g, b) return 255 - r, g, b end) assert(io == nil and os == nil and require == nil) end")?;
            let mut c = paint_plugin::MemoryCanvas::new(8, 8, [10, 20, 30, 255]);
            let r = paint_plugin::run(&p, &p.commands[0], &[], &mut c, paint_plugin::Limits::default())?;
            if paint_plugin::Canvas::get(&c, 3, 3) != [245, 20, 30, 255] {
                return Err("плагин посчитал не то".into());
            }
            Ok(format!("{} мс", r.elapsed.as_millis()))
        })),
        ("инструмент «Растушёвка» и отмена", Box::new(|_| {
            let mut doc = Document::new(200, 120);
            let mut bar = Stroke::new(BrushParams { size: 20.0, hardness: 1.0, size_by_pressure: false, ..Default::default() });
            for y in (0..=120).step_by(10) {
                bar.add_point(InputPoint { x: 100.0, y: y as f32, pressure: 1.0 });
            }
            doc.commit_stroke(0, &bar, [0, 0, 0]);
            let before = doc.layers[0].pixels.clone();
            let mut live = paint_core::LiveStroke::new(vec![0], Stroke::new(paint_brush::ToolKind::Smudge.new_brush().params), [0, 0, 0]);
            for x in (60..=160).step_by(4) {
                live.stroke.add_point(InputPoint { x: x as f32, y: 60.0, pressure: 1.0 });
                doc.live_update(&mut live);
            }
            doc.live_finish(live);
            let moved = (112..150).map(|x| paint_core::pixel::to_rgba8(doc.layers[0].pixels.get(x, 60))[3]).max().unwrap_or(0);
            if moved < 10 {
                return Err("краска не потянулась".into());
            }
            doc.undo();
            if doc.layers[0].pixels != before {
                return Err("отмена не вернула".into());
            }
            Ok(format!("{moved}"))
        })),
        ("инструмент «Размытие»", Box::new(|_| {
            let mut doc = Document::new(200, 100);
            for y in 0..100 {
                for x in 0..100 {
                    doc.layers[0].pixels.set(x, y, [0, 0, 0, paint_core::pixel::ONE as u16]);
                }
            }
            let mut live = paint_core::LiveStroke::new(vec![0], paint_core::Stroke::new(paint_brush::ToolKind::Blur.new_brush().params), [0, 0, 0]);
            for x in (60..=140).step_by(4) {
                live.stroke.add_point(paint_core::InputPoint { x: x as f32, y: 50.0, pressure: 1.0 });
                doc.live_update(&mut live);
            }
            doc.live_finish(live);
            let a = paint_core::pixel::to_rgba8(doc.layers[0].pixels.get(104, 50))[3];
            if !(20..235).contains(&a) {
                return Err(format!("край не размыт: {a}").into());
            }
            Ok(format!("{a}"))
        })),
        ("заливка лассо: замкнутая область с зазором", Box::new(|_| {
            use paint_core::selection::{lasso_fill, polygon, LassoFill};
            let mut ring = paint_core::tile::ColorMap::new();
            for y in 0..200 {
                for x in 0..200 {
                    let (dx, dy) = (x as f64 - 100.0, y as f64 - 100.0);
                    let r = (dx * dx + dy * dy).sqrt();
                    if (58.0..=62.0).contains(&r) && dy.atan2(dx).to_degrees().abs() > 12.0 {
                        ring.set(x, y, [0, 0, 0, paint_core::pixel::ONE as u16]);
                    }
                }
            }
            let lasso = polygon(&[[10.0, 10.0], [190.0, 10.0], [190.0, 190.0], [10.0, 190.0]]);
            let m = lasso_fill(&lasso, &ring, 200, 200, (10, 10), LassoFill { enclosed: true, gap: 20, ..Default::default() });
            if m.get(100, 100) == 0 || m.get(20, 20) != 0 {
                return Err("залито не то".into());
            }
            Ok("ок".into())
        })),
        ("обводка и заливка: замкнутая область с зазором", Box::new(|_| {
            use paint_core::enclose_fill::{
                build_and_commit_with_data, close_barrier_cpu, ClosedMask, EncloseFillOptions, ReferMode,
            };
            let mut doc = Document::new(200, 200);
            for y in 0..200u32 {
                for x in 0..200u32 {
                    let (dx, dy) = (x as f64 - 100.0, y as f64 - 100.0);
                    let r = (dx * dx + dy * dy).sqrt();
                    if (58.0..=62.0).contains(&r) && dy.atan2(dx).to_degrees().abs() > 8.0 {
                        doc.layers[0].pixels.set(x as i32, y as i32, paint_core::pixel::from_rgba8([0, 0, 0, 255]));
                    }
                }
            }
            let pts = [[10.0, 10.0], [190.0, 10.0], [190.0, 190.0], [10.0, 190.0]];
            let opts = EncloseFillOptions { refer: ReferMode::Active, close_gap: 20, ..Default::default() };
            let keys = build_and_commit_with_data(&mut doc, &[0], &pts, [255, 0, 0], &opts, |b, w, h, gap| {
                ClosedMask::Bytes(close_barrier_cpu(b, w, h, gap))
            });
            let at = |x: i32, y: i32| paint_core::pixel::to_rgba8(doc.layers[0].pixels.get(x, y));
            let c = at(100, 100);
            if c[3] < 200 || c[0] < 200 || at(20, 20)[3] != 0 || keys.is_empty() {
                return Err(format!("залито не то: center={c:?} outside={:?}", at(20, 20)).into());
            }
            Ok("ок".into())
        })),
        ("обводка и заливка: скорость 800×800", Box::new(|_| {
            use paint_core::enclose_fill::{
                build_and_commit_with_data, close_barrier_cpu, ClosedMask, EncloseFillOptions, ReferMode,
            };
            let mut doc = Document::new(800, 800);
            for y in 0..800u32 {
                for x in 0..800u32 {
                    let (dx, dy) = (x as f64 - 400.0, y as f64 - 400.0);
                    let r = (dx * dx + dy * dy).sqrt();
                    if (278.0..=282.0).contains(&r) {
                        doc.layers[0].pixels.set(x as i32, y as i32, paint_core::pixel::from_rgba8([0, 0, 0, 255]));
                    }
                }
            }
            let pts = [[10.0, 10.0], [790.0, 10.0], [790.0, 790.0], [10.0, 790.0]];
            let opts = EncloseFillOptions { refer: ReferMode::Active, ..Default::default() };
            let t = std::time::Instant::now();
            let keys = build_and_commit_with_data(&mut doc, &[0], &pts, [255, 0, 0], &opts, |b, w, h, gap| {
                ClosedMask::Bytes(close_barrier_cpu(b, w, h, gap))
            });
            let ms = t.elapsed().as_secs_f32() * 1000.0;
            if keys.is_empty() {
                return Err("нет заливки".into());
            }
            Ok(format!("{ms:.1} мс (CPU)"))
        })),
        ("симметрия по кругу: 4 части с отражением", Box::new(|_| {
            let mut doc = Document::new(200, 200);
            let mut s = Stroke::new(BrushParams { size: 6.0, hardness: 1.0, size_by_pressure: false, ..Default::default() });
            s.mirror.radial = Some(paint_core::Radial { cx: 100.0, cy: 100.0, angle: 0.0, n: 4, mirror: true });
            for i in 0..4 {
                s.add_point(InputPoint { x: 120.0 + i as f32, y: 40.0, pressure: 1.0 });
            }
            doc.commit_stroke(0, &s, [0, 0, 0]);
            // 8 копий короткого штриха на окружности радиуса √(20² + 60²) — по одной в каждом восьмом круга
            let mut sectors = [false; 8];
            for y in 0..200 {
                for x in 0..200 {
                    if paint_core::pixel::to_rgba8(doc.layers[0].pixels.get(x, y))[3] > 128 {
                        let a = (y as f32 - 100.0).atan2(x as f32 - 100.0).rem_euclid(std::f32::consts::TAU);
                        sectors[(a / std::f32::consts::FRAC_PI_4) as usize % 8] = true;
                    }
                }
            }
            let n = sectors.iter().filter(|s| **s).count();
            if n != 8 {
                return Err(format!("копий по секторам: {n} из 8").into());
            }
            Ok("8 копий".into())
        })),
        ("кисть «Россыпь» и перо эффектов", Box::new(|_| {
            let mut doc = Document::new(300, 100);
            let mut b = paint_brush::ToolKind::Scatter.new_brush();
            b.params.size = 10.0;
            let sc = b.params.scatter.as_mut().ok_or("нет настроек россыпи")?;
            sc.scattering = 1.0;
            sc.count = 3;
            let mut st = b.stroke(None);
            st.seed = 11;
            for x in (20..=280).step_by(4) {
                st.add_point(InputPoint { x: x as f32, y: 50.0, pressure: 1.0 });
            }
            doc.commit_stroke(0, &st, [0, 0, 0]);
            let off = (0..300).filter(|&x| (30..=40).any(|y| paint_core::pixel::to_rgba8(doc.layers[0].pixels.get(x, y))[3] > 128)).count();
            if off < 10 {
                return Err(format!("формы не разлетелись: {off}").into());
            }
            let mut e = paint_brush::ToolKind::EffectPen.new_brush();
            e.params.effect = Some(paint_core::blend::BlendMode::Screen);
            let mut st = e.stroke(None);
            for y in 0..=100 {
                st.add_point(InputPoint { x: 150.0, y: y as f32, pressure: 1.0 });
            }
            doc.commit_stroke(0, &st, [255, 255, 255]);
            // «Экран» белым по чёрному — белое
            let p = paint_core::pixel::to_rgba8(doc.layers[0].pixels.get(150, 50));
            if p[0] < 250 {
                return Err(format!("режим не сработал: {p:?}").into());
            }
            Ok(format!("{off}"))
        })),
        ("деформация сеткой: решётка и сетка", Box::new(|_| {
            use paint_core::gridwarp::{warp_pixels, GridKind, GridWarp};
            let mut g = GridWarp::new([0.0, 0.0, 200.0, 200.0], 2, 2, GridKind::Lattice);
            g.points[4] = [160.0, 140.0];
            let (x, y) = g.apply(100.0, 100.0);
            if (x - 115.0).abs() > 1e-6 || (y - 110.0).abs() > 1e-6 {
                return Err(format!("решётка: середина в ({x}, {y}), а не (115, 110)").into());
            }
            let mut src = paint_core::tile::ColorMap::new();
            for (px, py) in [(0, 0), (199, 199)].into_iter().chain((95..105).flat_map(|y| (95..105).map(move |x| (x, y)))) {
                src.set(px, py, [0, 0, 0, paint_core::pixel::ONE as u16]);
            }
            let mut m = GridWarp::new([0.0, 0.0, 200.0, 200.0], 2, 2, GridKind::Mesh);
            m.points[4] = [140.0, 100.0];
            let (out, _) = warp_pixels(&src, &paint_core::selection::Selection::default(), &m, paint_core::resample::Mode::Bilinear);
            if out.get(140, 100)[3] == 0 || out.get(100, 100)[3] != 0 {
                return Err("сетка не сдвинула картинку за узлом".into());
            }
            Ok("ок".into())
        })),
        ("пиксельное перо и двоичный ластик", Box::new(|_| {
            let mut doc = Document::new(60, 60);
            let mut b = paint_brush::ToolKind::PixelPen.new_brush();
            b.params.size = 5.0;
            let mut st = b.stroke(None);
            st.add_point(InputPoint { x: 30.2, y: 30.6, pressure: 0.3 });
            doc.commit_stroke(0, &st, [0, 0, 0]);
            let n = (0..60).flat_map(|y| (0..60).map(move |x| (x, y))).filter(|&(x, y)| paint_core::pixel::to_rgba8(doc.layers[0].pixels.get(x, y))[3] == 255).count();
            if n != 21 {
                return Err(format!("точка 5 px — {n} точек вместо 21").into());
            }
            let mut e = paint_brush::ToolKind::BinEraser.new_brush();
            e.params.size = 9.0;
            let mut st = e.stroke(None);
            st.add_point(InputPoint { x: 30.5, y: 30.5, pressure: 1.0 });
            doc.commit_stroke(0, &st, [0, 0, 0]);
            if doc.layers[0].pixels.get(30, 30)[3] != 0 {
                return Err("двоичный ластик не стёр".into());
            }
            Ok("ок".into())
        })),
        ("слой 3D: модель glTF и отрисовка", Box::new(|_| {
            let t = std::time::Instant::now();
            let files = vec![("scene.glb".to_string(), include_bytes!("../../paint-3d/tests/data/scene.glb").to_vec())];
            let (data, _) = paint_3d::new_layer_data(files)?;
            let px = paint_3d::render_layer(&data, 320, 240, 2)?;
            let n: usize = px.tiles.values().map(|t| t.0.iter().filter(|p| p[3] > 0).count()).sum();
            if n < 2000 {
                return Err(format!("нарисовано мало точек: {n}").into());
            }
            Ok(format!("{n} точек, {} мс", t.elapsed().as_millis()))
        })),
        ("системные шрифты", Box::new(|_| {
            let n = paint_formats::sai2_text::system_fonts().len();
            if n == 0 {
                return Err("не найдено ни одного".into());
            }
            Ok(format!("{n}"))
        })),
    ];
    for (name, f) in &checks {
        let t = Instant::now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&dir)));
        let ms = t.elapsed().as_millis();
        match r {
            Ok(Ok(v)) => lines.push(format!("OK    {name}: {v} ({ms} мс)")),
            Ok(Err(e)) => {
                failed += 1;
                lines.push(format!("FAIL  {name}: {e} ({ms} мс)"));
            }
            Err(_) => {
                failed += 1;
                lines.push(format!("FAIL  {name}: сбой (паника)"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    lines.push(String::new());
    lines.push(if failed == 0 { "Все проверки прошли / all checks passed".to_string() } else { format!("Не прошло проверок: {failed} / failed: {failed}") });
    let text = lines.join("\n") + "\n";
    let out = report.unwrap_or_else(|| crate::settings::dir().unwrap_or_else(std::env::temp_dir).join("self-test.txt"));
    let _ = std::fs::write(&out, &text);
    print!("{text}");
    println!("отчёт / report: {}", out.display());
    failed == 0
}

/// Документ из двух слоёв с мазком и прозрачностью.
fn sample() -> Document {
    let mut doc = Document::new(96, 64);
    for y in 0..64 {
        for x in 0..96 {
            doc.layers[0].pixels.set(x, y, from_rgba8([250, 240, 220, 255]));
        }
    }
    let mut top = Layer::new("Слой с мазком");
    top.opacity = 0.8;
    doc.layers.push(top);
    let mut s = Stroke::new(BrushParams { size: 9.0, size_by_pressure: false, ..Default::default() });
    for i in 0..=20 {
        s.add_point(InputPoint { x: 10.0 + i as f32 * 3.8, y: 20.0 + i as f32 * 1.5, pressure: 1.0 });
    }
    doc.commit_stroke(1, &s, [20, 30, 60]);
    doc
}

/// Каждый формат: записать в файл с русским именем, прочитать, сравнить сведение.
fn formats(d: &Path) -> Res {
    let doc = sample();
    let want = doc.flatten();
    let mut done = Vec::new();
    let close = |a: &[u8], b: &[u8], tol: i32| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (*x as i32 - *y as i32).abs() <= tol);
    // со слоями
    for ext in ["sai2", "sssp", "psd", "psb", "ora"] {
        let p = d.join(format!("рисунок.{ext}"));
        match ext {
            "sai2" => paint_formats::sai2_write::save(&doc, &p)?,
            "sssp" => {
                paint_formats::sssp::save(&doc, &p).map(|_| ())?;
            }
            "psd" => paint_formats::psd::save(&doc, &p)?,
            "psb" => paint_formats::psd::save_psb(&doc, &p)?,
            _ => paint_formats::ora::save(&doc, &p)?,
        }
        let back = match ext {
            "sai2" => paint_formats::sai2_doc::load(&p)?.document,
            "sssp" => paint_formats::sssp::load(&p)?.document,
            "psd" | "psb" => paint_formats::psd::load(&p)?,
            _ => paint_formats::ora::load(&p)?,
        };
        if back.layers.len() != 2 || !close(&back.flatten(), &want, 2) {
            return Err(format!("{ext}: прочитано не то, что записано").into());
        }
        done.push(ext);
    }
    let p = d.join("рисунок-16.psd");
    paint_formats::psd::save_with(&doc, &p, paint_formats::psd::SaveOptions { deep: true, ..Default::default() })?;
    if !close(&paint_formats::psd::load(&p)?.flatten(), &want, 2) {
        return Err("psd 16 бит: прочитано не то".into());
    }
    done.push("psd16");
    // многослойный TIFF: слои Photoshop в тегах, как в .psd
    let p = d.join("рисунок-слои.tif");
    paint_formats::convert::save(&doc, &p, paint_formats::psd::SaveOptions::default())?;
    let back = paint_formats::convert::load(&p)?.0;
    if back.layers.len() != 2 || !close(&back.flatten(), &want, 2) {
        return Err("tiff со слоями: прочитано не то, что записано".into());
    }
    done.push("tiff");
    // сведённая картинка; JPEG — с потерями
    for ext in ["png", "bmp", "tga", "tiff", "webp", "qoi", "jpg"] {
        let p = d.join(format!("картинка.{ext}"));
        paint_core::io::save_image(&p, doc.width, doc.height, &want)?;
        let (w, h, px) = paint_core::io::load_image(&p)?;
        let tol = if ext == "jpg" { 40 } else { 1 };
        if (w, h) != (doc.width, doc.height) || !close(&px, &want, tol) {
            return Err(format!("{ext}: прочитано не то").into());
        }
        done.push(ext);
    }
    Ok(done.join(" "))
}
